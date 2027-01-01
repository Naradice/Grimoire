//! What was asked of a publication that names a thread, and whether it was taken: who, which thread,
//! which task and when. Never a token, a message or an id the client chose.
//!
//! Rows are only added: the database refuses to change or remove one. That guards against code, not
//! against whoever can open the file. Nothing is pruned; how long to keep them is the person's choice.
//!
//! Not recorded: reads (`tasks`, `tasks/{id}`, subscriptions), a request whose token names no client
//! (a revoked one among them), and a body too large to be read at all.

use super::target_of;
use crate::a2a::model::rfc3339;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

/// Refusals kept for one client and publication in a day. The request is refused the same beyond it;
/// one row says that more were not recorded. What was taken is always recorded. A proposed value.
const REFUSALS_A_DAY: i64 = 1_000;
const NOT_RECORDED: &str = "refused_more_not_recorded";

/// Entries answered at once.
const PAGE: i64 = 200;

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS served_audit (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            at_ms INTEGER NOT NULL,
            publication TEXT NOT NULL,
            client TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            task_id TEXT,
            outcome TEXT NOT NULL,
            max_mode TEXT
        );
        CREATE TRIGGER IF NOT EXISTS served_audit_unchanged BEFORE UPDATE ON served_audit
        BEGIN SELECT RAISE(ABORT, 'served_audit is append only'); END;
        CREATE TRIGGER IF NOT EXISTS served_audit_kept BEFORE DELETE ON served_audit
        BEGIN SELECT RAISE(ABORT, 'served_audit is append only'); END;
        CREATE INDEX IF NOT EXISTS served_audit_by_client ON served_audit (client, at_ms);
        CREATE INDEX IF NOT EXISTS served_audit_by_task ON served_audit (task_id, outcome, at_ms);
        -- The same message sent again, counted on the row of the first time in a day. The row stays as
        -- it was written.
        CREATE TABLE IF NOT EXISTS served_repeats (
            seq INTEGER PRIMARY KEY NOT NULL,
            more INTEGER NOT NULL,
            last_ms INTEGER NOT NULL
        );",
    )?;
    let limited: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('served_audit') WHERE name = 'max_mode')",
        [],
        |r| r.get(0),
    )?;
    if !limited {
        tx.execute("ALTER TABLE served_audit ADD COLUMN max_mode TEXT", [])?;
    }
    Ok(())
}

/// Adds an entry, if the name is or was a publication that names a thread. `task` is kept only where it
/// is a task of this client's, so that nothing it wrote gets in.
pub(crate) fn record(
    tx: &Transaction<'_>, now: i64, publication: &str, client: &str, task: Option<&str>, outcome: &'static str,
) -> rusqlite::Result<()> {
    let Some(thread) = target_of(tx, publication)? else { return Ok(()) };
    if outcome == "repeated" {
        let first: Option<i64> = tx
            .query_row(
                "SELECT seq FROM served_audit
                  WHERE task_id = ?1 AND outcome = 'repeated' AND at_ms > ?2 AND client = ?3 AND publication = ?4
                  ORDER BY seq DESC LIMIT 1",
                params![task, now - 86_400_000, client, publication],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(first) = first {
            tx.execute(
                "INSERT INTO served_repeats (seq, more, last_ms) VALUES (?1, 1, ?2)
                 ON CONFLICT(seq) DO UPDATE SET more = more + 1, last_ms = ?2",
                params![first, now],
            )?;
            return Ok(());
        }
    }
    let mut outcome = outcome;
    if outcome.starts_with("refused") || outcome == "failed" {
        let kept: i64 = tx.query_row(
            "SELECT COUNT(*) FROM (SELECT 1 FROM served_audit
               WHERE client = ?1 AND at_ms > ?2 AND publication = ?3
                 AND (outcome LIKE 'refused%' OR outcome = 'failed') AND outcome <> ?4 LIMIT ?5)",
            params![client, now - 86_400_000, publication, NOT_RECORDED, REFUSALS_A_DAY],
            |r| r.get(0),
        )?;
        if kept >= REFUSALS_A_DAY {
            let said: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM served_audit
                   WHERE client = ?1 AND at_ms > ?2 AND publication = ?3 AND outcome = ?4)",
                params![client, now - 86_400_000, publication, NOT_RECORDED],
                |r| r.get(0),
            )?;
            if said {
                return Ok(());
            }
            outcome = NOT_RECORDED;
        }
    }
    tx.execute(
        "INSERT INTO served_audit (at_ms, publication, client, thread_id, task_id, outcome, max_mode)
         VALUES (?1, ?2, ?3, ?4, (SELECT task_id FROM tasks WHERE task_id = ?5 AND requester_agent = ?6), ?7,
                 (SELECT permission_limit FROM served_publications WHERE name = ?2))",
        params![now, publication, client, thread, task, super::client_agent(client), outcome],
    )?;
    Ok(())
}

/// The entries of one publication after `after`, the oldest first, each with how its task stands now.
pub(crate) fn entries(tx: &Transaction<'_>, publication: &str, after: i64) -> rusqlite::Result<Value> {
    let found: Vec<(i64, Value)> = tx
        .prepare(
            "SELECT a.seq, a.at_ms, a.client, a.thread_id, a.task_id, a.outcome, t.state, t.failure_reason, a.max_mode,
                    r.more, r.last_ms
               FROM served_audit a LEFT JOIN tasks t ON t.task_id = a.task_id
               LEFT JOIN served_repeats r ON r.seq = a.seq
              WHERE a.publication = ?1 AND a.seq > ?2 ORDER BY a.seq LIMIT ?3",
        )?
        .query_map(params![publication, after, PAGE], |r| {
            let seq: i64 = r.get(0)?;
            Ok((
                seq,
                json!({
                    "seq": seq,
                    "at": rfc3339(r.get(1)?),
                    "publication": publication,
                    "client": r.get::<_, String>(2)?,
                    "threadId": r.get::<_, String>(3)?,
                    "taskId": r.get::<_, Option<String>>(4)?,
                    "outcome": r.get::<_, String>(5)?,
                    "taskState": r.get::<_, Option<String>>(6)?,
                    "failureReason": r.get::<_, Option<String>>(7)?,
                    "maxPermissionMode": r.get::<_, Option<String>>(8)?,
                    // How many times in all this row stands for, and when the last was.
                    "count": 1 + r.get::<_, Option<i64>>(9)?.unwrap_or(0),
                    "lastAt": rfc3339(r.get::<_, Option<i64>>(10)?.unwrap_or(r.get(1)?)),
                }),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let next = found.last().filter(|_| found.len() as i64 == PAGE).map(|(seq, _)| *seq);
    Ok(json!({ "entries": found.into_iter().map(|(_, entry)| entry).collect::<Vec<_>>(), "nextAfter": next }))
}
