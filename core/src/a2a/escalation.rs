//! Escalation: telling a person that something needs them (P1-02).
//!
//! The `Escalate` action does not talk to the person. Its effect is to write a durable
//! escalation record in the action's own transaction; a delivery step then hands the record to an
//! `EscalationSink` (Phase 2: the human inbox). The sink must be idempotent by `escalation_id`,
//! which is what makes at-least-once delivery after a crash harmless.
//!
//! Bounded by construction, so escalation cannot loop:
//! * an escalation that fails to deliver is retried a fixed number of times, then marked
//!   `undeliverable` and left visible; it creates no further escalation;
//! * a failed `Escalate` action (`outbox::fail_and_escalate`) does not escalate itself;
//! * one escalation per `(task, reason, source)` for all time (the action's `once` effect key).

use super::outbox::{self, ActionRow, Applied, ExecError};
use crate::events::DurableEvent;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::Value;

pub(crate) const MAX_DELIVERY_ATTEMPTS: i64 = 6;

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS escalations (
            escalation_id TEXT PRIMARY KEY NOT NULL,
            action_id TEXT NOT NULL UNIQUE REFERENCES scheduler_actions(action_id),
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            destination TEXT NOT NULL,
            reason TEXT NOT NULL,
            detail_json TEXT NOT NULL,
            status TEXT NOT NULL CHECK (status IN ('queued', 'delivering', 'delivered', 'undeliverable')),
            attempts INTEGER NOT NULL DEFAULT 0,
            next_attempt_at_ms INTEGER NOT NULL,
            last_error TEXT,
            created_ms INTEGER NOT NULL,
            finished_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS escalations_due ON escalations (status, next_attempt_at_ms);",
    )
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EscalationItem {
    pub escalation_id: String,
    pub task_id: String,
    pub destination: String,
    pub reason: String,
    pub detail: Value,
    pub attempts: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SinkError {
    /// Try again later.
    Transient(String),
    /// Will never be accepted.
    Permanent(String),
}

pub(crate) trait EscalationSink {
    /// Must be idempotent by `item.escalation_id`.
    fn deliver(&self, item: &EscalationItem) -> Result<(), SinkError>;
}

pub(crate) struct EscalateExecutor;

impl outbox::Executor for EscalateExecutor {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        action: &ActionRow,
        now: i64,
        _feed: &mut Vec<DurableEvent>,
    ) -> Result<Applied, ExecError> {
        let reason = action.target.get("reason").and_then(Value::as_str).unwrap_or("unspecified");
        // "person" is the only destination of Phase 1; `escalation_target` is a wait's on_deadline
        // spelling of the same thing, resolved to a role-specific target in Phase 2.
        let destination = match action.target.get("to").and_then(Value::as_str) {
            None | Some("person" | "escalation_target") => "person",
            Some(other) => return Err(ExecError::Permanent(format!("unsupported escalation destination {other}"))),
        };
        let id = super::ids::stable_id("esc", &[&action.action_id]);
        tx.execute(
            "INSERT OR IGNORE INTO escalations
               (escalation_id, action_id, task_id, destination, reason, detail_json, status, next_attempt_at_ms, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'queued', ?7, ?7)",
            params![id, action.action_id, action.task_id, destination, reason, action.target.to_string(), now],
        )
        .map_err(|e| ExecError::Retry(e.to_string()))?;
        Ok(Applied { result_ref: Some(id) })
    }
}

fn item(r: &rusqlite::Row<'_>) -> rusqlite::Result<EscalationItem> {
    let detail: String = r.get(4)?;
    Ok(EscalationItem {
        escalation_id: r.get(0)?,
        task_id: r.get(1)?,
        destination: r.get(2)?,
        reason: r.get(3)?,
        detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
        attempts: r.get(5)?,
    })
}

const COLUMNS: &str = "escalation_id, task_id, destination, reason, detail_json, attempts";

/// Takes the next due escalation and records the attempt before the sink is called.
pub(crate) fn begin_delivery(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<Option<EscalationItem>> {
    let found = tx
        .query_row(
            &format!(
                "SELECT {COLUMNS} FROM escalations WHERE status = 'queued' AND next_attempt_at_ms <= ?1
                  ORDER BY next_attempt_at_ms, created_ms, escalation_id LIMIT 1"
            ),
            [now],
            item,
        )
        .optional()?;
    let Some(mut found) = found else { return Ok(None) };
    tx.execute(
        "UPDATE escalations SET status = 'delivering', attempts = attempts + 1 WHERE escalation_id = ?1",
        [&found.escalation_id],
    )?;
    found.attempts += 1;
    Ok(Some(found))
}

pub(crate) fn record_delivery(
    tx: &Transaction<'_>,
    now: i64,
    item: &EscalationItem,
    result: Result<(), SinkError>,
) -> rusqlite::Result<()> {
    match result {
        Ok(()) => {
            tx.execute(
                "UPDATE escalations SET status = 'delivered', finished_ms = ?2, last_error = NULL
                  WHERE escalation_id = ?1 AND status != 'undeliverable'",
                params![item.escalation_id, now],
            )?;
        }
        Err(SinkError::Transient(message)) if item.attempts < MAX_DELIVERY_ATTEMPTS => {
            tx.execute(
                "UPDATE escalations SET status = 'queued', next_attempt_at_ms = ?2, last_error = ?3 WHERE escalation_id = ?1",
                params![item.escalation_id, now + outbox::backoff_ms(item.attempts), message],
            )?;
        }
        Err(SinkError::Transient(message) | SinkError::Permanent(message)) => {
            // The end of the line: kept, visible, and not escalated again.
            tx.execute(
                "UPDATE escalations SET status = 'undeliverable', last_error = ?2, finished_ms = ?3 WHERE escalation_id = ?1",
                params![item.escalation_id, message, now],
            )?;
        }
    }
    Ok(())
}

/// At start: a delivery that was in flight is queued again. The sink is idempotent by id.
pub(crate) fn recover(tx: &Transaction<'_>, now: i64) -> rusqlite::Result<usize> {
    tx.execute(
        "UPDATE escalations SET status = 'queued', next_attempt_at_ms = ?1, last_error = 'delivery interrupted'
          WHERE status = 'delivering'",
        [now],
    )
}

pub(crate) fn for_task(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<Vec<(EscalationItem, String)>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {COLUMNS}, status FROM escalations WHERE task_id = ?1 ORDER BY created_ms, escalation_id"
    ))?;
    let rows = stmt
        .query_map([task_id], |r| Ok((item(r)?, r.get::<_, String>(6)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
