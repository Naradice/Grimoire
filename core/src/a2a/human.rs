//! Waiting for a person (Phase 3, M1). Every question a task's thread asks has a wait: reminders, then
//! an escalation, then the task fails as unanswered. No step calls a model.
//!
//! Nothing here holds a transaction across a request to the inbox server. Reminders and withdrawals are
//! rows in the inbox queue, sent by the same retrying pass as questions; a task fails only after the
//! server has accepted the question's withdrawal, which it refuses once an answer is recorded.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::decider::PolicyDecider;
use super::ids::stable_id;
use super::lineage::{self, Position};
use super::manager::{self, ApplyStatus, Ctx};
use super::model::TaskState;
use super::outbox::{self, ActionKind, ActionPurpose, NewAction};
use super::resolver;
use crate::events::DurableEvent;
use crate::runs::Runs;

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Reminders stay bounded whatever is configured.
const MAX_REMINDERS: i64 = 3;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Times {
    pub remind_every_ms: i64,
    pub reminders: i64,
    pub fail_after_ms: i64,
}

impl Default for Times {
    fn default() -> Self {
        Self { remind_every_ms: DAY, reminders: MAX_REMINDERS, fail_after_ms: 7 * DAY }
    }
}

pub(crate) const SETTING: &str = "a2a_human_wait";

pub(crate) enum ItemState {
    Open,
    Answered,
    /// Withdrawn or forgotten by the server without an answer.
    Gone,
    Unreachable,
}

pub(crate) enum Withdrawal {
    Done,
    /// The server will not: an answer is already recorded.
    Refused,
    Later,
}

pub(crate) trait HumanInbox {
    fn item(&self, server_id: &str) -> ItemState;
    fn withdraw(&self, server_id: &str) -> Withdrawal;
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS human_waits (
            item_id TEXT PRIMARY KEY NOT NULL,
            task_id TEXT NOT NULL,
            asked_ms INTEGER NOT NULL,
            step_ms INTEGER NOT NULL,
            reminders_max INTEGER NOT NULL,
            reminders INTEGER NOT NULL DEFAULT 0,
            escalated_ms INTEGER,
            fail_at_ms INTEGER,
            status TEXT NOT NULL DEFAULT 'open',
            closed_ms INTEGER,
            unreachable_since_ms INTEGER
        );",
    )
}

/// Registers the wait for a question `agent` asked from `thread`, in the transaction that keeps the item.
/// A thread working on no task gets none.
pub(crate) fn open(
    tx: &Transaction<'_>, agent: &str, thread: &str, item: &str, configured: Times, now: i64,
) -> rusqlite::Result<()> {
    let task = match lineage::of_caller(tx, agent, Some(thread)) {
        Ok(Position::Under(task)) if !task.state.is_terminal() => task,
        _ => return Ok(()),
    };
    let policy = resolver::policy_for_task(tx, &task.task_id, Some(agent))?;
    // A role may shorten the wait, never lengthen it.
    let fail_after = policy
        .defaults
        .get("human_wait.fail_after_ms")
        .and_then(Value::as_i64)
        .map_or(configured.fail_after_ms, |own| own.min(configured.fail_after_ms))
        .max(1);
    let reminders = configured.reminders.clamp(0, MAX_REMINDERS);
    // A shortened wait still reminds, then escalates, before it fails.
    let step = configured.remind_every_ms.min(fail_after / (reminders + 2)).max(1);
    let expires = policy.defaults.get("human_wait").and_then(Value::as_str) != Some("no_expiry");
    tx.execute(
        "INSERT OR IGNORE INTO human_waits (item_id, task_id, asked_ms, step_ms, reminders_max, fail_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![item, task.task_id, now, step, reminders, expires.then(|| now + fail_after)],
    )?;
    Ok(())
}

pub(crate) fn has_open(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM human_waits WHERE task_id = ?1 AND status = 'open')",
        [task_id],
        |r| r.get(0),
    )
}

/// The person's answer to `item` (our id or the server's) is being delivered to `thread`.
pub(crate) fn answered(tx: &Transaction<'_>, thread: &str, item: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE human_waits SET status = 'answered', closed_ms = ?3 WHERE status = 'open' AND item_id IN
            (SELECT id FROM grimoire_tool_items WHERE thread_id = ?1 AND (server_id = ?2 OR id = ?2))",
        params![thread, item, now],
    )
    .map(drop)
}

/// A task that ended takes its questions with it. One that completed leaves them open for the person,
/// without reminders.
pub(crate) fn close_for_task(tx: &Transaction<'_>, task_id: &str, ended: TaskState, now: i64) -> rusqlite::Result<()> {
    let status = if ended == TaskState::Completed { "closed" } else { "dropped" };
    tx.execute(
        "UPDATE human_waits SET status = ?2, closed_ms = ?3 WHERE task_id = ?1 AND status = 'open'",
        params![task_id, status, now],
    )
    .map(drop)
}

/// Questions, reminders and notices of permission requests that are still shown and no longer should be.
const OUTDATED: &str = "FROM grimoire_tool_items i
   WHERE i.state = 'sent' AND (EXISTS (SELECT 1 FROM human_waits w
            WHERE (i.id = w.item_id AND w.status = 'dropped') OR (i.thread_id = 'a2a-notice:' || w.item_id AND w.status != 'open'))
     OR (i.thread_id LIKE 'a2a-notice:approval:%' AND NOT EXISTS (SELECT 1 FROM local_inbox q CROSS JOIN task_events e
            ON e.kind = 'approval_wait' AND json_extract(e.payload_json, '$.questionId') = q.external_id
            WHERE q.kind = 'approval' AND q.status = 'open' AND q.closed = 0
              AND json_extract(e.payload_json, '$.period') = substr(i.thread_id, length('a2a-notice:approval:') + 1))))";

pub(crate) fn has_work(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    tx.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM human_waits WHERE status = 'open') OR EXISTS (SELECT 1 {OUTDATED})"),
        [],
        |r| r.get(0),
    )
}

struct Due {
    item: String,
    task: String,
    server_id: Option<String>,
    asked: i64,
    step: i64,
    max: i64,
    reminders: i64,
    escalated: Option<i64>,
    fail_at: Option<i64>,
}

#[derive(PartialEq)]
enum Step {
    Remind,
    Escalate,
    Expire,
}

impl Due {
    fn step(&self, now: i64) -> Option<Step> {
        if self.reminders < self.max {
            (now >= self.asked + self.step * (self.reminders + 1)).then_some(Step::Remind)
        } else if let Some(escalated) = self.escalated {
            // The person has a full step after the escalation, also when Core was down for longer.
            self.fail_at.filter(|at| now >= (*at).max(escalated + self.step)).map(|_| Step::Expire)
        } else {
            (now >= self.asked + self.step * (self.max + 1)).then_some(Step::Escalate)
        }
    }
}

fn read<T>(runs: &Runs, query: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((query(tx)?, Vec::<DurableEvent>::new())))
}

/// One pass over the open waits: whatever is due at `now`, each thing once.
pub(crate) fn tick(runs: &Runs, inbox: &dyn HumanInbox, now: i64) -> rusqlite::Result<()> {
    let due: Vec<Due> = read(runs, |tx| {
        tx.execute(
            &format!("UPDATE grimoire_tool_items SET state = 'withdraw_queued' WHERE id IN (SELECT i.id {OUTDATED})"),
            [],
        )?;
        tx.prepare(
            "SELECT w.item_id, w.task_id, i.server_id, w.asked_ms, w.step_ms, w.reminders_max, w.reminders,
                    w.escalated_ms, w.fail_at_ms
               FROM human_waits w LEFT JOIN grimoire_tool_items i ON i.id = w.item_id
              WHERE w.status = 'open'",
        )?
        .query_map([], |r| {
            Ok(Due {
                item: r.get(0)?,
                task: r.get(1)?,
                server_id: r.get(2)?,
                asked: r.get(3)?,
                step: r.get(4)?,
                max: r.get(5)?,
                reminders: r.get(6)?,
                escalated: r.get(7)?,
                fail_at: r.get(8)?,
            })
        })?
        .collect()
    })?;
    for wait in due {
        let Some(step) = wait.step(now) else { continue };
        // Ask first: an answer already given, or a server that cannot say, means no action.
        let state = wait.server_id.as_deref().map_or(ItemState::Unreachable, |id| inbox.item(id));
        let state = match (state, &step, &wait.server_id) {
            (ItemState::Open, Step::Expire, Some(id)) => match inbox.withdraw(id) {
                Withdrawal::Done => ItemState::Open,
                Withdrawal::Refused => ItemState::Answered,
                Withdrawal::Later => ItemState::Unreachable,
            },
            // Withdrawn by this expiry before a crash kept the rest of it from being written.
            (ItemState::Gone, Step::Expire, Some(id)) => match inbox.withdraw(id) {
                Withdrawal::Done => ItemState::Open,
                _ => ItemState::Gone,
            },
            (state, ..) => state,
        };
        match state {
            ItemState::Answered => reachable(runs, &wait.item, None)?,
            ItemState::Unreachable => reachable(runs, &wait.item, Some(now))?,
            // Dismissed without an answer: the task must not wait in silence.
            ItemState::Gone => apply(runs, &wait, &Step::Escalate, true, now)?,
            ItemState::Open => apply(runs, &wait, &step, false, now)?,
        }
    }
    Ok(())
}

fn reachable(runs: &Runs, item: &str, down_since: Option<i64>) -> rusqlite::Result<()> {
    read(runs, |tx| {
        tx.execute(
            "UPDATE human_waits SET unreachable_since_ms = CASE WHEN ?2 IS NULL THEN NULL
                ELSE COALESCE(unreachable_since_ms, ?2) END WHERE item_id = ?1",
            params![item, down_since],
        )
        .map(drop)
    })
}

fn apply(runs: &Runs, wait: &Due, step: &Step, dismissed: bool, now: i64) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        // Still as read: an answer or a cancel in between wins.
        let unchanged: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM human_waits WHERE item_id = ?1 AND status = 'open' AND reminders = ?2
                    AND escalated_ms IS ?3",
                params![wait.item, wait.reminders, wait.escalated],
                |r| r.get(0),
            )
            .optional()?;
        if unchanged.is_none() {
            return Ok::<_, rusqlite::Error>(((), Vec::new()));
        }
        tx.execute("UPDATE human_waits SET unreachable_since_ms = NULL WHERE item_id = ?1", [&wait.item])?;
        let mut ctx = Ctx::new(now, &PolicyDecider);
        match step {
            Step::Remind => {
                // Reminders that came due while Core was down are one reminder.
                let count = ((now - wait.asked) / wait.step).min(wait.max);
                tx.execute("UPDATE human_waits SET reminders = ?2 WHERE item_id = ?1", params![wait.item, count])?;
                remind(tx, wait, count, now)?;
            }
            Step::Escalate => {
                if dismissed {
                    tx.execute("UPDATE human_waits SET status = 'closed', closed_ms = ?2 WHERE item_id = ?1", params![wait.item, now])?;
                } else {
                    tx.execute("UPDATE human_waits SET escalated_ms = ?2 WHERE item_id = ?1", params![wait.item, now])?;
                }
                let mut action = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &wait.task);
                action.effect_key = format!("escalate:{}:unanswered:{}", wait.task, wait.item);
                action.target = json!({ "to": "escalation_target", "reason": "unanswered_question", "itemId": wait.item });
                outbox::enqueue(tx, now, &action)?;
            }
            Step::Expire => {
                tx.execute("UPDATE human_waits SET status = 'expired', closed_ms = ?2 WHERE item_id = ?1", params![wait.item, now])?;
                tx.execute("UPDATE grimoire_tool_items SET state = 'withdrawn' WHERE id = ?1", [&wait.item])?;
                let task = manager::read_task(tx, &wait.task).map_err(|_| rusqlite::Error::InvalidQuery)?;
                // A task that carried on without the answer is not failed for it.
                // Nor one held by a permission request, which has its own answer to come.
                if matches!(task.state, TaskState::InputRequired | TaskState::AuthRequired)
                    && !super::approval::holds(tx, &wait.task)?
                {
                    manager::apply_status(
                        tx,
                        &mut ctx,
                        ApplyStatus {
                            task_id: &wait.task,
                            to: TaskState::Failed,
                            message: None,
                            source: "scheduler",
                            event_id: Some(stable_id("evt", &[&wait.item, "unanswered"])),
                            failure_reason: Some("unanswered"),
                        },
                    )
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                }
            }
        }
        Ok(((), ctx.feed))
    })
}

/// The reminder is an inbox item of its own, queued here so that it is sent exactly once.
fn remind(tx: &Transaction<'_>, wait: &Due, count: i64, now: i64) -> rusqlite::Result<()> {
    let number = count.to_string();
    let id = stable_id("rem", &[&wait.item, &number]);
    let thread = format!("a2a-notice:{}", wait.item);
    let key = format!("grimoire:a2a-notice:{}:{number}", wait.item);
    let target = json!({ "conversationId": thread });
    let mut request = json!({
        "source": { "system": "grimoire", "key": key, "displayName": "Grimoire tasks", "ref": target },
        // Answering a reminder is not answering the question: Core takes it and does nothing.
        "deliverTo": {
            "mode": "adapter", "adapter": crate::a2a_inbox::ADAPTER,
            "target": { "reminderFor": wait.item, "conversationId": thread },
            "idempotencyGuarantee": "guaranteed"
        },
        "dangerLevel": "normal",
        "type": "task",
        "title": format!("Reminder {count} of {}: a task is waiting for your answer", wait.max),
        "question": format!("Task {} is waiting. Answer its question in the inbox; this reminder needs no answer.", wait.task),
    });
    // The notice's thread is made up. The question's own, or its task, says whose it is.
    let asked_from: Option<String> = tx
        .query_row("SELECT thread_id FROM grimoire_tool_items WHERE id = ?1", [&wait.item], |r| r.get(0))
        .optional()?;
    crate::inbox_tools::name_vault(tx, asked_from.as_deref().unwrap_or(&thread), Some(&wait.task), &mut request)?;
    tx.execute(
        "INSERT OR IGNORE INTO grimoire_tool_items (id, thread_id, operation_id, source_key, request, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)",
        params![id, thread, format!("remind-{number}"), key, request.to_string(), now],
    )
    .map(drop)
}

/// What a surface shows on a thread whose task waits for a person.
pub(crate) fn waiting_on(db: &Connection, thread: &str) -> rusqlite::Result<Option<Value>> {
    db.query_row(
        "SELECT w.task_id, MIN(w.unreachable_since_ms) FROM human_waits w
           JOIN grimoire_tool_items i ON i.id = w.item_id
           JOIN tasks t ON t.task_id = w.task_id
          WHERE i.thread_id = ?1 AND w.status = 'open' AND t.state = 'TASK_STATE_INPUT_REQUIRED'
          GROUP BY w.task_id LIMIT 1",
        [thread],
        |r| Ok(json!({ "taskId": r.get::<_, String>(0)?, "inboxDownSinceMs": r.get::<_, Option<i64>>(1)? })),
    )
    .optional()
}
