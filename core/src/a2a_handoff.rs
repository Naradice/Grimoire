//! Giving managed tasks back to the legacy path (doc 07 section 3), for when the managed path is at
//! fault. One transaction per call: the task's pending actions and waits end, its mechanism becomes
//! `legacy` under a new epoch, and its requester is left one notice. From that commit on only the
//! plugin tells the requester anything; before it only Core did. Runs already going are not stopped,
//! and no task is canceled.

use crate::a2a::manager::{self, A2aError, Ctx};
use crate::a2a::decider::PolicyDecider;
use crate::events::DurableEvent;
use crate::runs::Runs;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS legacy_notices (
            notice_id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            text TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            delivered_ms INTEGER,
            UNIQUE (thread_id, task_id)
        );",
    )
}

/// Notices not delivered within this time are dropped.
const KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// Hands off one task, or every open managed one. Returns the tasks handed off; repeating it
/// finds nothing left to do.
pub(crate) fn to_legacy(runs: &Runs, task: Option<&str>, now: i64) -> Result<Vec<String>, A2aError> {
    runs.with_transaction(|tx| {
        let open: Vec<(String, Option<String>, String)> = tx
            .prepare(
                "SELECT task_id, requester_thread, state FROM tasks
                  WHERE mechanism = 'managed' AND (?1 IS NULL OR task_id = ?1)
                    AND state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
            )?
            .query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ctx = Ctx::new(now, &PolicyDecider);
        for (task_id, requester, state) in &open {
            tx.execute(
                "UPDATE scheduler_actions SET status = 'abandoned', abandon_reason = 'handoff', finished_ms = ?2,
                        claim_token = NULL, lease_until_ms = NULL
                  WHERE task_id = ?1 AND status IN ('pending', 'claimed')",
                params![task_id, now],
            )?;
            tx.execute("UPDATE task_waits SET status = 'cancelled' WHERE task_id = ?1 AND status = 'active'", [task_id])?;
            // A run already going is left to finish; one not yet started is refused at admission.
            tx.execute(
                "UPDATE wake_dispatches SET status = 'completed', settled_ms = ?2, finished_ms = ?2
                  WHERE task_id = ?1 AND status = 'started'",
                params![task_id, now],
            )?;
            tx.execute(
                "UPDATE tasks SET mechanism = 'legacy', mechanism_epoch = mechanism_epoch + 1 WHERE task_id = ?1",
                [task_id],
            )?;
            manager::record_event(tx, &mut ctx, task_id, "mechanism_handoff", json!({ "to": "legacy" }), "human", None, &manager::Remote::default())?;
            if let Some(thread) = requester {
                let latest: Option<Option<String>> = tx
                    .query_row(
                        "SELECT json_extract(status_message_json, '$.parts[0].text') FROM tasks WHERE task_id = ?1",
                        [task_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let text = format!(
                    "[Grimoire] Task {task_id} is no longer managed by Core (state {state}). {}\nYou will not be woken for it again.",
                    latest.flatten().map(|l| format!("Latest: {}.", l.chars().take(600).collect::<String>())).unwrap_or_default(),
                );
                tx.execute(
                    "INSERT OR IGNORE INTO legacy_notices (notice_id, thread_id, task_id, text, created_ms)
                     VALUES ('notice-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4)",
                    params![thread, task_id, text, now],
                )?;
            }
        }
        Ok::<_, A2aError>((open.into_iter().map(|(id, _, _)| id).collect(), ctx.feed))
    })
}

pub(crate) fn notices(runs: &Runs, thread: &str, now: i64) -> rusqlite::Result<Vec<Value>> {
    runs.with_transaction(|tx| {
        tx.execute("DELETE FROM legacy_notices WHERE created_ms < ?1", [now - KEPT_MS])?;
        let found = tx
            .prepare("SELECT notice_id, text FROM legacy_notices WHERE thread_id = ?1 AND delivered_ms IS NULL ORDER BY rowid")?
            .query_map([thread], |r| Ok(json!({ "id": r.get::<_, String>(0)?, "text": r.get::<_, String>(1)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })
}

pub(crate) fn delivered(runs: &Runs, id: &str, now: i64) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        tx.execute("UPDATE legacy_notices SET delivered_ms = ?2 WHERE notice_id = ?1 AND delivered_ms IS NULL", params![id, now])?;
        Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
    })
}

/// The threads that have a notice waiting, so one whose chat is closed can be opened to hear it.
pub(crate) fn threads_with_notices(runs: &Runs, now: i64) -> rusqlite::Result<Vec<String>> {
    runs.with_transaction(|tx| {
        let found = tx
            .prepare("SELECT DISTINCT thread_id FROM legacy_notices WHERE delivered_ms IS NULL AND created_ms >= ?1")?
            .query_map([now - KEPT_MS], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })
}
