//! Persistent wait conditions (ADR-015).
//!
//! A task that is `WORKING` with no run is valid only while it has an *active
//! registered wait*, and every wait has a deadline. "A message might arrive" is
//! not a wait. Waits survive a restart: the timer set is rebuilt from
//! `deadline_at_ms` and each condition is re-checked against current state.

use super::ids::{random_id, stable_id};
use super::manager::{
    A2aError, ApplyStatus, Ctx, Mechanism, RecoveryLimits, Remote, Result, charge_recovery, read_task, record_event,
};
use super::model::TaskState;
use super::outbox::{self, ActionKind, ActionPurpose, EffectMode, NewAction};
use rusqlite::{Transaction, params};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitKind {
    MessageFrom,
    TaskState,
    InboxAnswer,
    ProcessTask,
    Timer,
}

impl WaitKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::MessageFrom => "message_from",
            Self::TaskState => "task_state",
            Self::InboxAnswer => "inbox_answer",
            Self::ProcessTask => "process_task",
            Self::Timer => "timer",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        [Self::MessageFrom, Self::TaskState, Self::InboxAnswer, Self::ProcessTask, Self::Timer]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnDeadline {
    WakeAssignee,
    Escalate,
    FailTask,
}

impl OnDeadline {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::WakeAssignee => "wake_assignee",
            Self::Escalate => "escalate",
            Self::FailTask => "fail_task",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        [Self::WakeAssignee, Self::Escalate, Self::FailTask].into_iter().find(|d| d.as_str() == text)
    }
}

pub(crate) struct RegisterWait {
    pub task_id: String,
    pub kind: WaitKind,
    pub target_ref: Option<String>,
    /// `{"states": [...]}` for `task_state`; `{"intent": "answer"}` optional for `message_from`.
    pub condition: Value,
    pub deadline_at_ms: i64,
    pub on_deadline: OnDeadline,
    pub created_by: String,
}

/// The longest a wait may be, set by Core and never by a role (docs/a2a/05, section 4).
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaitCaps {
    pub max_wait_ms: i64,
}

impl Default for WaitCaps {
    fn default() -> Self {
        Self { max_wait_ms: 24 * 60 * 60 * 1000 }
    }
}

pub(crate) fn register(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, request: RegisterWait, caps: WaitCaps) -> Result<String> {
    let task = read_task(tx, &request.task_id)?;
    if task.state.is_terminal() {
        return Err(A2aError::Unsupported("the task has ended"));
    }
    if request.deadline_at_ms <= ctx.now {
        return Err(A2aError::Invalid("a wait needs a deadline in the future"));
    }
    let assignee = super::manager::read_task(tx, &request.task_id)?.assignee_agent;
    let own = super::resolver::policy_for_task(tx, &request.task_id, assignee.as_deref())?.limit("max_wait_ms");
    if request.deadline_at_ms > ctx.now + own.map_or(caps.max_wait_ms, |ms| ms.min(caps.max_wait_ms)) {
        return Err(A2aError::Invalid("the deadline is beyond the longest wait allowed"));
    }
    let needs_target = !matches!(request.kind, WaitKind::Timer);
    if needs_target && request.target_ref.as_deref().is_none_or(str::is_empty) {
        return Err(A2aError::Invalid("a wait needs a target"));
    }
    let wait_id = random_id(tx, "wait")?;
    tx.execute(
        "INSERT INTO task_waits
           (wait_id, task_id, kind, target_ref, condition_json, deadline_at_ms, on_deadline, created_by, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            wait_id,
            request.task_id,
            request.kind.as_str(),
            request.target_ref,
            request.condition.to_string(),
            request.deadline_at_ms,
            request.on_deadline.as_str(),
            request.created_by,
            ctx.now,
        ],
    )?;
    record_event(
        tx,
        ctx,
        &request.task_id,
        "wait_registered",
        json!({ "waitId": wait_id, "kind": request.kind.as_str(), "target": request.target_ref,
                "deadlineAtMs": request.deadline_at_ms, "onDeadline": request.on_deadline.as_str() }),
        &request.created_by,
        Some(stable_id("evt", &[&wait_id, "registered"])),
        &Remote::default(),
    )?;
    Ok(wait_id)
}

pub(crate) fn has_active(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    let waiting: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_waits WHERE task_id = ?1 AND status = 'active')",
        [task_id],
        |r| r.get(0),
    )?;
    Ok(waiting || super::human::has_open(tx, task_id)?)
}

/// The task ended or was cancelled: its waits end with it, and waits that point
/// at a task of this id are left to the event that ended it.
pub(crate) fn cancel_for_task(tx: &Transaction<'_>, task_id: &str, now: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE task_waits SET status = 'cancelled', closed_ms = ?2 WHERE task_id = ?1 AND status = 'active'",
        params![task_id, now],
    )
}

struct ActiveWait {
    wait_id: String,
    task_id: String,
    kind: WaitKind,
    target_ref: Option<String>,
    condition: Value,
    deadline_at_ms: i64,
    on_deadline: OnDeadline,
    created_ms: i64,
}

fn load_active(tx: &Transaction<'_>, extra: &str, args: &[&dyn rusqlite::ToSql]) -> rusqlite::Result<Vec<ActiveWait>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT wait_id, task_id, kind, target_ref, condition_json, deadline_at_ms, on_deadline, created_ms
           FROM task_waits WHERE status = 'active' {extra} ORDER BY deadline_at_ms, wait_id"
    ))?;
    let rows = stmt
        .query_map(args, |r| {
            let kind: String = r.get(2)?;
            let condition: String = r.get(4)?;
            let on_deadline: String = r.get(6)?;
            Ok(ActiveWait {
                wait_id: r.get(0)?,
                task_id: r.get(1)?,
                kind: WaitKind::parse(&kind).unwrap_or(WaitKind::Timer),
                target_ref: r.get(3)?,
                condition: serde_json::from_str(&condition).unwrap_or(Value::Null),
                deadline_at_ms: r.get(5)?,
                on_deadline: OnDeadline::parse(&on_deadline).unwrap_or(OnDeadline::WakeAssignee),
                created_ms: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// A wait is satisfied at most once; the wake it causes coalesces with another
/// pending wake of the task, so two waits satisfied by one burst of events make one run.
fn satisfy(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, wait: &ActiveWait, cause: &str) -> Result<()> {
    let changed = tx.execute(
        "UPDATE task_waits SET status = 'satisfied', satisfied_event_id = ?2, closed_ms = ?3
          WHERE wait_id = ?1 AND status = 'active'",
        params![wait.wait_id, cause, ctx.now],
    )?;
    if changed == 0 {
        return Ok(());
    }
    let event = record_event(
        tx,
        ctx,
        &wait.task_id,
        "wait_satisfied",
        json!({ "waitId": wait.wait_id, "kind": wait.kind.as_str(), "cause": cause }),
        "scheduler",
        Some(stable_id("evt", &[&wait.wait_id, "satisfied"])),
        &Remote::default(),
    )?;
    let Some(event) = event else { return Ok(()) };
    let task = read_task(tx, &wait.task_id)?;
    if task.state.is_terminal() {
        return Ok(());
    }
    let mut action = NewAction::new(ActionKind::Wake, ActionPurpose::WaitSatisfied, &wait.task_id);
    action.trigger_event_id = event.event_id;
    action.effect_key = format!("wake:{}:wait", wait.task_id);
    action.effect_mode = EffectMode::Coalesce;
    action.target = json!({ "agent": task.assignee_agent, "thread": task.serving_thread });
    outbox::enqueue(tx, ctx.now, &action)?;
    Ok(())
}

/// Called after every stored event: satisfies the waits it answers.
pub(crate) fn on_event(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, event: &super::manager::EventRow) -> Result<()> {
    match event.kind.as_str() {
        "message" => {
            let intent = event.payload.get("intent").and_then(Value::as_str).unwrap_or("info").to_owned();
            if intent == super::manager::STAND_BY {
                return Ok(());
            }
            for wait in load_active(tx, "AND task_id = ?1 AND kind = 'message_from'", &[&event.task_id])? {
                let from_target = wait.target_ref.as_deref() == Some(event.source.as_str());
                let intent_ok = wait
                    .condition
                    .get("intent")
                    .and_then(Value::as_str)
                    .is_none_or(|wanted| wanted == intent);
                if from_target && intent_ok {
                    satisfy(tx, ctx, &wait, &event.event_id)?;
                }
            }
        }
        "status_update" => {
            let Some(to) = event.payload.get("to").and_then(Value::as_str) else { return Ok(()) };
            for wait in load_active(tx, "AND target_ref = ?1 AND kind = 'task_state'", &[&event.task_id])? {
                if states_of(&wait.condition).iter().any(|state| state == to) {
                    satisfy(tx, ctx, &wait, &event.event_id)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn states_of(condition: &Value) -> Vec<String> {
    condition
        .get("states")
        .and_then(Value::as_array)
        .map(|states| states.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// Runs the deadline policy of every wait whose deadline has passed.
pub(crate) fn expire_due(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, limits: &RecoveryLimits) -> Result<usize> {
    let due = load_active(tx, "AND deadline_at_ms <= ?1", &[&ctx.now])?;
    let mut count = 0;
    for wait in due {
        let task = read_task(tx, &wait.task_id)?;
        if task.state.is_terminal() {
            cancel_for_task(tx, &wait.task_id, ctx.now)?;
            continue;
        }
        let changed = tx.execute(
            "UPDATE task_waits SET status = 'expired', closed_ms = ?2 WHERE wait_id = ?1 AND status = 'active'",
            params![wait.wait_id, ctx.now],
        )?;
        if changed == 0 {
            continue;
        }
        count += 1;
        let Some(event) = record_event(
            tx,
            ctx,
            &wait.task_id,
            "wait_expired",
            json!({ "waitId": wait.wait_id, "kind": wait.kind.as_str(), "onDeadline": wait.on_deadline.as_str() }),
            "scheduler",
            Some(stable_id("evt", &[&wait.wait_id, "expired"])),
            &Remote::default(),
        )?
        else {
            continue;
        };
        match wait.on_deadline {
            OnDeadline::WakeAssignee => {
                // A wake caused by running out of time is recovery, not progress: it is charged
                // against the same cumulative budgets as a stall, so a timer that is renewed
                // every turn cannot keep a task alive without limit.
                if task.mechanism == Mechanism::Managed && charge_recovery(tx, ctx, &task, limits)?.is_some() {
                    continue;
                }
                let purpose =
                    if wait.kind == WaitKind::Timer { ActionPurpose::TimerFired } else { ActionPurpose::WaitExpired };
                let mut action = NewAction::new(ActionKind::Wake, purpose, &wait.task_id);
                action.trigger_event_id = event.event_id;
                action.effect_key = format!("wake:{}:wait", wait.task_id);
                action.effect_mode = EffectMode::Coalesce;
                action.target = json!({ "agent": task.assignee_agent, "thread": task.serving_thread });
                outbox::enqueue(tx, ctx.now, &action)?;
            }
            OnDeadline::Escalate => {
                let mut action = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &wait.task_id);
                action.trigger_event_id = event.event_id;
                action.effect_key = format!("escalate:{}:wait_expired:{}", wait.task_id, wait.wait_id);
                action.target = json!({ "to": "escalation_target", "reason": "wait_expired", "waitId": wait.wait_id });
                outbox::enqueue(tx, ctx.now, &action)?;
            }
            OnDeadline::FailTask => {
                super::manager::apply_status(
                    tx,
                    ctx,
                    ApplyStatus {
                        task_id: &wait.task_id,
                        to: TaskState::Failed,
                        message: None,
                        source: "scheduler",
                        event_id: Some(stable_id("evt", &[&wait.wait_id, "fail"])),
                        failure_reason: Some("wait_expired"),
                    },
                )?;
            }
        }
    }
    Ok(count)
}

/// At start: waits that became true while Core was down are satisfied, then
/// those past their deadline are run through their deadline policy.
pub(crate) fn recover(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, limits: &RecoveryLimits) -> Result<()> {
    for wait in load_active(tx, "", &[])? {
        let satisfied: Option<String> = match wait.kind {
            WaitKind::TaskState => {
                let target = wait.target_ref.as_deref().unwrap_or_default();
                let state: Option<String> = tx
                    .query_row("SELECT state FROM tasks WHERE task_id = ?1", [target], |r| r.get(0))
                    .ok();
                state.filter(|state| states_of(&wait.condition).contains(state)).map(|_| "recovered:task_state".to_owned())
            }
            WaitKind::MessageFrom => {
                let found: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM task_events
                      WHERE task_id = ?1 AND kind = 'message' AND source = ?2 AND created_ms >= ?3)",
                    params![wait.task_id, wait.target_ref, wait.created_ms],
                    |r| r.get(0),
                )?;
                found.then(|| "recovered:message".to_owned())
            }
            WaitKind::InboxAnswer => {
                let answered: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM local_inbox WHERE external_id = ?1 AND status = 'answered')",
                        [wait.target_ref.as_deref().unwrap_or_default()],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                answered.then(|| "recovered:inbox".to_owned())
            }
            WaitKind::ProcessTask => {
                let ended: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM background_tasks WHERE task_id = ?1 AND status != 'running')",
                        [wait.target_ref.as_deref().unwrap_or_default()],
                        |r| r.get(0),
                    )
                    .unwrap_or(false);
                ended.then(|| "recovered:process".to_owned())
            }
            WaitKind::Timer => None,
        };
        if let Some(cause) = satisfied {
            satisfy(tx, ctx, &wait, &cause)?;
        }
    }
    expire_due(tx, ctx, limits)?;
    Ok(())
}
