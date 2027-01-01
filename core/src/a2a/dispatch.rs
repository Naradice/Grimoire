//! The boundary between "a wake was decided" and "an agent runtime was started" (P1-03).
//!
//! Doc 02 finding F1: a durable run row proves nothing about the provider. So the path has five
//! separately recorded steps, and recovery treats them differently:
//!
//! | step | recorded as | evidence | after a crash |
//! |------|-------------|----------|---------------|
//! | run creation | `created` (in the action's own transaction) | none that a provider ran | safe to dispatch |
//! | dispatch attempt | `attempted`, committed *before* the runtime is called | the call may or may not have happened | ask the runtime by dispatch id; "not found" is safe to retry |
//! | confirmed provider start | `started` | the runtime said so | ask the runtime; never start again |
//! | unknown outcome | `unknown` | the runtime cannot say | never retried; a person is told |
//! | confirmed completion | `completed` | the runtime said so | nothing to do |
//!
//! The runtime is identified by the dispatch id, so "start" is idempotent on its side and "inspect"
//! is authoritative. A runtime that cannot answer `inspect` gets the conservative reading.

use super::ids::stable_id;
use super::manager::Mechanism;
use super::outbox::{self, ActionRow, Applied, ExecError};
use crate::events::DurableEvent;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS wake_dispatches (
            dispatch_id TEXT PRIMARY KEY NOT NULL,
            action_id TEXT NOT NULL UNIQUE REFERENCES scheduler_actions(action_id),
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            agent_id TEXT NOT NULL,
            thread_id TEXT,
            request_json TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN
                ('created', 'attempted', 'started', 'completed', 'failed', 'unknown', 'cancelled')),
            attempts INTEGER NOT NULL DEFAULT 0,
            max_attempts INTEGER NOT NULL,
            next_attempt_at_ms INTEGER NOT NULL,
            runtime_ref TEXT,
            outcome TEXT,
            last_error TEXT,
            created_ms INTEGER NOT NULL,
            attempted_ms INTEGER,
            started_ms INTEGER,
            settled_ms INTEGER,
            inspected_ms INTEGER,
            finished_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS wake_dispatches_due
            ON wake_dispatches (status, next_attempt_at_ms);
        CREATE INDEX IF NOT EXISTS wake_dispatches_by_task ON wake_dispatches (task_id, created_ms);",
    )
}

/// What the runtime is asked to start. Compact by design: the agent reads the task itself.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DispatchRequest {
    /// The runtime's idempotency key.
    pub dispatch_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub thread_id: Option<String>,
    pub provider_id: Option<String>,
    /// Why the agent is woken: `[{ purpose, event }]`, aggregated.
    pub reasons: Vec<Value>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartOutcome {
    /// The provider started. `runtime_ref` names its run.
    Started { runtime_ref: String },
    /// Nothing was started and starting later may work (no capacity, provider down).
    Unavailable(String),
    /// Nothing was started and never will be for this request (unknown agent, policy).
    Rejected(String),
    /// The call failed in a way that leaves it unknown whether the provider started.
    Indeterminate(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Inspection {
    /// The runtime has never seen this dispatch id, and says so authoritatively.
    NotFound,
    Running { runtime_ref: String },
    Finished { runtime_ref: String, ok: bool },
    /// The runtime cannot tell.
    Unknown,
}

/// What Core needs from an agent runtime. The real one is Phase 2; tests use a fake.
pub(crate) trait AgentRuntime {
    /// Idempotent by `request.dispatch_id`: asked twice, it starts once and answers the same.
    fn start(&self, request: &DispatchRequest) -> StartOutcome;
    /// `NotFound` is a claim that the dispatch never started and never will: Core retries on it. A
    /// runtime that cannot establish that (it restarted and lost its table, a call may still be in
    /// flight on a queue) must answer `Unknown`, which Core treats as an unknown outcome.
    fn inspect(&self, dispatch_id: &str) -> Inspection;
    /// Stops a run of a dispatch whose task was canceled or handed to another mechanism after the run
    /// was admitted. Duplicate-start prevention (the id) does not do this; this does.
    fn cancel(&self, _dispatch_id: &str) {}
}

#[derive(Clone, Debug)]
pub(crate) struct DispatchRow {
    pub dispatch_id: String,
    pub action_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub status: String,
    pub attempts: i64,
    pub max_attempts: i64,
    pub next_attempt_at_ms: i64,
    pub runtime_ref: Option<String>,
    pub outcome: Option<String>,
    pub last_error: Option<String>,
    pub attempted_ms: Option<i64>,
    request: DispatchRequest,
}

impl DispatchRow {
    pub(crate) fn request(&self) -> DispatchRequest {
        self.request.clone()
    }
}

const COLUMNS: &str = "dispatch_id, action_id, task_id, agent_id, status, attempts, max_attempts, \
    next_attempt_at_ms, runtime_ref, outcome, last_error, attempted_ms, request_json";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DispatchRow> {
    let text: String = r.get(12)?;
    let request = DispatchRequest {
        dispatch_id: r.get(0)?,
        task_id: r.get(2)?,
        agent_id: r.get(3)?,
        thread_id: None,
        provider_id: None,
        reasons: Vec::new(),
    };
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let request = DispatchRequest {
        thread_id: parsed.get("thread").and_then(Value::as_str).map(str::to_owned),
        provider_id: parsed.get("provider").and_then(Value::as_str).map(str::to_owned),
        reasons: parsed.get("reasons").and_then(Value::as_array).cloned().unwrap_or_default(),
        ..request
    };
    Ok(DispatchRow {
        dispatch_id: r.get(0)?,
        action_id: r.get(1)?,
        task_id: r.get(2)?,
        agent_id: r.get(3)?,
        status: r.get(4)?,
        attempts: r.get(5)?,
        max_attempts: r.get(6)?,
        next_attempt_at_ms: r.get(7)?,
        runtime_ref: r.get(8)?,
        outcome: r.get(9)?,
        last_error: r.get(10)?,
        attempted_ms: r.get(11)?,
        request,
    })
}

pub(crate) fn read(tx: &Transaction<'_>, dispatch_id: &str) -> rusqlite::Result<Option<DispatchRow>> {
    tx.query_row(&format!("SELECT {COLUMNS} FROM wake_dispatches WHERE dispatch_id = ?1"), [dispatch_id], row)
        .optional()
}

pub(crate) fn for_task(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<Vec<DispatchRow>> {
    let mut stmt =
        tx.prepare(&format!("SELECT {COLUMNS} FROM wake_dispatches WHERE task_id = ?1 ORDER BY created_ms, dispatch_id"))?;
    let rows = stmt.query_map([task_id], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The Wake executor. It only records the run (step 1): starting a process is not something
/// a transaction can undo, so it happens in `attempt`, after its own commit.
pub(crate) struct WakeExecutor;

impl outbox::Executor for WakeExecutor {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        action: &ActionRow,
        now: i64,
        _feed: &mut Vec<DurableEvent>,
    ) -> Result<Applied, ExecError> {
        let db = |e: rusqlite::Error| ExecError::Retry(e.to_string());
        let task = super::manager::read_task(tx, &action.task_id).map_err(|e| ExecError::Retry(format!("{e:?}")))?;
        let agent = action
            .target
            .get("agent")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| task.assignee_agent.clone())
            .ok_or_else(|| ExecError::Permanent("a wake needs an agent and the task has none".into()))?;
        let resolved = super::resolver::resolve_agent(tx, &agent).map_err(db)?;
        if let Some(agent) = resolved.as_ref() {
            if agent.status == "archived" {
                return Err(ExecError::Permanent(format!("agent {} is archived", agent.agent_id)));
            }
        }
        // A task's own parties are always addressable; any other target has to be registered.
        let is_party = task.assignee_agent.as_deref() == Some(agent.as_str())
            || task.requester_agent.as_deref() == Some(agent.as_str());
        if resolved.is_none() && !is_party {
            return Err(ExecError::Permanent(format!("agent {agent} is not registered")));
        }
        // Anybody else named by a policy is told only where the assignee may message them.
        let is_owner = task.workflow_owner.as_deref() == Some(agent.as_str());
        if !is_party && !is_owner {
            let from = task.assignee_agent.as_deref().unwrap_or_default();
            if !super::resolver::can_message(tx, from, &agent, Some(&task)).map_err(db)? {
                return Err(ExecError::Permanent(format!("telling {agent} is not permitted by policy")));
            }
        }
        let thread = action
            .target
            .get("thread")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                if task.requester_agent.as_deref() == Some(agent.as_str()) {
                    task.requester_thread.clone()
                } else if task.assignee_agent.as_deref() == Some(agent.as_str()) {
                    task.serving_thread.clone()
                } else {
                    None
                }
            });
        let dispatch_id = stable_id("disp", &[&action.action_id]);
        // Execution is the boundary where a restriction imposed since the decision is enforced: a
        // reason that came from a communication no longer permitted is dropped, and a wake with
        // nothing left is refused and escalated (R3-03).
        let reasons: Vec<Value> = action.target.get("reasons").and_then(Value::as_array).cloned().unwrap_or_default();
        let kept = super::resolver::allowed_reasons(tx, &action.task_id, &agent, &reasons).map_err(db)?;
        if kept.is_empty() && !reasons.is_empty() {
            return Err(ExecError::Permanent(format!("waking {agent} is no longer permitted by policy")));
        }
        // An external client is told nothing from here: it reads its task.
        if crate::a2a_serve::is_client(tx, &agent).map_err(db)? {
            return Ok(Applied { result_ref: None });
        }
        // An external agent is not run here: what was said to the task is queued for it.
        if crate::a2a_remote::is_remote(tx, &agent).map_err(db)? {
            if task.assignee_agent.as_deref() == Some(agent.as_str()) {
                crate::a2a_remote::queue(tx, &action.task_id, &agent, now).map_err(db)?;
            }
            return Ok(Applied { result_ref: None });
        }
        let request = json!({
            "thread": thread,
            "provider": resolved.as_ref().and_then(|a| a.provider_id.clone()),
            "reasons": kept,
        });
        // A busy agent has read nothing of a wake that has not started, so what comes next joins it:
        // one turn hears all of it, in the order it was said. Only the last wake still to start is
        // looked at, so nothing is heard ahead of a wake in between; and only where both are dropped
        // or kept by the same rule, or the end of the task would take a notice with it.
        let last: Option<(String, String, String, i64, String)> = tx
            .query_row(
                "SELECT d.dispatch_id, d.request_json, d.status, a.epoch, a.validity FROM wake_dispatches d
                   JOIN scheduler_actions a ON a.action_id = d.action_id
                  WHERE d.status IN ('created', 'attempted') AND d.task_id = ?1 AND d.agent_id = ?2
                    AND d.thread_id IS ?3
                  ORDER BY d.rowid DESC LIMIT 1",
                params![action.task_id, agent, thread],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(db)?;
        let waiting = last.filter(|(_, _, status, epoch, validity)| {
            status == "created" && *epoch == action.epoch && *validity == action.validity
        });
        if let Some((waiting_id, stored, ..)) = waiting {
            let mut stored: Value = serde_json::from_str(&stored).unwrap_or(Value::Null);
            if let Some(all) = stored.get_mut("reasons").and_then(Value::as_array_mut) {
                all.extend(kept);
                tx.execute(
                    "UPDATE wake_dispatches SET request_json = ?2 WHERE dispatch_id = ?1",
                    params![waiting_id, stored.to_string()],
                )
                .map_err(db)?;
                return Ok(Applied { result_ref: Some(waiting_id) });
            }
        }
        // A role may lower how often a start that failed is tried again, never raise it.
        let retries = super::resolver::policy_for_task(tx, &action.task_id, Some(&agent)).map_err(db)?.limit("max_retries");
        let attempts = retries.map_or(5, |n| (n + 1).min(5));
        tx.execute(
            "INSERT OR IGNORE INTO wake_dispatches
               (dispatch_id, action_id, task_id, agent_id, thread_id, request_json, status, max_attempts,
                next_attempt_at_ms, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'created', ?8, ?7, ?7)",
            params![dispatch_id, action.action_id, action.task_id, agent, thread, request.to_string(), now, attempts],
        )
        .map_err(db)?;
        Ok(Applied { result_ref: Some(dispatch_id) })
    }
}

/// Step 2, first half: take the next dispatch and record that a call is about to be made. The
/// commit of this transaction is what makes a crash during the call recoverable by `inspect`.
pub(crate) fn begin_attempt(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<Option<DispatchRow>> {
    loop {
        let id: Option<(String, String, i64, String)> = tx
            .query_row(
                "SELECT d.dispatch_id, d.task_id, a.epoch, d.action_id FROM wake_dispatches d
                   JOIN scheduler_actions a ON a.action_id = d.action_id
                  WHERE d.status = 'created' AND d.next_attempt_at_ms <= ?1
                    AND NOT EXISTS (SELECT 1 FROM wake_dispatches older
                          WHERE older.status = 'created' AND older.task_id = d.task_id
                            AND older.agent_id = d.agent_id AND older.thread_id IS d.thread_id
                            AND older.rowid < d.rowid)
                  ORDER BY d.next_attempt_at_ms, d.created_ms, d.dispatch_id LIMIT 1",
                [now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((id, task_id, epoch, _)) = id else { return Ok(None) };
        let (mechanism, task_epoch, state): (String, i64, String) = tx.query_row(
            "SELECT mechanism, mechanism_epoch, mechanism_state FROM tasks WHERE task_id = ?1",
            [&task_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        if mechanism != Mechanism::Managed.as_str() || task_epoch != epoch || state != "stable" {
            tx.execute(
                "UPDATE wake_dispatches SET status = 'cancelled', last_error = 'fenced', finished_ms = ?2 WHERE dispatch_id = ?1",
                params![id, now],
            )?;
            continue;
        }
        tx.execute(
            "UPDATE wake_dispatches SET status = 'attempted', attempts = attempts + 1, attempted_ms = ?2
              WHERE dispatch_id = ?1",
            params![id, now],
        )?;
        return read(tx, &id);
    }
}

fn backoff(attempts: i64) -> i64 {
    outbox::backoff_ms(attempts)
}

// Every change of state below is conditional on the state it was decided from: the row's status and
// its attempt number (the attempt generation). A runtime answer or an inspection result that arrives
// after the row has moved on - another tick retried it, the run completed, it was cancelled - finds
// the condition false, changes nothing, and raises nothing (R3-04). Each returns whether it applied.

/// Step 2, second half: write down what the runtime answered to attempt number `dispatch.attempts`.
pub(crate) fn record_start(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow, outcome: StartOutcome) -> rusqlite::Result<bool> {
    Ok(match outcome {
        StartOutcome::Started { runtime_ref } => {
            tx.execute(
                "UPDATE wake_dispatches SET status = 'started', runtime_ref = ?4, started_ms = ?5, last_error = NULL
                  WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
                params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, runtime_ref, now],
            )? > 0
        }
        StartOutcome::Unavailable(reason) => retry_or_fail(tx, now, dispatch, &reason)?,
        StartOutcome::Rejected(reason) => fail(tx, now, dispatch, &reason, "dispatch_rejected")?,
        StartOutcome::Indeterminate(reason) => mark_unknown(tx, now, dispatch, &reason)?,
    })
}

/// Marks a start refused because the thread is in a turn. A turn has no expected length, so such a
/// refusal is waited out and is not one of the dispatch's attempts.
pub(crate) const BUSY: &str = "busy: ";
const BUSY_RETRY_MS: i64 = 5_000;

/// Only a dispatch the runtime said it never started comes back to `created`.
fn retry_or_fail(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow, reason: &str) -> rusqlite::Result<bool> {
    let blocked = reason.starts_with("blocked: ");
    let busy = reason.starts_with(BUSY);
    if !blocked && !busy && dispatch.attempts >= dispatch.max_attempts {
        return fail(tx, now, dispatch, reason, "dispatch_exhausted");
    }
    let delay = if blocked {
        30_000
    } else if busy {
        BUSY_RETRY_MS
    } else {
        // Waits for a busy thread raised both counts, and do not lengthen the backoff.
        backoff(dispatch.attempts.min(5 - (dispatch.max_attempts - dispatch.attempts)).max(1))
    };
    // `attempts` also names the attempt, so it never goes back: a wait raises the limit instead.
    Ok(tx.execute(
        "UPDATE wake_dispatches SET status = 'created', next_attempt_at_ms = ?4, last_error = ?5,
                max_attempts = max_attempts + ?6
          WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
        params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, now + delay, reason, i64::from(busy)],
    )? > 0)
}

fn fail(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow, reason: &str, escalation: &str) -> rusqlite::Result<bool> {
    let applied = tx.execute(
        "UPDATE wake_dispatches SET status = 'failed', last_error = ?4, finished_ms = ?5
          WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
        params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, reason, now],
    )? > 0;
    if applied {
        outbox::escalate_unknown(tx, now, &dispatch.task_id, &dispatch.dispatch_id, escalation)?;
        crate::a2a_serve::wake_refused(tx, now, &dispatch.task_id, &dispatch.agent_id, reason)?;
    }
    Ok(applied)
}

fn mark_unknown(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow, reason: &str) -> rusqlite::Result<bool> {
    let applied = tx.execute(
        "UPDATE wake_dispatches SET status = 'unknown', last_error = ?4, finished_ms = ?5
          WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
        params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, reason, now],
    )? > 0;
    if applied {
        outbox::escalate_unknown(tx, now, &dispatch.task_id, &dispatch.dispatch_id, "dispatch_outcome_unknown")?;
    }
    Ok(applied)
}

/// Between recording the attempt and calling the runtime, things can change: the task ended and the
/// wake only mattered while it ran, ownership of the task moved, the agent was archived, a policy
/// tightened. Checked again in a transaction of its own right before the call; a dispatch that no
/// longer holds is `cancelled` (guarded like every other change) and the runtime is not called.
/// What happens after this check and before the call cannot be closed from here; the runtime's
/// idempotency by dispatch id and the task's own state cover it.
pub(crate) fn confirm_before_call(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow) -> rusqlite::Result<Option<DispatchRow>> {
    let current = read(tx, &dispatch.dispatch_id)?;
    if !current.is_some_and(|c| c.status == "attempted" && c.attempts == dispatch.attempts) {
        return Ok(None);
    }
    let reasons = &dispatch.request.reasons;
    let kept = super::resolver::allowed_reasons(tx, &dispatch.task_id, &dispatch.agent_id, reasons)?;
    let blocked = kept.is_empty() && !reasons.is_empty();
    let reason = if blocked { Some("blocked_by_policy") } else { hold_failure(tx, dispatch)? };
    let Some(reason) = reason else {
        if kept.len() < reasons.len() {
            tx.execute(
                "UPDATE wake_dispatches SET request_json = json_set(request_json, '$.reasons', json(?4))
                  WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
                params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, Value::Array(kept).to_string()],
            )?;
        }
        return read(tx, &dispatch.dispatch_id);
    };
    let cancelled = tx.execute(
        "UPDATE wake_dispatches SET status = 'cancelled', last_error = ?4, finished_ms = ?5
          WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
        params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, reason, now],
    )? > 0;
    if cancelled && blocked {
        outbox::escalate_unknown(tx, now, &dispatch.task_id, &dispatch.dispatch_id, "wake_blocked_by_policy")?;
    }
    Ok(None)
}

/// The runtime's admission check (P2-B). It is meant to run **inside the transaction that creates
/// the run**, so that it and a cancellation or hand-off are serialized: either the cancellation
/// committed first and the run is refused, or the run exists first and the cancellation revokes it
/// (`revocable`). `None` admits.
pub(crate) fn admission(tx: &Transaction<'_>, dispatch_id: &str, thread: &str) -> rusqlite::Result<Option<&'static str>> {
    let Some(dispatch) = read(tx, dispatch_id)? else { return Ok(Some("unknown_dispatch")) };
    if dispatch.status != "attempted" {
        return Ok(Some("not_being_attempted"));
    }
    if let Some(reason) = hold_failure(tx, &dispatch)? {
        return Ok(Some(reason));
    }
    let reasons = &dispatch.request.reasons;
    let kept = super::resolver::allowed_reasons(tx, &dispatch.task_id, &dispatch.agent_id, reasons)?;
    if kept.is_empty() && !reasons.is_empty() {
        return Ok(Some("blocked_by_policy"));
    }
    if super::resolver::resolve_agent(tx, &dispatch.agent_id)?.is_none_or(|a| a.status == "archived") {
        return Ok(Some("agent_unavailable"));
    }
    // One turn per thread at a time, whatever the provider keeps.
    let busy: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running'))",
        [thread],
        |r| r.get(0),
    )?;
    // Waited for like a turn, for as long as the task's deadline allows.
    let busy = busy || crate::a2a_serve::behind_another(tx, &dispatch.task_id, &dispatch.agent_id, thread)?;
    Ok(busy.then_some("thread_busy"))
}

/// Admitted or possibly admitted dispatches whose run must be stopped: the task was canceled, or its
/// mechanism changed hands. A task that completed does **not** revoke: the run that reported the
/// completion is still finishing.
pub(crate) fn revocable(tx: &Transaction<'_>) -> rusqlite::Result<Vec<DispatchRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM wake_dispatches d
          WHERE d.status IN ('attempted', 'started') AND EXISTS (
                SELECT 1 FROM tasks t JOIN scheduler_actions a ON a.task_id = t.task_id
                 WHERE a.action_id = d.action_id
                   AND (t.mechanism != 'managed' OR t.mechanism_epoch != a.epoch
                        OR ((t.state = 'TASK_STATE_CANCELED' OR t.failure_reason = 'deadline')
                            AND a.validity = 'obsolete_on_terminal')))"
    ))?;
    let rows = stmt.query_map([], row)?.collect();
    rows
}

pub(crate) fn mark_revoked(tx: &Transaction<'_>, now: i64, dispatch: &DispatchRow) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE wake_dispatches SET status = 'cancelled', last_error = 'revoked', finished_ms = ?4
          WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
        params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, now],
    )? > 0)
}

/// Why a dispatch may no longer be called, or `None`.
fn hold_failure(tx: &Transaction<'_>, dispatch: &DispatchRow) -> rusqlite::Result<Option<&'static str>> {
    let (mechanism, task_epoch, state, task_state, epoch, validity): (String, i64, String, String, i64, String) = tx.query_row(
        "SELECT t.mechanism, t.mechanism_epoch, t.mechanism_state, t.state, a.epoch, a.validity
           FROM tasks t JOIN scheduler_actions a ON a.task_id = t.task_id
          WHERE a.action_id = ?1",
        [&dispatch.action_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
    )?;
    if mechanism != Mechanism::Managed.as_str() || task_epoch != epoch || state != "stable" {
        return Ok(Some("fenced"));
    }
    let ended = matches!(
        task_state.as_str(),
        "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
    );
    if ended && validity == "obsolete_on_terminal" {
        return Ok(Some("task_ended"));
    }
    // A resume decided before a person refused is not carried out after it. A wake with any other
    // reason, such as a message, has something new to say and goes on.
    let reasons = &dispatch.request.reasons;
    if !reasons.is_empty()
        && reasons.iter().all(|reason| reason["purpose"] == "stall_resume")
        && super::approval::stale_resume(tx, &dispatch.task_id, &dispatch.action_id, &dispatch.agent_id)?
    {
        return Ok(Some("denied"));
    }
    Ok(None)
}

/// Step 5: the runtime reports that the run ended. Completion does not decide the task:
/// a task that is still `WORKING` after its run ended is `turn_ended`'s business. Accepted only for
/// a run that is attempted or started; an `unknown` dispatch has already been given to a person.
pub(crate) fn record_completion(tx: &Transaction<'_>, now: i64, dispatch_id: &str, ok: bool) -> rusqlite::Result<bool> {
    let changed = tx.execute(
        "UPDATE wake_dispatches SET status = 'completed', outcome = ?2, finished_ms = ?3
          WHERE dispatch_id = ?1 AND status IN ('started', 'attempted')",
        params![dispatch_id, if ok { "ok" } else { "failed" }, now],
    )?;
    Ok(changed > 0)
}

/// How often a run the runtime has confirmed is looked up again. Normally the runtime reports
/// completion itself (`record_completion`); this is the fallback for one that does not.
pub(crate) const POLL_MS: i64 = 60_000;

/// Dispatches that need the runtime asked, oldest first, at most `limit`:
/// * an attempt that has had `grace_ms` without an answer (the process that made it is gone, or hung);
/// * a confirmed run not looked at for `POLL_MS`.
/// Nothing here starts anything.
pub(crate) fn needing_inspection(tx: &Transaction<'_>, now: i64, grace_ms: i64, limit: usize) -> rusqlite::Result<Vec<DispatchRow>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS} FROM wake_dispatches
          WHERE (status = 'attempted' AND attempted_ms <= ?1)
             OR (status = 'started' AND COALESCE(inspected_ms, started_ms, 0) <= ?2)
          ORDER BY COALESCE(inspected_ms, started_ms, attempted_ms), dispatch_id LIMIT ?3"
    ))?;
    let rows = stmt
        .query_map(params![now - grace_ms, now - POLL_MS, i64::try_from(limit).unwrap_or(i64::MAX)], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Applies `inspect`'s answer to a dispatch that has no confirmed end, guarded by the state the
/// dispatch was read in. Returns what happened; `"stale"` means the row had already moved on.
pub(crate) fn reconcile_one(
    tx: &Transaction<'_>,
    now: i64,
    dispatch: &DispatchRow,
    inspection: Inspection,
) -> rusqlite::Result<&'static str> {
    let applied = |changed: usize, what: &'static str| if changed > 0 { what } else { "stale" };
    Ok(match (dispatch.status.as_str(), inspection) {
        // The runtime never saw it: nothing can have happened, so starting again is safe. This is
        // only as good as the runtime's word: it must say NotFound only when it can establish that
        // the dispatch did not start (see `AgentRuntime::inspect`).
        ("attempted", Inspection::NotFound) => {
            applied(usize::from(retry_or_fail(tx, now, dispatch, "attempt was never received by the runtime")?), "retry")
        }
        ("started", Inspection::Running { .. }) => applied(
            tx.execute("UPDATE wake_dispatches SET inspected_ms = ?4 WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3", params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, now])?,
            "still_running",
        ),
        (_, Inspection::Running { runtime_ref }) => applied(
            tx.execute(
                "UPDATE wake_dispatches SET status = 'started', runtime_ref = ?4, started_ms = COALESCE(started_ms, ?5), inspected_ms = ?5
                  WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
                params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, runtime_ref, now],
            )?,
            "started",
        ),
        (_, Inspection::Finished { runtime_ref, ok }) => applied(
            tx.execute(
                "UPDATE wake_dispatches SET status = 'completed', runtime_ref = ?4, outcome = ?5,
                        started_ms = COALESCE(started_ms, ?6), finished_ms = ?6
                  WHERE dispatch_id = ?1 AND status = ?2 AND attempts = ?3",
                params![dispatch.dispatch_id, dispatch.status, dispatch.attempts, runtime_ref, if ok { "ok" } else { "failed" }, now],
            )?,
            "completed",
        ),
        // We were told it started and the runtime has no record: it was lost, and what it did
        // before it was lost cannot be known.
        ("started", Inspection::NotFound) => {
            applied(usize::from(mark_unknown(tx, now, dispatch, "runtime lost a run it had confirmed")?), "unknown")
        }
        (_, Inspection::Unknown | Inspection::NotFound) => {
            applied(usize::from(mark_unknown(tx, now, dispatch, "runtime cannot say whether the run happened")?), "unknown")
        }
    }
    )
}
