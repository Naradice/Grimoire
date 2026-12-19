//! Executors for actions whose whole effect is a change to the database.
//!
//! `Wake` and `Escalate` also end here, but their executors only *record* the effect
//! (`dispatch`, `escalation`); reaching outside the database happens afterwards, between
//! transactions, in `scheduler::tick`.

use super::ids::stable_id;
use super::decider::PolicyDecider;
use super::manager::{self, Ctx, Mechanism, NewTask};
use super::outbox::{ActionRow, Applied, ExecError, Executor};
use crate::events::DurableEvent;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(crate) struct BuiltinExecutor;

fn db(error: rusqlite::Error) -> ExecError {
    ExecError::Retry(error.to_string())
}

fn text(target: &Value, key: &str) -> Option<String> {
    target.get(key).and_then(Value::as_str).map(str::to_owned)
}

impl Executor for BuiltinExecutor {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        action: &ActionRow,
        now: i64,
        feed: &mut Vec<DurableEvent>,
    ) -> Result<Applied, ExecError> {
        match action.kind.as_str() {
            "StartHeldTask" => start_held(tx, action, now, feed),
            "CreateRoutedTask" => create_routed(tx, action, now, feed),
            "Wake" => super::dispatch::WakeExecutor.apply(tx, action, now, feed),
            "Escalate" => super::escalation::EscalateExecutor.apply(tx, action, now, feed),
            other => Err(ExecError::Permanent(format!("no executor for {other} in this build"))),
        }
    }
}

/// Releases a held task. A task already released is a replay, not an error.
fn start_held(tx: &Transaction<'_>, action: &ActionRow, now: i64, feed: &mut Vec<DurableEvent>) -> Result<Applied, ExecError> {
    let changed = tx
        .execute(
            "UPDATE tasks SET hold_reason = NULL, updated_ms = ?2
              WHERE task_id = ?1 AND hold_reason IS NOT NULL AND state = 'TASK_STATE_SUBMITTED'",
            params![action.task_id, now],
        )
        .map_err(db)?;
    if changed > 0 {
        let decider = PolicyDecider;
        let mut ctx = Ctx::new(now, &decider);
        let event = manager::record_event(
            tx,
            &mut ctx,
            &action.task_id,
            "released",
            json!({ "by": action.action_id }),
            "scheduler",
            Some(stable_id("evt", &[&action.action_id, "released"])),
            &manager::Remote::default(),
        )
        .map_err(|e| ExecError::Retry(format!("{e:?}")))?;
        if let Some(event) = event {
            manager::after_event(tx, &mut ctx, &event).map_err(|e| ExecError::Retry(format!("{e:?}")))?;
        }
        feed.extend(ctx.feed);
    }
    Ok(Applied { result_ref: Some(action.task_id.clone()) })
}

/// The live agent of a role that takes a routed stage: one in the finishing stage's project first, then the
/// one with the fewest open tasks.
fn agent_for_role(tx: &Transaction<'_>, role: &str, finishing: Option<&str>) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT a.id FROM agents a WHERE a.role_id = ?1 AND a.status != 'archived'
          ORDER BY a.project_id IS NOT (SELECT project_id FROM agents WHERE id = ?2),
                   (SELECT COUNT(*) FROM tasks t WHERE t.assignee_agent = a.id AND t.state NOT IN
                        ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')),
                   a.id LIMIT 1",
        params![role, finishing],
        |r| r.get(0),
    )
    .optional()
}

/// Whether an earlier stage of this chain was already served by the target or its role.
fn revisits(tx: &Transaction<'_>, source: &manager::TaskRow, target: &str, role: Option<&str>) -> rusqlite::Result<bool> {
    let mut next = Some(source.task_id.clone());
    for _ in 0..64 {
        let Some(id) = next else { return Ok(false) };
        let (served, from, same_role): (Option<String>, Option<String>, bool) = tx.query_row(
            "SELECT t.assignee_agent, t.routed_from_task_id, COALESCE(a.role_id = ?2, 0)
               FROM tasks t LEFT JOIN agents a ON a.id = t.assignee_agent WHERE t.task_id = ?1",
            params![id, role],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if served.as_deref() == Some(target) || same_role {
            return Ok(true);
        }
        next = from;
    }
    Ok(true)
}

/// What the next stage is told: the rule's instruction, what the work was, and what the last stage made of it.
fn stage_brief(
    tx: &Transaction<'_>, source: &manager::TaskRow, instruction: Option<String>, action: &str,
) -> rusqlite::Result<Option<super::model::Message>> {
    let brief: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind IN ('task_created', 'message') AND json_extract(payload_json, '$.message') IS NOT NULL
              ORDER BY rowid LIMIT 1",
            [&source.task_id],
            |r| r.get(0),
        )
        .optional()?;
    let said = |message: &super::model::Message| {
        message.parts.iter().filter_map(|p| p.text.as_deref()).collect::<Vec<_>>().join("\n")
    };
    let clip = |text: String, max: usize| text.chars().take(max).collect::<String>();
    let mut parts = Vec::new();
    parts.extend(instruction.map(|text| clip(text, 2_000)));
    if let Some(brief) = brief.and_then(|text| serde_json::from_str(&text).ok()) {
        parts.push(format!("The work: {}", clip(said(&brief), 4_000)));
    }
    if let Some(result) = source.status_message.as_ref() {
        parts.push(format!(
            "Result of the stage before ({}): {}",
            source.assignee_agent.as_deref().unwrap_or("unknown"),
            clip(said(result), 8_000)
        ));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(serde_json::from_value(json!({
        "messageId": stable_id("msg", &[action]), "role": "ROLE_USER",
        "parts": [{ "text": parts.join("\n\n") }],
    }))
    .ok())
}

/// Makes the next task of a workflow from the one that finished. Its id is derived
/// from the action, and a rule makes at most one task from one source task (a unique
/// index), so replay and a second claim both end at the task that already exists.
fn create_routed(tx: &Transaction<'_>, action: &ActionRow, now: i64, feed: &mut Vec<DurableEvent>) -> Result<Applied, ExecError> {
    let rule = text(&action.target, "ruleId").ok_or_else(|| ExecError::Permanent("routing action has no ruleId".into()))?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT task_id FROM tasks WHERE routed_from_task_id = ?1 AND routing_rule_id = ?2",
            params![action.task_id, rule],
            |r| r.get(0),
        )
        .optional()
        .map_err(db)?;
    if let Some(id) = existing {
        return Ok(Applied { result_ref: Some(id) });
    }
    // The chain was ended while this stage was still to be made.
    let ended: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM task_chains WHERE head_task_id = ?1)",
            [super::chains::head(tx, &action.task_id).map_err(db)?],
            |r| r.get(0),
        )
        .map_err(db)?;
    if ended {
        return Ok(Applied { result_ref: None });
    }
    let source = manager::read_task(tx, &action.task_id).map_err(|e| ExecError::Retry(format!("{e:?}")))?;
    // The next stage is delegation by the finishing stage's role. A constraint imposed since the rule
    // was written still applies (R3-03): the target must be a registered, live agent, and its role
    // must not be denied to the finishing stage, nor missing from an allow-list that exists.
    let target = match (text(&action.target, "assigneeAgent"), text(&action.target, "assigneeRole")) {
        (Some(agent), _) => Some(agent),
        (None, Some(role)) => Some(
            agent_for_role(tx, &role, source.assignee_agent.as_deref())
                .map_err(db)?
                .ok_or_else(|| ExecError::Permanent(format!("routing target role {role} has no live agent")))?,
        ),
        (None, None) => None,
    };
    if let Some(target) = target.clone() {
        let resolved = super::resolver::resolve_agent(tx, &target).map_err(db)?;
        let Some(resolved) = resolved.filter(|a| a.status != "archived") else {
            return Err(ExecError::Permanent(format!("routing target {target} is not a live registered agent")));
        };
        let policy = super::resolver::policy_for_task(tx, &action.task_id, source.assignee_agent.as_deref()).map_err(db)?;
        if let Some(role) = resolved.role_id.as_deref() {
            let listed = policy.allowed_roles.as_ref().is_none_or(|roles| roles.iter().any(|r| r.role == role));
            if policy.denied_roles.contains(role) || !listed {
                return Err(ExecError::Permanent(format!("routing to role {role} is not permitted by policy")));
            }
        }
        if revisits(tx, &source, &target, resolved.role_id.as_deref()).map_err(db)? {
            return Err(ExecError::Permanent(format!("routing to {target} would repeat a stage of this workflow")));
        }
    }
    let mut new = NewTask::new(Mechanism::Managed);
    new.task_id = Some(stable_id("task", &[&action.action_id]));
    new.context_id = Some(source.context_id.clone());
    new.root_task_id = Some(source.root_task_id.clone());
    new.workflow_id = source.workflow_id.clone();
    new.workflow_owner = source.workflow_owner.clone().or_else(|| source.requester_agent.clone());
    // The next stage answers to the workflow's owner, not to a stage that is finished.
    new.requester_agent = new.workflow_owner.clone();
    new.requester_thread = source.requester_thread.clone();
    new.message = stage_brief(tx, &source, text(&action.target, "instruction"), &action.action_id).map_err(db)?;
    new.assignee_agent = target;
    new.serving_thread = text(&action.target, "servingThread");
    new.routed_from_task_id = Some(source.task_id.clone());
    new.routing_rule_id = Some(rule);
    // The next stage stands where the finished one stood: a chain is not a deeper delegation.
    new.depth = source.depth;
    new.parent_task_id = source.parent_task_id.clone();
    new.policy_ref = source.policy_ref.clone();
    new.deadline_at_ms = source.deadline_at_ms;
    new.hold_reason = text(&action.target, "holdReason");
    let decider = PolicyDecider;
    let mut ctx = Ctx::new(now, &decider);
    let created = manager::create_task(tx, &mut ctx, new).map_err(|e| match e {
        manager::A2aError::Invalid(why) => ExecError::Permanent(why.to_owned()),
        other => ExecError::Retry(format!("{other:?}")),
    })?;
    feed.extend(ctx.feed);
    Ok(Applied { result_ref: Some(created.task_id) })
}
