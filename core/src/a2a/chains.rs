//! Routing chains: a task and the stages it was handed on to (Phase 3 review, P3-01 and P3-02).
//!
//! A stage's state says how that stage ended. The chain's outcome says how the work ended, and it is what
//! a group and a dependency wait for. A task that hands on to nothing is a chain of one. The outcome of a
//! chain that was handed on, or could not be, is recorded once in `task_chains`; a stage that succeeded
//! stays COMPLETED whatever became of the chain.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

use super::decider::{self, PolicyDecider};
use super::manager::{self, A2aError, ApplyStatus, Ctx};
use super::model::TaskState;
use super::outbox::{self, ActionKind, ActionPurpose};
use super::resolver;

/// The longest chain followed; routing refuses to revisit a role, so a real one is far shorter.
const MAX_STAGES: usize = 64;

#[derive(Clone, Debug)]
pub(crate) struct Outcome {
    pub head: String,
    /// The last stage that was made.
    pub tail: String,
    pub state: TaskState,
    pub reason: Option<String>,
}

pub(crate) fn head(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<String> {
    let mut at = task.to_owned();
    for _ in 0..MAX_STAGES {
        let from: Option<String> = tx
            .query_row("SELECT routed_from_task_id FROM tasks WHERE task_id = ?1", [&at], |r| r.get(0))
            .optional()?
            .flatten();
        let Some(from) = from else { break };
        at = from;
    }
    Ok(at)
}

/// The stages of the chain `task` is in, first to last.
pub(crate) fn stages(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Vec<String>> {
    let mut stages = vec![head(tx, task)?];
    while stages.len() < MAX_STAGES {
        let next: Option<String> = tx
            .query_row(
                "SELECT task_id FROM tasks WHERE routed_from_task_id = ?1 ORDER BY rowid LIMIT 1",
                [stages.last().map(String::as_str)],
                |r| r.get(0),
            )
            .optional()?;
        let Some(next) = next else { break };
        stages.push(next);
    }
    Ok(stages)
}

fn recorded(tx: &Transaction<'_>, head: &str) -> rusqlite::Result<Option<Outcome>> {
    tx.query_row(
        "SELECT tail_task_id, state, reason FROM task_chains WHERE head_task_id = ?1",
        [head],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
    )
    .optional()?
    .map(|(tail, state, reason)| {
        let state = TaskState::parse(&state).ok_or(rusqlite::Error::InvalidQuery)?;
        Ok(Outcome { head: head.to_owned(), tail, state, reason })
    })
    .transpose()
}

/// How the work `task` belongs to ended, or `None` while it is still going.
pub(crate) fn outcome(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Option<Outcome>> {
    let stages = stages(tx, task)?;
    let (head, tail) = (stages[0].clone(), stages[stages.len() - 1].clone());
    if let Some(found) = recorded(tx, &head)? {
        return Ok(Some(found));
    }
    let (state, reason): (String, Option<String>) = tx.query_row(
        "SELECT state, failure_reason FROM tasks WHERE task_id = ?1",
        [&tail],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let state = TaskState::parse(&state).ok_or(rusqlite::Error::InvalidQuery)?;
    if !state.is_terminal() {
        return Ok(None);
    }
    if state == TaskState::Completed {
        // A stage whose successor is still to be made has not ended the work.
        let route: Option<(String, Option<String>)> = tx
            .query_row(
                "SELECT status, last_error FROM scheduler_actions WHERE task_id = ?1 AND kind = 'CreateRoutedTask'",
                [&tail],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match route.as_ref().map(|(status, error)| (status.as_str(), error)) {
            Some(("pending" | "executing", _)) => return Ok(None),
            Some(("failed" | "unknown" | "abandoned", error)) => {
                return Ok(Some(Outcome { head, tail, state: TaskState::Failed, reason: Some(routing_reason(error)) }));
            }
            _ => {}
        }
    }
    Ok(Some(Outcome { head, tail, state, reason }))
}

fn routing_reason(error: &Option<String>) -> String {
    format!("routing: {}", error.as_deref().unwrap_or("the next stage could not be made"))
}

fn record(tx: &Transaction<'_>, now: i64, found: &Outcome) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO task_chains (head_task_id, tail_task_id, state, reason, decided_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![found.head, found.tail, found.state.as_str(), found.reason, now],
    )
    .map(drop)
}

/// A stage ended. Where that ends the chain, what waited for the chain is moved on.
pub(crate) fn on_stage_end(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &str, cause: &str,
) -> Result<(), A2aError> {
    let Some(found) = outcome(tx, task)? else { return Ok(()) };
    if found.head != found.tail {
        record(tx, ctx.now, &found)?;
    }
    ended(tx, ctx, &found, cause)
}

fn ended(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, found: &Outcome, cause: &str) -> Result<(), A2aError> {
    for stage in stages(tx, &found.head)? {
        let dependents: Vec<String> = tx
            .prepare("SELECT task_id FROM task_dependencies WHERE depends_on = ?1 ORDER BY task_id")?
            .query_map([&stage], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for dependent in dependents {
            if found.state != TaskState::Completed {
                cancel(tx, ctx, &dependent, "dependency", Some("dependency"), cause)?;
                continue;
            }
            super::groups::release_if_ready(tx, ctx, &dependent, cause)?;
        }
    }
    super::groups::chain_ended(tx, ctx, found, cause)
}

/// Stops the work `task` belongs to: its open stage, or the stage not yet made. Work already over is left.
pub(crate) fn cancel(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &str, source: &str, reason: Option<&str>, cause: &str,
) -> Result<(), A2aError> {
    if outcome(tx, task)?.is_some() {
        return Ok(());
    }
    let stages = stages(tx, task)?;
    let tail = manager::read_task(tx, &stages[stages.len() - 1])?;
    if !tail.state.is_terminal() {
        return manager::apply_status(
            tx,
            ctx,
            ApplyStatus {
                task_id: &tail.task_id,
                to: TaskState::Canceled,
                message: None,
                source,
                event_id: Some(super::ids::stable_id("evt", &[&tail.task_id, source, cause])),
                failure_reason: reason,
            },
        )
        .map(drop);
    }
    // The stage before is done and the next is not made: recording the end is what stops it being made.
    let found = Outcome {
        head: stages[0].clone(),
        tail: tail.task_id.clone(),
        state: TaskState::Canceled,
        reason: Some(reason.unwrap_or("canceled").to_owned()),
    };
    record(tx, ctx.now, &found)?;
    ended(tx, ctx, &found, cause)
}

/// Records the chains whose next stage can no longer be made, and tells who is waiting. It reads only
/// what is stored and records what it has done, so it can be run again at any time.
pub(crate) fn settle_failed(tx: &Transaction<'_>, ctx: &mut Ctx<'_>) -> Result<(), A2aError> {
    let dead: Vec<(String, String, Option<String>)> = tx
        .prepare(
            "SELECT a.task_id, a.action_id, a.last_error FROM scheduler_actions a
              WHERE a.kind = 'CreateRoutedTask' AND a.status IN ('failed', 'unknown', 'abandoned')
                AND NOT EXISTS (SELECT 1 FROM task_chains c WHERE c.tail_task_id = a.task_id)",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (tail, action, error) in dead {
        let head = head(tx, &tail)?;
        if recorded(tx, &head)?.is_some() {
            continue;
        }
        let found = Outcome { head, tail: tail.clone(), state: TaskState::Failed, reason: Some(routing_reason(&error)) };
        record(tx, ctx.now, &found)?;
        let task = manager::read_task(tx, &tail)?;
        let policy = resolver::policy_for_task(tx, &tail, task.requester_agent.as_deref())?;
        let value = policy.defaults.get("notification.failed").and_then(Value::as_str).unwrap_or("notify:requester");
        // The person already hears of the failed action; this is for whoever asked for the work.
        for mut notice in decider::notify(&task, value, ActionPurpose::FailureNotice, "routing_failed")
            .into_iter()
            .filter(|notice| notice.kind == ActionKind::Wake)
        {
            notice.trigger_event_id = action.clone();
            outbox::enqueue(tx, ctx.now, &notice)?;
        }
        ended(tx, ctx, &found, &action)?;
    }
    Ok(())
}

/// `settle_failed` for a caller that has no context of its own.
pub(crate) fn settle_failed_into(
    tx: &Transaction<'_>, now: i64, feed: &mut Vec<crate::events::DurableEvent>,
) -> rusqlite::Result<()> {
    let mut ctx = Ctx::new(now, &PolicyDecider);
    settle_failed(tx, &mut ctx).map_err(|error| match error {
        A2aError::Database(error) => error,
        _ => rusqlite::Error::InvalidQuery,
    })?;
    feed.append(&mut ctx.feed);
    Ok(())
}
