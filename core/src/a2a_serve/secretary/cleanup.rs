//! Stopping what a grant no longer covers, and saying where that fails.
//!
//! What a grant refuses does not wait for this: every request, run and wake reads the grant itself.
//! This only ends what was already under way, so it is done apart from the change that calls for it,
//! tried again until it works, and written down while it does not.

use super::{NOTICE_THREAD, OPEN, Row, Scope, covers, limit_of, made_row, now_ms, over, record, scope_of_row};
use crate::a2a::lineage;
use crate::a2a::manager::{self, A2aError, Ctx};
use crate::a2a::model::rfc3339;
use crate::profiles::permission_rank;
use crate::provider::PermissionMode;
use crate::{AppState, inbox_tools, provider_http};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};

/// The longest wait between two tries.
const LONGEST_WAIT_MS: i64 = 60_000;
/// A success is written down at most this often.
const SUCCESS_EVERY_MS: i64 = 5_000;

pub(super) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS secretary_health (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            last_success_ms INTEGER,
            failures INTEGER NOT NULL DEFAULT 0,
            failing_since_ms INTEGER,
            last_failure_ms INTEGER,
            last_error TEXT,
            next_try_ms INTEGER NOT NULL DEFAULT 0,
            told INTEGER NOT NULL DEFAULT 0
        );
        INSERT OR IGNORE INTO secretary_health (id) VALUES (1);
        -- The turns a session's process began by itself in the secretary's work, which name no task.
        CREATE TABLE IF NOT EXISTS secretary_turns (
            run_id TEXT PRIMARY KEY NOT NULL,
            task_id TEXT NOT NULL
        );
        -- Runs that are to be stopped.
        CREATE TABLE IF NOT EXISTS secretary_stop (run_id TEXT PRIMARY KEY NOT NULL);",
    )
}

/// The task of the secretary's tree that `run` is about.
fn task_of_run(tx: &Transaction<'_>, run: &str, agent: &str) -> rusqlite::Result<Option<String>> {
    let named = lineage::task_named_by_run(tx, run, agent).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if let Some(task) = named {
        return Ok(Some(task.task_id));
    }
    tx.query_row("SELECT task_id FROM secretary_turns WHERE run_id = ?1", [run], |r| r.get(0)).optional()
}

/// Asked when a session's process has begun a turn by itself, after `last_run`. The turn has the mode
/// of the session, which may be more than the grant now says, or the grant may cover it no longer:
/// then it is stopped.
pub(crate) fn note_own_turn(tx: &Transaction<'_>, last_run: &str, run: &str) -> rusqlite::Result<()> {
    if !super::kept_tables(tx)? {
        return Ok(());
    }
    let found: Option<(Option<String>, String)> = tx
        .query_row("SELECT agent_id, permission_mode FROM runs WHERE id = ?1", [last_run], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((Some(agent), mode)) = found else { return Ok(()) };
    let Some(task) = task_of_run(tx, last_run, &agent)? else { return Ok(()) };
    let Some(row) = over(tx, &task)? else { return Ok(()) };
    tx.execute("INSERT OR IGNORE INTO secretary_turns (run_id, task_id) VALUES (?1, ?2)", [run, &task])?;
    let stop = match covers(tx, &row)? {
        Err(_) => matches!(scope_of_row(tx, &row, row.task_id == task)?, Scope::Refused(_)),
        Ok(grant) => {
            row.kind == "developer"
                && limit_of(&grant.spec).and_then(|limit| PermissionMode::parse(limit).ok()).is_some_and(|limit| {
                    PermissionMode::parse(&mode).is_ok_and(|mode| permission_rank(mode) > permission_rank(limit))
                })
        }
    };
    if stop {
        tx.execute("INSERT OR IGNORE INTO secretary_stop (run_id) VALUES (?1)", [run])?;
        record(tx, "core", None, "stop", "own_turn_above_grant", None, Some(&task))?;
    }
    Ok(())
}

// ---- Tasks --------------------------------------------------------------------------------

/// The secretary's rows with anything still open under them that the grant no longer covers.
fn uncovered(tx: &Transaction<'_>) -> rusqlite::Result<Vec<(Row, &'static str)>> {
    let open: Vec<String> = tx
        .prepare(&format!(
            "SELECT s.task_id FROM secretary_tasks s WHERE EXISTS
               (SELECT 1 FROM tasks t WHERE t.root_task_id = s.task_id AND t.{OPEN})"
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut found = Vec::new();
    for task in open {
        let Some(row) = made_row(tx, &task)? else { continue };
        if let Err(why) = covers(tx, &row)? {
            found.push((row, why));
        }
    }
    Ok(found)
}

/// The open tasks a row that is no longer covered ends: a message, or a developer with everything
/// under it.
fn ended_by(tx: &Transaction<'_>, row: &Row) -> rusqlite::Result<Vec<String>> {
    let sql = if row.kind == "developer" {
        format!(
            "WITH RECURSIVE down(id) AS (
                SELECT ?1 UNION SELECT t.task_id FROM tasks t JOIN down ON t.parent_task_id = down.id)
             SELECT t.task_id FROM tasks t JOIN down ON down.id = t.task_id WHERE t.{OPEN}"
        )
    } else {
        format!("SELECT task_id FROM tasks WHERE task_id = ?1 AND {OPEN}")
    };
    tx.prepare(&sql)?.query_map([&row.task_id], |r| r.get(0))?.collect()
}

/// Cancels what the grant no longer covers, each row by itself, so that one that cannot be ended
/// does not keep the others.
fn cancel_tasks(state: &AppState) -> Result<(), String> {
    let rows = state
        .runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((uncovered(tx)?, Vec::new())))
        .map_err(|error| error.to_string())?;
    let mut failed = None;
    for (row, why) in rows {
        let done = state.runs.with_transaction(|tx| {
            let client: String =
                tx.query_row("SELECT client FROM secretary_grants WHERE grant_id = ?1", [&row.grant_id], |r| r.get(0))?;
            let mut ctx = Ctx::new(now_ms(), &crate::a2a::decider::PolicyDecider);
            for task in ended_by(tx, &row)? {
                match manager::cancel_task(tx, &mut ctx, &task, "human") {
                    Ok(_) => record(tx, &client, Some(&row.grant_id), "stop", why, Some(&row.target), Some(&task))?,
                    Err(A2aError::NotCancelable) => {}
                    Err(error) => return Err(error),
                }
            }
            Ok::<_, A2aError>(((), ctx.feed))
        });
        if let Err(error) = done {
            failed.get_or_insert_with(|| format!("cancel {}: {error:?}", row.task_id));
        }
    }
    failed.map_or(Ok(()), Err)
}

// ---- Runs ---------------------------------------------------------------------------------

/// The live runs to stop: those marked, and those about work the grant no longer covers. A person's
/// own turn names no task and is left alone.
fn runs_to_stop(tx: &Transaction<'_>) -> rusqlite::Result<Vec<String>> {
    let live: Vec<(String, Option<String>, bool)> = tx
        .prepare(
            "SELECT r.id, t.agent_id, EXISTS (SELECT 1 FROM secretary_stop s WHERE s.run_id = r.id)
               FROM runs r JOIN threads t ON t.id = r.thread_id
              WHERE r.status IN ('queued', 'running') AND EXISTS (SELECT 1 FROM secretary_tasks)",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stop = Vec::new();
    for (run, agent, marked) in live {
        if marked {
            stop.push(run);
            continue;
        }
        let Some(agent) = agent else { continue };
        let Some(task) = task_of_run(tx, &run, &agent)? else { continue };
        let Some(row) = over(tx, &task)? else { continue };
        if !matches!(scope_of_row(tx, &row, row.task_id == task)?, Scope::Refused(_)) {
            continue;
        }
        // What a thread does after it has answered a message is its own.
        let answered: bool = row.kind == "message"
            && tx.query_row(
                "SELECT state IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED') FROM tasks WHERE task_id = ?1",
                [&row.task_id],
                |r| r.get(0),
            )?;
        if !answered {
            stop.push(run);
        }
    }
    Ok(stop)
}

/// Stops them without waiting for their tasks to be ended.
fn stop_runs(state: &AppState) -> Result<(), String> {
    let runs = state
        .runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((runs_to_stop(tx)?, Vec::new())))
        .map_err(|error| error.to_string())?;
    let mut failed = None;
    for run in runs {
        // One that ended meanwhile is no failure.
        if matches!(provider_http::stop_run(state, &run), Err(crate::workflow::Error::Database)) {
            failed.get_or_insert_with(|| format!("stop {run}: database"));
        }
    }
    failed.map_or(Ok(()), Err)
}

// ---- Health -------------------------------------------------------------------------------

/// The clients a failure concerns: those with work left over, or else all that were ever granted.
fn concerned(tx: &Transaction<'_>) -> rusqlite::Result<Vec<String>> {
    let mut clients: Vec<String> = Vec::new();
    for (row, _) in uncovered(tx).unwrap_or_default() {
        let client = tx.query_row("SELECT client FROM secretary_grants WHERE grant_id = ?1", [&row.grant_id], |r| r.get(0))?;
        if !clients.contains(&client) {
            clients.push(client);
        }
    }
    if clients.is_empty() {
        clients = tx.prepare("SELECT DISTINCT client FROM secretary_grants")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    }
    Ok(clients)
}

/// Writes down how a try went. A streak of failures is audited when it begins, when its reason
/// changes and when it ends.
fn outcome(state: &AppState, result: &Result<(), String>) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        let now = now_ms();
        let (failures, last_error, last_success): (i64, Option<String>, Option<i64>) = tx.query_row(
            "SELECT failures, last_error, last_success_ms FROM secretary_health WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        match result {
            Ok(()) => {
                if failures > 0 {
                    for client in concerned(tx)? {
                        record(tx, &client, None, "cleanup", "recovered", None, None)?;
                    }
                }
                if failures > 0 || last_success.is_none_or(|at| now - at >= SUCCESS_EVERY_MS) {
                    tx.execute(
                        "UPDATE secretary_health SET last_success_ms = ?1, failures = 0, failing_since_ms = NULL,
                                next_try_ms = 0, told = 0 WHERE id = 1",
                        [now],
                    )?;
                }
            }
            Err(error) => {
                let error: String = error.chars().take(200).collect();
                if failures == 0 || last_error.as_deref() != Some(error.as_str()) {
                    for client in concerned(tx)? {
                        record(tx, &client, None, "cleanup", "failed", Some(&error), None)?;
                    }
                }
                let wait = (1_000_i64 << failures.min(16)).min(LONGEST_WAIT_MS);
                tx.execute(
                    "UPDATE secretary_health SET failures = failures + 1,
                            failing_since_ms = COALESCE(failing_since_ms, ?1), last_failure_ms = ?1, last_error = ?2,
                            next_try_ms = ?1 + ?3 WHERE id = 1",
                    params![now, error, wait],
                )?;
            }
        }
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

/// Puts a notice of a failing streak into the inbox, once. It does not go through the kept notices,
/// which may be what is failing.
fn tell(state: &AppState) -> rusqlite::Result<()> {
    let failing: Option<(i64, String)> = state.runs.with_transaction(|tx| {
        let found = tx
            .query_row(
                "SELECT failing_since_ms, last_error FROM secretary_health WHERE id = 1 AND failures > 0 AND told = 0",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })?;
    let Some((since, error)) = failing else { return Ok(()) };
    let id = format!("cleanup-{since}");
    let key = format!("grimoire:secretary:{}:{id}", state.runs.core_id()?);
    let request = json!({
        "source": { "system": "grimoire", "key": key, "displayName": "Grimoire secretary", "ref": {} },
        "deliverTo": { "mode": "none", "idempotencyGuarantee": "guaranteed" },
        "dangerLevel": "normal",
        "type": "task",
        "title": "Secretary cleanup is failing",
        "question": format!(
            "Since {} Core has not been able to stop all work that a secretary's grant no longer covers. New \
             requests and starts are still refused, and Core keeps trying. Reason: {error}. Check with \
             secretary-grant.cjs list.",
            rfc3339(since)
        ),
    });
    let thread = format!("{NOTICE_THREAD}{id}");
    if matches!(inbox_tools::register_notice(state, &thread, None, &id, &key, &request)?, inbox_tools::Noticed::Kept) {
        state.runs.with_transaction(|tx| {
            tx.execute("UPDATE secretary_health SET told = 1 WHERE id = 1", [])?;
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        })?;
    }
    Ok(())
}

fn report(state: &AppState, result: &Result<(), String>) {
    if let Err(error) = result {
        eprintln!("Could not clean up after a secretary's grant: {error}");
    }
    if let Err(error) = outcome(state, result) {
        eprintln!("Could not record the state of the secretary's cleanup: {error}");
    }
    if let Err(error) = tell(state) {
        eprintln!("Could not tell of the secretary's cleanup: {error}");
    }
}

/// Right after a grant is changed or removed. `false` where something is left for the sweep.
pub(crate) fn now(state: &AppState) -> bool {
    let cancelled = cancel_tasks(state);
    let result = cancelled.and(stop_runs(state));
    report(state, &result);
    result.is_ok()
}

/// On every pass of the scheduler. It never fails the caller.
pub(crate) fn sweep(state: &AppState) {
    // Runs are stopped on every pass, whatever the wait after a failure.
    let stopped = stop_runs(state);
    let due = state
        .runs
        .with_transaction(|tx| {
            let next: i64 = tx.query_row("SELECT next_try_ms FROM secretary_health WHERE id = 1", [], |r| r.get(0))?;
            Ok::<_, rusqlite::Error>((next <= now_ms(), Vec::new()))
        })
        .unwrap_or(true);
    if !due {
        if stopped.is_err() {
            report(state, &stopped);
        }
        return;
    }
    let cancelled = cancel_tasks(state);
    let notices = super::notices(state).map_err(|error| format!("notices: {error}"));
    report(state, &cancelled.and(stopped).and(notices));
}

/// What the person is shown of the cleanup.
pub(crate) fn status(tx: &Transaction<'_>) -> rusqlite::Result<Value> {
    let (last_success, failures, last_failure, error, next): (Option<i64>, i64, Option<i64>, Option<String>, i64) = tx
        .query_row(
            "SELECT last_success_ms, failures, last_failure_ms, last_error, next_try_ms FROM secretary_health WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let mut left: std::collections::BTreeMap<(String, &'static str), i64> = Default::default();
    for (row, why) in uncovered(tx)? {
        let client: String =
            tx.query_row("SELECT client FROM secretary_grants WHERE grant_id = ?1", [&row.grant_id], |r| r.get(0))?;
        *left.entry((client, why)).or_default() += ended_by(tx, &row)?.len() as i64;
    }
    Ok(json!({
        "lastSuccessAt": last_success.map(rfc3339),
        "consecutiveFailures": failures,
        "lastFailureAt": last_failure.map(rfc3339),
        "lastError": error,
        "nextTryAt": (failures > 0).then(|| rfc3339(next)),
        "unprocessed": left.into_iter()
            .map(|((name, reason), tasks)| json!({ "name": name, "reason": reason, "openTasks": tasks }))
            .collect::<Vec<_>>(),
        "runsToStop": runs_to_stop(tx)?.len(),
    }))
}
