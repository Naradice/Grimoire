//! The durable action outbox (ADR-013).
//!
//! A decision is written in the transaction that stores its event, so it cannot
//! be lost or made twice. Three identities are kept apart (review R2-02):
//!
//! - `action_id`: this decision, derived from the event that caused it. Replaying
//!   the same event meets the same row.
//! - `effect_key`: the logical effect. Two *different* events that ask for the
//!   same effect meet one row (`once`) or merge into the pending one (`coalesce`),
//!   so overlapping wait satisfactions or messages do not start two runs.
//! - wake aggregation: a `coalesce` wake already waiting absorbs later triggers;
//!   one already executing does not, because the agent may have read nothing yet
//!   of what the new event says.
//!
//! Validity is per action (R2-01): what only mattered while the task ran
//! (`obsolete_on_terminal`) is dropped when it ends; what happens *because* it
//! ended (`survives_terminal`) is kept.

use super::ids::{random_id, stable_id};
use crate::events::DurableEvent;
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Wake,
    StartHeldTask,
    CreateRoutedTask,
    Escalate,
}

impl ActionKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Wake => "Wake",
            Self::StartHeldTask => "StartHeldTask",
            Self::CreateRoutedTask => "CreateRoutedTask",
            Self::Escalate => "Escalate",
        }
    }

    fn default_attempts(self) -> i64 {
        match self {
            Self::Escalate => 8,
            _ => 5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionPurpose {
    /// A message or answer for the assignee.
    AssigneeInput,
    /// Something the assignee reported that the requester has to act on: an open question,
    /// a request for input, a closed serving thread.
    RequesterInput,
    StallResume,
    WaitSatisfied,
    WaitExpired,
    TimerFired,
    /// Tell the requester or workflow owner that the task completed.
    CompletionNotice,
    FailureNotice,
    Routing,
    Dependency,
    Escalation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Validity {
    ObsoleteOnTerminal,
    SurvivesTerminal,
}

impl ActionPurpose {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AssigneeInput => "assignee_input",
            Self::RequesterInput => "requester_input",
            Self::StallResume => "stall_resume",
            Self::WaitSatisfied => "wait_satisfied",
            Self::WaitExpired => "wait_expired",
            Self::TimerFired => "timer_fired",
            Self::CompletionNotice => "completion_notice",
            Self::FailureNotice => "failure_notice",
            Self::Routing => "routing",
            Self::Dependency => "dependency",
            Self::Escalation => "escalation",
        }
    }

    pub(crate) fn validity(self) -> Validity {
        match self {
            Self::AssigneeInput
            | Self::RequesterInput
            | Self::StallResume
            | Self::WaitSatisfied
            | Self::WaitExpired
            | Self::TimerFired => Validity::ObsoleteOnTerminal,
            Self::CompletionNotice
            | Self::FailureNotice
            | Self::Routing
            | Self::Dependency
            | Self::Escalation => Validity::SurvivesTerminal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EffectMode {
    /// One effect for all time: a second request is a duplicate whatever the status.
    Once,
    /// Merges into a pending action with the same key.
    Coalesce,
}

#[derive(Clone, Debug)]
pub(crate) struct NewAction {
    pub kind: ActionKind,
    pub purpose: ActionPurpose,
    pub task_id: String,
    /// Set by the manager to the event that caused the decision.
    pub trigger_event_id: String,
    pub ordinal: i64,
    pub target: Value,
    pub effect_key: String,
    pub effect_mode: EffectMode,
    pub run_after_ms: i64,
    pub max_attempts: Option<i64>,
}

impl NewAction {
    pub(crate) fn new(kind: ActionKind, purpose: ActionPurpose, task_id: &str) -> Self {
        Self {
            kind,
            purpose,
            task_id: task_id.to_owned(),
            trigger_event_id: String::new(),
            ordinal: 0,
            target: json!({}),
            effect_key: format!("{}:{task_id}:{}", kind.as_str(), purpose.as_str()),
            effect_mode: if kind == ActionKind::Wake { EffectMode::Coalesce } else { EffectMode::Once },
            run_after_ms: 0,
            max_attempts: None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Enqueued {
    Created(String),
    /// The same decision (same event, ordinal, kind, purpose, target) was made before.
    Replay(String),
    /// A different event asked for an effect that already exists.
    Duplicate(String),
    /// Merged into the pending action that already has this effect.
    Coalesced(String),
    /// The task is on the legacy mechanism; nothing is recorded.
    Skipped,
}

pub(crate) fn enqueue(tx: &Transaction<'_>, now: i64, action: &NewAction) -> rusqlite::Result<Enqueued> {
    let (mechanism, epoch): (String, i64) = tx.query_row(
        "SELECT mechanism, mechanism_epoch FROM tasks WHERE task_id = ?1",
        [&action.task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if mechanism == "legacy" {
        return Ok(Enqueued::Skipped);
    }
    // Every wake for one agent on one task is one effect: while it is pending, further reasons
    // join it instead of starting the agent again (doc 06 section 3, "wakes merge").
    let mut effect_key = action.effect_key.clone();
    if action.kind == ActionKind::Wake {
        if let Some(agent) = action.target.get("agent").and_then(Value::as_str) {
            // Debounced notices for one thread merge across tasks, so several ends make one turn.
            effect_key = match action.target.get("debounceThread").and_then(Value::as_str) {
                Some(thread) => format!("wake:debounce:{agent}:{thread}"),
                None => format!("wake:{}:{agent}", action.task_id),
            };
        }
    }
    let action_id = stable_id(
        "act",
        &[
            &action.trigger_event_id,
            &action.ordinal.to_string(),
            action.kind.as_str(),
            action.purpose.as_str(),
            &action.target.to_string(),
        ],
    );
    let replay: bool =
        tx.query_row("SELECT EXISTS (SELECT 1 FROM scheduler_actions WHERE action_id = ?1)", [&action_id], |r| r.get(0))?;
    if replay {
        return Ok(Enqueued::Replay(action_id));
    }
    match action.effect_mode {
        EffectMode::Once => {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT action_id FROM scheduler_actions WHERE effect_key = ?1 AND effect_mode = 'once'",
                    [&effect_key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(Enqueued::Duplicate(id));
            }
        }
        EffectMode::Coalesce => {
            let pending: Option<(String, String, i64, String, String)> = tx
                .query_row(
                    "SELECT action_id, merged_events_json, next_attempt_at_ms, target_json, validity
                       FROM scheduler_actions
                      WHERE effect_key = ?1 AND effect_mode = 'coalesce' AND status = 'pending'",
                    [&effect_key],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            if let Some((id, merged, next, target, validity)) = pending {
                let mut events: Vec<Value> = serde_json::from_str(&merged).unwrap_or_default();
                events.push(json!(action.trigger_event_id));
                let mut target: Value = serde_json::from_str(&target).unwrap_or(Value::Null);
                if let Some(reasons) = target.get_mut("reasons").and_then(Value::as_array_mut) {
                    reasons.push(json!({ "purpose": action.purpose.as_str(), "event": action.trigger_event_id }));
                }
                // The merged wake lives as long as its longest-lived reason.
                let validity = if validity == "survives_terminal" || action.purpose.validity() == Validity::SurvivesTerminal {
                    "survives_terminal"
                } else {
                    "obsolete_on_terminal"
                };
                tx.execute(
                    "UPDATE scheduler_actions SET merged_events_json = ?2, next_attempt_at_ms = ?3,
                            target_json = ?4, validity = ?5 WHERE action_id = ?1",
                    params![id, Value::Array(events).to_string(), next.min(action.run_after_ms), target.to_string(), validity],
                )?;
                return Ok(Enqueued::Coalesced(id));
            }
        }
    }
    let validity = match action.purpose.validity() {
        Validity::ObsoleteOnTerminal => "obsolete_on_terminal",
        Validity::SurvivesTerminal => "survives_terminal",
    };
    let mut stored_target = action.target.clone();
    if action.kind == ActionKind::Wake {
        if let Some(map) = stored_target.as_object_mut() {
            map.insert(
                "reasons".to_owned(),
                json!([{ "purpose": action.purpose.as_str(), "event": action.trigger_event_id }]),
            );
        }
    }
    // A shadow task records what would have been decided and executes nothing.
    let status = if mechanism == "shadow" { "shadow" } else { "pending" };
    tx.execute(
        "INSERT INTO scheduler_actions
           (action_id, kind, purpose, task_id, trigger_event_id, ordinal, target_json, effect_key,
            effect_mode, validity, epoch, status, max_attempts, next_attempt_at_ms, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            action_id,
            action.kind.as_str(),
            action.purpose.as_str(),
            action.task_id,
            action.trigger_event_id,
            action.ordinal,
            stored_target.to_string(),
            effect_key,
            match action.effect_mode {
                EffectMode::Once => "once",
                EffectMode::Coalesce => "coalesce",
            },
            validity,
            epoch,
            status,
            action.max_attempts.unwrap_or_else(|| action.kind.default_attempts()),
            action.run_after_ms.max(now),
            now,
        ],
    )?;
    Ok(Enqueued::Created(action_id))
}

/// The task ended: drop what only mattered while it ran. Completion notices,
/// routing, dependent starts and escalations are left to run (R2-01).
pub(crate) fn abandon_obsolete_for_task(tx: &Transaction<'_>, task_id: &str, now: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE scheduler_actions SET status = 'abandoned', abandon_reason = 'task_ended', finished_ms = ?2,
                claim_token = NULL, lease_until_ms = NULL
          WHERE task_id = ?1 AND validity = 'obsolete_on_terminal' AND status IN ('pending', 'executing')",
        params![task_id, now],
    )?;
    // A wake already done whose agent was never started has nothing left to do either.
    tx.execute(
        "UPDATE wake_dispatches SET status = 'cancelled', last_error = 'task_ended', finished_ms = ?2
          WHERE task_id = ?1 AND status = 'created'
            AND action_id IN (SELECT action_id FROM scheduler_actions WHERE task_id = ?1 AND validity = 'obsolete_on_terminal')",
        params![task_id, now],
    )
}

/// Drops the resume of a stalled task that is still to come. A wake that has joined it has reasons of
/// its own and is kept. Returns whether there was one.
pub(crate) fn drop_stall_resume(tx: &Transaction<'_>, task_id: &str, reason: &str, now: i64) -> rusqlite::Result<bool> {
    let dropped = tx.execute(
        "UPDATE scheduler_actions SET status = 'abandoned', abandon_reason = ?3, finished_ms = ?2
          WHERE task_id = ?1 AND kind = 'Wake' AND purpose = 'stall_resume' AND status = 'pending'
            AND json_array_length(COALESCE(merged_events_json, '[]')) = 0",
        params![task_id, now, reason],
    )?;
    Ok(dropped > 0)
}

#[derive(Clone, Debug)]
pub(crate) struct ActionRow {
    pub action_id: String,
    pub kind: String,
    pub purpose: String,
    pub task_id: String,
    pub trigger_event_id: String,
    pub target: Value,
    pub effect_key: String,
    pub validity: String,
    pub epoch: i64,
    pub status: String,
    pub attempts: i64,
    pub max_attempts: i64,
    pub next_attempt_at_ms: i64,
    pub lease_until_ms: Option<i64>,
    pub claim_token: Option<String>,
    pub result_ref: Option<String>,
    pub abandon_reason: Option<String>,
    pub merged_events: Vec<String>,
}

const ACTION_COLUMNS: &str = "action_id, kind, purpose, task_id, trigger_event_id, target_json, effect_key, \
    validity, epoch, status, attempts, max_attempts, next_attempt_at_ms, lease_until_ms, claim_token, \
    result_ref, abandon_reason, merged_events_json";

fn action_row(row: &Row<'_>) -> rusqlite::Result<ActionRow> {
    let target: String = row.get(5)?;
    let merged: String = row.get(17)?;
    Ok(ActionRow {
        action_id: row.get(0)?,
        kind: row.get(1)?,
        purpose: row.get(2)?,
        task_id: row.get(3)?,
        trigger_event_id: row.get(4)?,
        target: serde_json::from_str(&target).unwrap_or(Value::Null),
        effect_key: row.get(6)?,
        validity: row.get(7)?,
        epoch: row.get(8)?,
        status: row.get(9)?,
        attempts: row.get(10)?,
        max_attempts: row.get(11)?,
        next_attempt_at_ms: row.get(12)?,
        lease_until_ms: row.get(13)?,
        claim_token: row.get(14)?,
        result_ref: row.get(15)?,
        abandon_reason: row.get(16)?,
        merged_events: serde_json::from_str::<Vec<String>>(&merged).unwrap_or_default(),
    })
}

pub(crate) fn read_action(tx: &Transaction<'_>, action_id: &str) -> rusqlite::Result<Option<ActionRow>> {
    tx.query_row(&format!("SELECT {ACTION_COLUMNS} FROM scheduler_actions WHERE action_id = ?1"), [action_id], action_row)
        .optional()
}

pub(crate) fn actions_for_task(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<Vec<ActionRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {ACTION_COLUMNS} FROM scheduler_actions WHERE task_id = ?1 ORDER BY created_ms, action_id"
    ))?;
    let rows = stmt.query_map([task_id], action_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub(crate) struct Claimed {
    pub action: ActionRow,
    pub token: String,
}

/// Takes the next due action of a managed task under a lease. The claim is its own
/// transaction; the effect is applied in a later one that checks the token, so a
/// worker whose lease ran out cannot apply an action another worker now holds.
pub(crate) fn claim_next(tx: &Transaction<'_>, now: i64, lease_ms: i64) -> rusqlite::Result<Option<Claimed>> {
    let id: Option<String> = tx
        .query_row(
            "SELECT a.action_id FROM scheduler_actions a JOIN tasks t ON t.task_id = a.task_id
              WHERE a.status = 'pending' AND a.next_attempt_at_ms <= ?1
                AND t.mechanism = 'managed' AND t.mechanism_state = 'stable'
              ORDER BY a.next_attempt_at_ms, a.created_ms, a.action_id LIMIT 1",
            [now],
            |r| r.get(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    let token = random_id(tx, "claim")?;
    tx.execute(
        "UPDATE scheduler_actions SET status = 'executing', attempts = attempts + 1, lease_until_ms = ?2,
                claim_token = ?3 WHERE action_id = ?1 AND status = 'pending'",
        params![id, now + lease_ms, token],
    )?;
    let action = read_action(tx, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    Ok(Some(Claimed { action, token }))
}

/// Why an executor did not apply an action.
#[derive(Debug)]
pub(crate) enum ExecError {
    /// Try again later.
    Retry(String),
    /// The effect may have happened elsewhere; reconcile by reading, never resend.
    Unknown(String),
    /// Will never succeed.
    Permanent(String),
}

pub(crate) struct Applied {
    pub result_ref: Option<String>,
}

/// An effect. `apply` runs inside the transaction that marks the action done, so
/// the effect and its completion commit together or not at all. Anything it does
/// outside the database (starting a process) is not covered by that and has to
/// be idempotent by its own key.
pub(crate) trait Executor {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        action: &ActionRow,
        now: i64,
        feed: &mut Vec<DurableEvent>,
    ) -> Result<Applied, ExecError>;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    Done,
    Abandoned(&'static str),
    Retried,
    Failed,
    Unknown,
    /// The claim is no longer this worker's.
    Stale,
}

pub(crate) fn backoff_ms(attempts: i64) -> i64 {
    let exponent = u32::try_from((attempts - 1).clamp(0, 10)).unwrap_or(0);
    (1000_i64 * 4_i64.pow(exponent)).min(300_000)
}

fn abandon(tx: &Transaction<'_>, id: &str, reason: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE scheduler_actions SET status = 'abandoned', abandon_reason = ?2, finished_ms = ?3,
                claim_token = NULL, lease_until_ms = NULL WHERE action_id = ?1",
        params![id, reason, now],
    )?;
    Ok(())
}

/// Applies a claimed action. Fenced twice before the effect: the claim must still be
/// this worker's, and the task must still be on the mechanism and epoch the action was
/// made under, so an emergency hand-off between claim and effect cancels it (R2-04).
pub(crate) fn execute_claimed(
    tx: &Transaction<'_>,
    now: i64,
    claimed: &Claimed,
    executor: &dyn Executor,
    feed: &mut Vec<DurableEvent>,
) -> rusqlite::Result<Finish> {
    let Some(current) = read_action(tx, &claimed.action.action_id)? else { return Ok(Finish::Stale) };
    if current.status != "executing" || current.claim_token.as_deref() != Some(claimed.token.as_str()) {
        return Ok(Finish::Stale);
    }
    let (mechanism, epoch, mechanism_state, state): (String, i64, String, String) = tx.query_row(
        "SELECT mechanism, mechanism_epoch, mechanism_state, state FROM tasks WHERE task_id = ?1",
        [&current.task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if mechanism != "managed" || epoch != current.epoch || mechanism_state != "stable" {
        abandon(tx, &current.action_id, "fenced", now)?;
        return Ok(Finish::Abandoned("fenced"));
    }
    let ended = matches!(
        state.as_str(),
        "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
    );
    if ended && current.validity == "obsolete_on_terminal" {
        abandon(tx, &current.action_id, "task_ended", now)?;
        return Ok(Finish::Abandoned("task_ended"));
    }
    tx.execute_batch("SAVEPOINT effect")?;
    // The effect's events are collected on their own and join the transaction's feed only if the
    // effect is kept: a rolled-back effect must not leave a published event behind (R3-05).
    let mut effect_feed = Vec::new();
    match executor.apply(tx, &current, now, &mut effect_feed) {
        Ok(applied) => {
            tx.execute_batch("RELEASE effect")?;
            feed.append(&mut effect_feed);
            tx.execute(
                "UPDATE scheduler_actions SET status = 'done', result_ref = ?2, finished_ms = ?3,
                        claim_token = NULL, lease_until_ms = NULL, last_error = NULL WHERE action_id = ?1",
                params![current.action_id, applied.result_ref, now],
            )?;
            Ok(Finish::Done)
        }
        Err(error) => {
            tx.execute_batch("ROLLBACK TO effect; RELEASE effect")?;
            match error {
                ExecError::Retry(message) if current.attempts < current.max_attempts => {
                    tx.execute(
                        "UPDATE scheduler_actions SET status = 'pending', next_attempt_at_ms = ?2, last_error = ?3,
                                claim_token = NULL, lease_until_ms = NULL WHERE action_id = ?1",
                        params![current.action_id, now + backoff_ms(current.attempts), message],
                    )?;
                    Ok(Finish::Retried)
                }
                ExecError::Retry(message) | ExecError::Permanent(message) => {
                    fail_and_escalate(tx, now, &current, &message)?;
                    super::chains::settle_failed_into(tx, now, feed)?;
                    Ok(Finish::Failed)
                }
                ExecError::Unknown(message) => {
                    tx.execute(
                        "UPDATE scheduler_actions SET status = 'unknown', last_error = ?2, finished_ms = ?3,
                                claim_token = NULL, lease_until_ms = NULL WHERE action_id = ?1",
                        params![current.action_id, message, now],
                    )?;
                    Ok(Finish::Unknown)
                }
            }
        }
    }
}

/// An action that cannot succeed is visible, not silent: the person is told.
fn fail_and_escalate(tx: &Transaction<'_>, now: i64, action: &ActionRow, message: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE scheduler_actions SET status = 'failed', last_error = ?2, finished_ms = ?3,
                claim_token = NULL, lease_until_ms = NULL WHERE action_id = ?1",
        params![action.action_id, message, now],
    )?;
    if action.kind == ActionKind::Escalate.as_str() && action.purpose == ActionPurpose::Escalation.as_str() {
        // An escalation that fails does not escalate itself forever.
        return Ok(());
    }
    let mut escalation = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &action.task_id);
    escalation.trigger_event_id = action.action_id.clone();
    escalation.effect_key = format!("escalate:{}:action_failed:{}", action.task_id, action.action_id);
    escalation.target = json!({ "to": "person", "reason": "action_failed", "failedAction": action.action_id });
    enqueue(tx, now, &escalation)?;
    Ok(())
}

/// At start: a claim whose lease ran out is made pending again. Safe because
/// executors are idempotent by the action's identity.
pub(crate) fn recover(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<usize> {
    let expired: Vec<ActionRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT {ACTION_COLUMNS} FROM scheduler_actions WHERE status = 'executing' AND lease_until_ms <= ?1"
        ))?;
        let rows = stmt.query_map([now], action_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };
    for action in &expired {
        if action.attempts >= action.max_attempts {
            fail_and_escalate(tx, now, action, "lease expired too many times")?;
        } else {
            tx.execute(
                "UPDATE scheduler_actions SET status = 'pending', claim_token = NULL, lease_until_ms = NULL,
                        last_error = 'lease expired', next_attempt_at_ms = ?2 WHERE action_id = ?1",
                params![action.action_id, now],
            )?;
        }
    }
    Ok(expired.len())
}

/// A `Wake` that points at a `runs` row (Phase 2 dispatch) is done once the row exists, but the
/// run may never start: Core marks runs left over from a previous process `failed` rather than
/// dispatching them (`reconcile_orphan_provider_runs`, doc 02 finding F1). That event records the
/// status the run had. A run that was only `queued` never reached a provider, so the wake goes back
/// to pending within its attempt budget. A run that was `running` may have acted: it is never
/// retried, it becomes `unknown` and goes to a person. A run whose history is gone is treated the
/// same way, because the safe reading of missing evidence is "may have run".
pub(crate) fn requeue_wakes_of_failed_runs(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<usize> {
    let rows: Vec<(String, String, i64, i64, Option<String>)> = {
        let mut stmt = tx.prepare(
            "SELECT a.action_id, a.task_id, a.attempts, a.max_attempts,
                    (SELECT json_extract(e.payload_json, '$.previousStatus') FROM durable_events e
                      WHERE e.run_id = r.id AND e.event_type = 'run_failed' ORDER BY e.seq DESC LIMIT 1)
               FROM scheduler_actions a JOIN runs r ON r.id = a.result_ref
              WHERE a.kind = 'Wake' AND a.status = 'done'
                AND r.status = 'failed' AND r.error_message = 'core_restarted_before_completion'",
        )?;
        let collected = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    for (id, task_id, attempts, max, previous) in &rows {
        if previous.as_deref() != Some("queued") {
            tx.execute(
                "UPDATE scheduler_actions SET status = 'unknown', last_error = 'run was running when Core restarted'
                  WHERE action_id = ?1",
                [id],
            )?;
            escalate_unknown(tx, now, task_id, id, "wake_run_interrupted")?;
        } else if attempts >= max {
            tx.execute(
                "UPDATE scheduler_actions SET status = 'failed', last_error = 'run never started' WHERE action_id = ?1",
                [id],
            )?;
        } else {
            tx.execute(
                "UPDATE scheduler_actions SET status = 'pending', result_ref = NULL, finished_ms = NULL,
                        next_attempt_at_ms = ?2, last_error = 'run never started' WHERE action_id = ?1",
                params![id, now],
            )?;
        }
    }
    Ok(rows.len())
}

/// A person is told when an effect may have happened and cannot be confirmed. Once per source.
pub(crate) fn escalate_unknown(
    tx: &Transaction<'_>,
    now: i64,
    task_id: &str,
    source: &str,
    reason: &str,
) -> rusqlite::Result<()> {
    let mut escalation = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, task_id);
    escalation.trigger_event_id = source.to_owned();
    escalation.effect_key = format!("escalate:{task_id}:{reason}:{source}");
    escalation.target = json!({ "to": "person", "reason": reason, "source": source });
    enqueue(tx, now, &escalation)?;
    Ok(())
}
