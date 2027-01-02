//! Stopping what a grant no longer covers, and saying where that fails.
//!
//! What a grant refuses does not wait for this: every request, run and wake reads the grant itself.
//! This only ends what was already under way, so it is done apart from the change that calls for it,
//! tried again until it works, and written down while it does not.
//!
//! Each thing to be done (a run to stop, a task to cancel, a warning, a notice) is tried by itself and
//! waits for itself: one that keeps failing neither stops another nor puts off its next try.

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
        CREATE TABLE IF NOT EXISTS secretary_stop (run_id TEXT PRIMARY KEY NOT NULL);
        -- What failed and has not worked since, each with its own next try.
        CREATE TABLE IF NOT EXISTS secretary_jobs (
            item TEXT PRIMARY KEY NOT NULL,
            failures INTEGER NOT NULL,
            last_try_ms INTEGER NOT NULL,
            next_try_ms INTEGER NOT NULL,
            last_error TEXT NOT NULL
        );",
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
        Err(_) => no_longer_covered(tx, &row, &task)?,
        Ok(grant) => {
            row.kind == "developer"
                && limit_of(&grant.spec).and_then(|limit| PermissionMode::parse(limit).ok()).is_some_and(|limit| {
                    PermissionMode::parse(&mode).is_ok_and(|mode| permission_rank(mode) > permission_rank(limit))
                })
        }
    };
    if stop {
        tx.execute("INSERT OR IGNORE INTO secretary_stop (run_id) VALUES (?1)", [run])?;
        let client = client_of(tx, &row.grant_id)?;
        record(tx, &client, Some(&row.grant_id), "stop", "own_turn_above_grant", Some(&row.target), Some(&task))?;
    }
    Ok(())
}

fn client_of(tx: &Transaction<'_>, grant: &str) -> rusqlite::Result<String> {
    tx.query_row("SELECT client FROM secretary_grants WHERE grant_id = ?1", [grant], |r| r.get(0))
}

/// Whether `task`, under `row`, is work that is to be stopped. What a thread does after it has answered
/// a message is its own.
fn no_longer_covered(tx: &Transaction<'_>, row: &Row, task: &str) -> rusqlite::Result<bool> {
    if !matches!(scope_of_row(tx, row, row.task_id == task)?, Scope::Refused(_)) {
        return Ok(false);
    }
    let answered: bool = row.kind == "message"
        && tx.query_row(
            "SELECT state IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED') FROM tasks WHERE task_id = ?1",
            [&row.task_id],
            |r| r.get(0),
        )?;
    Ok(!answered)
}

/// What the grant lets a thread's tools still do. It is asked wherever a tool key is taken, so that
/// what is left of a secretary's developer can do nothing once the grant covers its work no longer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Standing {
    /// Nothing of a grant's is in the way.
    Own,
    /// A developer held below full access: it starts no service.
    Lowered,
    /// A developer the grant no longer covers: its key is not taken.
    Gone,
}

/// A live turn speaks for the thread. With none, what is calling was left by an earlier one: by the
/// last, or by what the thread was made for, whatever a person has done on it since.
pub(crate) fn standing(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Standing> {
    if !super::kept_tables(tx)? {
        return Ok(Standing::Own);
    }
    let runs: Vec<(String, Option<String>)> = tx
        .prepare(
            "WITH live AS (SELECT id FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running'))
             SELECT r.id, t.agent_id FROM runs r JOIN threads t ON t.id = r.thread_id
              WHERE r.thread_id = ?1 AND (r.id IN (SELECT id FROM live)
                    OR (NOT EXISTS (SELECT 1 FROM live)
                        AND (r.rowid = (SELECT MIN(rowid) FROM runs WHERE thread_id = ?1)
                             OR r.rowid = (SELECT MAX(rowid) FROM runs WHERE thread_id = ?1))))",
        )?
        .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut standing = Standing::Own;
    for (run, agent) in runs {
        let Some(agent) = agent else { continue };
        let Some(task) = task_of_run(tx, &run, &agent)? else { continue };
        let Some(row) = over(tx, &task)? else { continue };
        if row.kind != "developer" {
            continue;
        }
        if covers(tx, &row)?.is_err() {
            return Ok(Standing::Gone);
        }
        if crate::a2a_serve::limit::of_task(tx, &task)?.is_some() {
            standing = Standing::Lowered;
        }
    }
    Ok(standing)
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
             SELECT t.task_id FROM tasks t JOIN down ON down.id = t.task_id WHERE t.{OPEN} ORDER BY t.depth DESC"
        )
    } else {
        format!("SELECT task_id FROM tasks WHERE task_id = ?1 AND {OPEN}")
    };
    tx.prepare(&sql)?.query_map([&row.task_id], |r| r.get(0))?.collect()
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
        if no_longer_covered(tx, &row, &task)? {
            stop.push(run);
        }
    }
    Ok(stop)
}

// ---- Jobs ---------------------------------------------------------------------------------

fn wait_after(failures: i64) -> i64 {
    (1_000_i64 << failures.clamp(0, 16)).min(LONGEST_WAIT_MS)
}

fn read<T>(state: &AppState, work: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>) -> Result<T, String> {
    state
        .runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((work(tx)?, Vec::new())))
        .map_err(|error| error.to_string())
}

/// Writes down that `item` failed, and when it is to be tried next. It is audited when it begins to
/// fail and when its reason changes, for the grant it belongs to or else for every client.
fn failed(state: &AppState, item: &str, grant: Option<&str>, error: &str) {
    eprintln!("Could not clean up after a secretary's grant: {item}: {error}");
    let error: String = error.chars().take(200).collect();
    let written = read(state, |tx| {
        let now = now_ms();
        let before: Option<(i64, String)> = tx
            .query_row("SELECT failures, last_error FROM secretary_jobs WHERE item = ?1", [item], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let failures = before.as_ref().map_or(0, |(failures, _)| *failures);
        tx.execute(
            "INSERT OR REPLACE INTO secretary_jobs (item, failures, last_try_ms, next_try_ms, last_error)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![item, failures + 1, now, now + wait_after(failures), error],
        )?;
        tx.execute(
            "UPDATE secretary_health SET failing_since_ms = COALESCE(failing_since_ms, ?1) WHERE id = 1",
            [now],
        )?;
        if before.is_none_or(|(_, last)| last != error) {
            let clients: Vec<String> = match grant {
                Some(grant) => vec![client_of(tx, grant)?],
                None => tx.prepare("SELECT DISTINCT client FROM secretary_grants")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?,
            };
            for client in clients {
                record(tx, &client, grant, "cleanup", "failed", Some(&format!("{item}: {error}")), None)?;
            }
        }
        Ok(())
    });
    if let Err(error) = written {
        eprintln!("Could not record the state of the secretary's cleanup: {error}");
    }
}

/// Does `work` if `item` is due, or at once where `force`. `false` where it failed.
fn attempt(
    state: &AppState, item: &str, grant: Option<&str>, force: bool, work: impl FnOnce() -> Result<(), String>,
) -> bool {
    let next: Option<i64> = read(state, |tx| {
        tx.query_row("SELECT next_try_ms FROM secretary_jobs WHERE item = ?1", [item], |r| r.get(0)).optional()
    })
    .unwrap_or(None);
    if !force && next.is_some_and(|next| next > now_ms()) {
        return true;
    }
    match work() {
        Ok(()) => {
            if next.is_some() {
                let _ = read(state, |tx| tx.execute("DELETE FROM secretary_jobs WHERE item = ?1", [item]));
            }
            true
        }
        Err(error) => {
            failed(state, item, grant, &error);
            false
        }
    }
}

/// Forgets what is no longer to be done: a run that ended, a task ended by other means.
fn forget_others(state: &AppState, prefix: &str, still: &[String]) {
    let _ = read(state, |tx| {
        let kept: Vec<String> = tx
            .prepare("SELECT item FROM secretary_jobs WHERE substr(item, 1, length(?1)) = ?1")?
            .query_map([prefix], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for item in kept.iter().filter(|item| !still.iter().any(|id| item[prefix.len()..] == *id)) {
            tx.execute("DELETE FROM secretary_jobs WHERE item = ?1", [item])?;
        }
        Ok(())
    });
}

/// Finds the things of one kind to do and tries each by itself.
fn each<T>(
    state: &AppState, kind: &str, force: bool, find: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<Vec<T>>,
    id: impl Fn(&T) -> (String, Option<String>), work: impl Fn(&T) -> Result<(), String>,
) -> bool {
    let finding = format!("find:{kind}");
    let mut found = Vec::new();
    let mut ok = attempt(state, &finding, None, force, || {
        found = read(state, find)?;
        Ok(())
    });
    let prefix = format!("{kind}:");
    if !found.is_empty() {
        forget_others(state, &prefix, &found.iter().map(|each| id(each).0).collect::<Vec<_>>());
    }
    for item in &found {
        let (name, grant) = id(item);
        ok &= attempt(state, &format!("{prefix}{name}"), grant.as_deref(), force, || work(item));
    }
    // Nothing found, and found without fail: nothing of the kind is left.
    if found.is_empty() && ok {
        let _ = read(state, |tx| {
            let waiting: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM secretary_jobs WHERE item = ?1)", [&finding], |r| r.get(0))?;
            if !waiting {
                tx.execute("DELETE FROM secretary_jobs WHERE substr(item, 1, length(?1)) = ?1", [&prefix])?;
            }
            Ok(())
        });
    }
    ok
}

/// Stops the runs, without waiting for their tasks to be ended.
fn stop_runs(state: &AppState, force: bool) -> bool {
    each(state, "stop", force, runs_to_stop, |run| (run.clone(), None), |run| {
        // One that ended meanwhile is no failure.
        match provider_http::stop_run(state, run) {
            Err(crate::workflow::Error::Database) => Err("database".to_owned()),
            _ => Ok(()),
        }
    })
}

/// Cancels the tasks, a developer's tree from its leaves, each in a transaction of its own.
fn cancel_tasks(state: &AppState, force: bool) -> bool {
    each(
        state,
        "cancel",
        force,
        |tx| {
            let mut found = Vec::new();
            for (row, why) in uncovered(tx)? {
                for task in ended_by(tx, &row)? {
                    found.push((task, row.grant_id.clone(), row.target.clone(), why));
                }
            }
            Ok(found)
        },
        |(task, grant, _, _)| (task.clone(), Some(grant.clone())),
        |(task, grant, target, why)| {
            state
                .runs
                .with_transaction(|tx| {
                    let mut ctx = Ctx::new(now_ms(), &crate::a2a::decider::PolicyDecider);
                    match manager::cancel_task(tx, &mut ctx, task, "human") {
                        Ok(_) => record(tx, &client_of(tx, grant)?, Some(grant), "stop", why, Some(target), Some(task))?,
                        Err(A2aError::NotCancelable) => {}
                        Err(error) => return Err(error),
                    }
                    Ok::<_, A2aError>(((), ctx.feed))
                })
                .map_err(|error| format!("{error:?}"))
        },
    )
}

/// Puts the kept notices into the inbox. One that is refused does not hold back those after it.
fn send_notices(state: &AppState, force: bool) -> bool {
    each(
        state,
        "notice",
        force,
        |tx| {
            tx.prepare("SELECT notice_id, title, body, detail FROM secretary_notices ORDER BY rowid")?
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?
                .collect()
        },
        |(id, ..)| (id.clone(), None),
        |(id, title, body, detail)| {
            if register(state, id, title, body, detail)? {
                read(state, |tx| tx.execute("DELETE FROM secretary_notices WHERE notice_id = ?1", [id]))?;
            }
            Ok(())
        },
    )
}

/// `false` where there is no inbox: the notice stays kept, and the audit has it.
fn register(state: &AppState, id: &str, title: &str, body: &str, detail: &str) -> Result<bool, String> {
    let thread = format!("{NOTICE_THREAD}{id}");
    let core = state.runs.core_id().map_err(|error| error.to_string())?;
    let key = format!("grimoire:secretary:{core}:{id}");
    let mut request = json!({
        "source": { "system": "grimoire", "key": key, "displayName": "Grimoire secretary", "ref": {} },
        "deliverTo": { "mode": "none", "idempotencyGuarantee": "guaranteed" },
        "dangerLevel": "normal",
        "type": "task",
        "title": title,
        "question": body,
    });
    if !detail.is_empty() {
        request["detail"] = json!(detail);
    }
    match inbox_tools::register_notice(state, &thread, None, id, &key, &request).map_err(|error| error.to_string())? {
        inbox_tools::Noticed::Kept => Ok(true),
        inbox_tools::Noticed::NoInbox => Ok(false),
        inbox_tools::Noticed::Refused(_) => Err("the inbox refused the notice".to_owned()),
    }
}

/// Ends a streak of failures when nothing waits any more, and tells the person of one that goes on.
fn settle(state: &AppState, force: bool) {
    let settled = read(state, |tx| {
        let now = now_ms();
        // Telling of a failure is not one once nothing else fails.
        tx.execute(
            "DELETE FROM secretary_jobs WHERE item = 'tell' AND NOT EXISTS (SELECT 1 FROM secretary_jobs WHERE item != 'tell')",
            [],
        )?;
        let (since, last_success): (Option<i64>, Option<i64>) = tx.query_row(
            "SELECT failing_since_ms, last_success_ms FROM secretary_health WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let waiting: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM secretary_jobs)", [], |r| r.get(0))?;
        if waiting {
            return Ok(());
        }
        if since.is_some() {
            let clients: Vec<String> = tx
                .prepare("SELECT DISTINCT client FROM secretary_audit WHERE action = 'cleanup' AND outcome = 'failed' AND at_ms >= ?1")?
                .query_map([since], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            for client in clients {
                record(tx, &client, None, "cleanup", "recovered", None, None)?;
            }
        }
        if since.is_some() || last_success.is_none_or(|at| now - at >= SUCCESS_EVERY_MS) {
            tx.execute(
                "UPDATE secretary_health SET last_success_ms = ?1, failing_since_ms = NULL, told = 0 WHERE id = 1",
                [now],
            )?;
        }
        Ok(())
    });
    if let Err(error) = settled {
        eprintln!("Could not record the state of the secretary's cleanup: {error}");
    }
    attempt(state, "tell", None, force, || tell(state));
}

/// Puts a notice of a failing streak into the inbox, once. It does not go through the kept notices,
/// which may be what is failing.
fn tell(state: &AppState) -> Result<(), String> {
    let failing: Option<(i64, String)> = read(state, |tx| {
        tx.query_row(
            "SELECT h.failing_since_ms, j.item || ': ' || j.last_error FROM secretary_health h, secretary_jobs j
              WHERE h.id = 1 AND h.told = 0 AND h.failing_since_ms IS NOT NULL AND j.item != 'tell'
              ORDER BY j.last_try_ms DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })?;
    let Some((since, error)) = failing else { return Ok(()) };
    let question = format!(
        "Since {} Core has not been able to finish cleaning up after a secretary's grant. New requests and starts \
         that a grant does not cover are still refused, and Core keeps trying. First reason seen: {error}. Check \
         with secretary-grant.cjs list.",
        rfc3339(since)
    );
    if register(state, &format!("cleanup-{since}"), "Secretary cleanup is failing", &question, "")? {
        read(state, |tx| tx.execute("UPDATE secretary_health SET told = 1 WHERE id = 1", []))?;
    }
    Ok(())
}

/// One pass over everything there is to do. `false` where something failed.
fn pass(state: &AppState, force: bool) -> bool {
    let mut ok = cancel_tasks(state, force);
    ok &= stop_runs(state, force);
    ok &= attempt(state, "warn", None, force, || super::warn(state).map_err(|error| error.to_string()));
    ok &= send_notices(state, force);
    settle(state, force);
    ok
}

/// Right after a grant is changed or removed. `false` where something is left for the sweep.
pub(crate) fn now(state: &AppState) -> bool {
    pass(state, true)
}

/// On every pass of the scheduler. It never fails the caller.
pub(crate) fn sweep(state: &AppState) {
    pass(state, false);
}

/// What the person is shown of the cleanup. The numbers sum up what waits; none of them delays anything.
pub(crate) fn status(tx: &Transaction<'_>) -> rusqlite::Result<Value> {
    let last_success: Option<i64> =
        tx.query_row("SELECT last_success_ms FROM secretary_health WHERE id = 1", [], |r| r.get(0))?;
    let jobs: Vec<(String, i64, i64, i64, String)> = tx
        .prepare("SELECT item, failures, last_try_ms, next_try_ms, last_error FROM secretary_jobs ORDER BY last_try_ms DESC LIMIT 100")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut left: std::collections::BTreeMap<(String, &'static str), i64> = Default::default();
    for (row, why) in uncovered(tx)? {
        *left.entry((client_of(tx, &row.grant_id)?, why)).or_default() += ended_by(tx, &row)?.len() as i64;
    }
    Ok(json!({
        "lastSuccessAt": last_success.map(rfc3339),
        "consecutiveFailures": jobs.iter().map(|job| job.1).max().unwrap_or(0),
        "lastFailureAt": jobs.iter().map(|job| job.2).max().map(rfc3339),
        "lastError": jobs.first().map(|job| &job.4),
        "nextTryAt": jobs.iter().map(|job| job.3).min().map(rfc3339),
        "failing": jobs.iter().map(|(item, failures, last, next, error)| json!({
            "item": item, "failures": failures, "lastTryAt": rfc3339(*last), "nextTryAt": rfc3339(*next), "error": error,
        })).collect::<Vec<_>>(),
        "unprocessed": left.into_iter()
            .map(|((name, reason), tasks)| json!({ "name": name, "reason": reason, "openTasks": tasks }))
            .collect::<Vec<_>>(),
        "runsToStop": runs_to_stop(tx)?.len(),
    }))
}
