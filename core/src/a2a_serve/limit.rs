//! The permission limit of a publication that names a thread: how much a turn Core starts for a client's
//! words may have. It is one of the modes a publication of Core's own agents may have, it is set by the
//! person, and without one nothing is taken.
//!
//! It only lowers: a thread runs with the lesser of its own mode and the limit. It holds for the task
//! sent, for what is delegated under it and for the turns about either, also after the client or the
//! publication is removed. It is kept only where Core can hold a run to it, as the permission ceiling is.

use crate::a2a::lineage;
use crate::ceiling;
use crate::profiles::{ResolvedExecution, permission_rank};
use crate::provider::PermissionMode;
use rusqlite::{OptionalExtension, Transaction, params};

/// No limit was set for the publication.
pub(crate) const UNSET: &str = "permission_limit_unset";
/// The provider the run would use cannot be held to a limit.
pub(crate) const NOT_ENFORCED: &str = "permission_limit_not_enforced";

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let limited: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('served_publications') WHERE name = 'permission_limit')",
        [],
        |r| r.get(0),
    )?;
    if !limited {
        tx.execute("ALTER TABLE served_publications ADD COLUMN permission_limit TEXT", [])?;
    }
    // What each task sent to a thread was taken under, so that removing the publication leaves it.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS served_limits (
            task_id TEXT PRIMARY KEY NOT NULL,
            publication TEXT NOT NULL,
            max_mode TEXT NOT NULL
        );
        -- The runs held to a limit, and the task whose limit it was: what a run is about is read from
        -- here also when the task has ended, and by the turns its process begins by itself.
        CREATE TABLE IF NOT EXISTS served_turns (
            run_id TEXT PRIMARY KEY NOT NULL,
            task_id TEXT NOT NULL
        );",
    )
}

/// A limit the person lowered stays lowered, also when the publication is removed afterwards.
pub(crate) fn lower(tx: &Transaction<'_>, publication: &str, limit: &str) -> rusqlite::Result<()> {
    let Some(limit_mode) = parse(limit) else { return Ok(()) };
    let kept: Vec<(String, String)> = tx
        .prepare("SELECT task_id, max_mode FROM served_limits WHERE publication = ?1")?
        .query_map([publication], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (task, then) in kept {
        if parse(&then).is_some_and(|then| permission_rank(limit_mode) < permission_rank(then)) {
            tx.execute("UPDATE served_limits SET max_mode = ?2 WHERE task_id = ?1", params![task, limit])?;
        }
    }
    Ok(())
}

pub(crate) fn note_turn(tx: &Transaction<'_>, run: &str, task: &str) -> rusqlite::Result<()> {
    tx.execute("INSERT OR IGNORE INTO served_turns (run_id, task_id) VALUES (?1, ?2)", [run, task]).map(drop)
}

/// The task whose limit held `run`.
pub(crate) fn task_of_turn(tx: &Transaction<'_>, run: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row("SELECT task_id FROM served_turns WHERE run_id = ?1", [run], |r| r.get(0)).optional()
}

/// A turn the session's process begins by itself is held as the turn before it was, or as the turn
/// that started work of the session which is still running or has ended since, whatever has become
/// of the task.
pub(crate) fn inherit(tx: &Transaction<'_>, session: &str, last_run: &str, run: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO served_turns (run_id, task_id)
         SELECT ?1, t.task_id FROM served_turns t
          WHERE t.run_id = ?2 OR t.run_id IN (
                SELECT b.run_id FROM background_tasks b
                 WHERE b.session_id = ?3 AND (b.status = 'running' OR b.ended_at_ms >=
                       (SELECT created_at_ms FROM run_snapshots WHERE run_id = ?2)))
          ORDER BY t.run_id = ?2 DESC, t.rowid DESC LIMIT 1",
        [run, last_run, session],
    )
    .map(drop)
}

pub(crate) fn keep(tx: &Transaction<'_>, task: &str, publication: &str, limit: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO served_limits (task_id, publication, max_mode) VALUES (?1, ?2, ?3)",
        params![task, publication, limit],
    )
    .map(drop)
}

/// The modes that may be a limit. `full_access` is not one.
pub(crate) fn parse(text: &str) -> Option<PermissionMode> {
    match text {
        "read_only" => Some(PermissionMode::ReadOnly),
        "approval_required" => Some(PermissionMode::ApprovalRequired),
        "workspace_write" => Some(PermissionMode::WorkspaceWrite),
        _ => None,
    }
}

fn lesser(a: PermissionMode, b: PermissionMode) -> PermissionMode {
    if permission_rank(b) < permission_rank(a) { b } else { a }
}

/// The limit over a task: the least of those kept for it and for the tasks above it, and of what their
/// publications say now, where that is less.
fn of_task(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Option<PermissionMode>> {
    let kept: Vec<(String, Option<String>)> = tx
        .prepare(
            "WITH RECURSIVE up(id) AS (
                SELECT ?1
                UNION SELECT t.parent_task_id FROM tasks t JOIN up ON t.task_id = up.id
                       WHERE t.parent_task_id IS NOT NULL)
             SELECT l.max_mode, p.permission_limit FROM served_limits l JOIN up ON up.id = l.task_id
               LEFT JOIN served_publications p ON p.name = l.publication AND p.status = 'active'",
        )?
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut limit = None;
    for (then, now) in kept {
        // A word that cannot be read allows the least there is.
        let mut mode = parse(&then).unwrap_or(PermissionMode::ReadOnly);
        if let Some(now) = now.as_deref().and_then(parse) {
            mode = lesser(mode, now);
        }
        limit = Some(limit.map_or(mode, |found| lesser(found, mode)));
    }
    Ok(limit)
}

/// The tasks the run `operation` is creating is about, the first being the one it is a turn of, and
/// the agent it is for. A run the person starts is not a wake and has none.
fn woken(tx: &Transaction<'_>, operation: &str) -> rusqlite::Result<(Vec<String>, Option<String>)> {
    let dispatched: Option<(String, String)> = tx
        .query_row("SELECT task_id, agent_id FROM wake_dispatches WHERE dispatch_id = ?1", [operation], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((task, agent)) = dispatched {
        return Ok((vec![task], Some(agent)));
    }
    // A wake of a thread: after a hold is released, or a notice.
    let wake: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT thread_id, resumes_task, limited_by FROM thread_wakes WHERE operation_id = ?1",
            [operation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((thread, resumes, limited_by)) = wake else { return Ok((Vec::new(), None)) };
    let agent: Option<String> = tx
        .query_row("SELECT agent_id FROM threads WHERE id = ?1", [&thread], |r| r.get(0))
        .optional()?
        .flatten();
    let mut tasks: Vec<String> = resumes.clone().into_iter().chain(limited_by).collect();
    // As it will be joined to the one task the thread is doing.
    if resumes.is_none()
        && let Some(agent) = &agent
        && let [task] = lineage::open_tasks(tx, Some(&thread), agent)
            .map_err(|_| rusqlite::Error::InvalidQuery)?
            .as_slice()
    {
        tasks.push(task.clone());
    }
    Ok((tasks, agent))
}

/// Asked in the transaction that creates a run. Lowers the mode of one Core starts for work a client
/// began, and says which task's limit it is, to be noted with the run. `Err` is why there is no run.
/// A run the person starts is left as it is.
pub(crate) fn admit_run(
    tx: &Transaction<'_>, operation: &str, resolved: &mut ResolvedExecution,
) -> rusqlite::Result<Result<Option<String>, &'static str>> {
    let (tasks, agent) = woken(tx, operation)?;
    let mut held: Option<(String, PermissionMode)> = None;
    for task in &tasks {
        let Some(limit) = of_task(tx, task)? else { continue };
        held = Some(match held {
            Some((first, least)) => (first, lesser(least, limit)),
            None => (task.clone(), limit),
        });
    }
    let Some((task, limit)) = held else {
        for task in &tasks {
            if super::sent_to_thread(tx, task)?.is_some_and(|sent| agent.as_deref() == Some(sent.as_str())) {
                return Ok(Err(UNSET));
            }
        }
        return Ok(Ok(None));
    };
    let capabilities = resolved.adapter.capabilities();
    let mode = lesser(resolved.permission_mode, limit);
    if !ceiling::holds(&resolved.provider_id, capabilities.protocol) || !capabilities.allowed_permission_modes.contains(&mode)
    {
        return Ok(Err(NOT_ENFORCED));
    }
    resolved.permission_mode = mode;
    Ok(Ok(Some(task)))
}

/// Whether a turn running on the thread is under a limit. Such a turn starts no service: one is any
/// command, run with nobody asked.
pub(crate) fn holds_thread(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    let running: Vec<(String, String)> = tx
        .prepare(
            "SELECT r.id, t.agent_id FROM runs r JOIN threads t ON t.id = r.thread_id
              WHERE r.thread_id = ?1 AND r.status IN ('queued', 'running') AND t.agent_id IS NOT NULL",
        )?
        .query_map([thread], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (run, agent) in running {
        let task = lineage::task_named_by_run(tx, &run, &agent).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if let Some(task) = task
            && of_task(tx, &task.task_id)?.is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}
