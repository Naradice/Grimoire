//! The permission limit of a publication that names a thread: how much a turn Core starts for a client's
//! words may have. It is one of the modes a publication of Core's own agents may have, it is set by the
//! person, and without one nothing is taken.
//!
//! It only lowers: a thread runs with the lesser of its own mode and the limit. It holds for the task
//! sent, for what is delegated under it or from a turn held to it, for the turns about either and for
//! every turn Core starts on a thread while a client's task for it is open. It is kept only where Core
//! can hold a run to it, as the permission ceiling is.
//!
//! A run is created in two places, and both ask here: `admit_run`, for every run someone asks Core for,
//! and `inherit`, for a turn a provider process begins by itself.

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
            task_id TEXT NOT NULL,
            publication TEXT NOT NULL,
            max_mode TEXT NOT NULL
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

/// A run held to a limit: the task it is about, and the limit.
pub(crate) struct Held {
    task: String,
    publication: String,
    mode: PermissionMode,
}

pub(crate) fn note_turn(tx: &Transaction<'_>, run: &str, held: &Held) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO served_turns (run_id, task_id, publication, max_mode) VALUES (?1, ?2, ?3, ?4)",
        params![run, held.task, held.publication, held.mode.as_str()],
    )
    .map(drop)
}

/// A task made while a held turn runs on `thread` is held to the same limit, wherever it stands in the
/// tree; one made to take another's place keeps that one's.
pub(crate) fn hold_new_task(
    tx: &Transaction<'_>, thread: Option<&str>, replaces: Option<&str>, task: &str,
) -> rusqlite::Result<()> {
    let kept: bool = tx.query_row(
        "SELECT COUNT(*) = 3 FROM sqlite_master WHERE type = 'table' AND name IN ('runs', 'served_turns', 'served_limits')",
        [],
        |r| r.get(0),
    )?;
    if !kept {
        return Ok(());
    }
    if let Some(thread) = thread {
        tx.execute(
            "INSERT OR IGNORE INTO served_limits (task_id, publication, max_mode)
             SELECT ?2, s.publication, s.max_mode FROM served_turns s JOIN runs r ON r.id = s.run_id
              WHERE r.thread_id = ?1 AND r.status IN ('queued', 'running') ORDER BY r.rowid DESC LIMIT 1",
            [thread, task],
        )?;
    }
    if let Some(replaced) = replaces {
        tx.execute(
            "INSERT OR IGNORE INTO served_limits (task_id, publication, max_mode)
             SELECT ?2, publication, max_mode FROM served_limits WHERE task_id = ?1",
            [replaced, task],
        )?;
    }
    Ok(())
}

/// Whether `task` is one a client sent to a thread and it has not ended.
pub(crate) fn sent_and_open(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<bool> {
    let open: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE task_id = ?1 AND state NOT IN
           ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED'))",
        [task],
        |r| r.get(0),
    )?;
    Ok(open && super::sent_to_thread(tx, task)?.is_some())
}

/// The open tasks clients sent to `thread`, the oldest first.
pub(crate) fn open_sent(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Vec<String>> {
    let open: Vec<String> = tx
        .prepare(
            "SELECT task_id FROM tasks WHERE serving_thread = ?1 AND state NOT IN
               ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
             ORDER BY created_ms, rowid",
        )?
        .query_map([thread], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut sent = Vec::new();
    for task in open {
        if super::sent_to_thread(tx, &task)?.is_some() {
            sent.push(task);
        }
    }
    Ok(sent)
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
        "INSERT OR IGNORE INTO served_turns (run_id, task_id, publication, max_mode)
         SELECT ?1, t.task_id, t.publication, t.max_mode FROM served_turns t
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
fn of_task(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Option<(PermissionMode, String)>> {
    let kept: Vec<(String, Option<String>, String)> = tx
        .prepare(
            "WITH RECURSIVE up(id) AS (
                SELECT ?1
                UNION SELECT t.parent_task_id FROM tasks t JOIN up ON t.task_id = up.id
                       WHERE t.parent_task_id IS NOT NULL)
             SELECT l.max_mode, p.permission_limit, l.publication FROM served_limits l JOIN up ON up.id = l.task_id
               LEFT JOIN served_publications p ON p.name = l.publication AND p.status = 'active'",
        )?
        .query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut limit: Option<(PermissionMode, String)> = None;
    for (then, now, publication) in kept {
        // A word that cannot be read allows the least there is.
        let mut mode = parse(&then).unwrap_or(PermissionMode::ReadOnly);
        if let Some(now) = now.as_deref().and_then(parse) {
            mode = lesser(mode, now);
        }
        if limit.as_ref().is_none_or(|(found, _)| permission_rank(mode) < permission_rank(*found)) {
            limit = Some((mode, publication));
        }
    }
    Ok(limit)
}

/// The tasks the wake `operation` starts is about, the first being the one it is a turn of, and the
/// agent it is for.
fn woken(tx: &Transaction<'_>, thread: &str, operation: &str) -> rusqlite::Result<(Vec<String>, Option<String>)> {
    let dispatched: Option<(String, String)> = tx
        .query_row("SELECT task_id, agent_id FROM wake_dispatches WHERE dispatch_id = ?1", [operation], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    if let Some((task, agent)) = dispatched {
        return Ok((vec![task], Some(agent)));
    }
    let agent: Option<String> = tx
        .query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |r| r.get(0))
        .optional()?
        .flatten();
    // A wake of a thread: after a hold is released, or a notice.
    let wake: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT resumes_task, limited_by FROM thread_wakes WHERE operation_id = ?1",
            [operation],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((resumes, limited_by)) = wake else { return Ok((Vec::new(), agent)) };
    let mut tasks: Vec<String> = resumes.clone().into_iter().chain(limited_by).collect();
    // It may be about any task the thread is doing.
    if resumes.is_none()
        && let Some(agent) = &agent
    {
        tasks.extend(lineage::open_tasks(tx, Some(thread), agent).map_err(|_| rusqlite::Error::InvalidQuery)?);
    }
    Ok((tasks, agent))
}

/// Who asked for a run.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    /// The person's own turn, asked through Core's own interface for runs. No limit applies to it.
    Person,
    /// Anything Core starts itself. A new way of starting one is this, and so held.
    Core,
}

/// Asked in the transaction that creates a run. Lowers the mode of one Core starts on a thread a
/// client's task is open on, or about work a client began, and says what is to be noted with the run.
/// `Err` is why there is no run.
pub(crate) fn admit_run(
    tx: &Transaction<'_>, thread: &str, operation: &str, origin: Origin, resolved: &mut ResolvedExecution,
) -> rusqlite::Result<Result<Option<Held>, &'static str>> {
    if origin == Origin::Person {
        return Ok(Ok(None));
    }
    let (about, agent) = woken(tx, thread, operation)?;
    // The secretary's work runs only while its grant covers it, and a developer's tree no higher than it says.
    let cap = match super::secretary::admit(tx, thread, &about)? {
        Ok(cap) => cap,
        Err(why) => return Ok(Err(why)),
    };
    let mut held: Option<Held> = None;
    for task in about.iter().chain(&open_sent(tx, thread)?) {
        let Some((mode, publication)) = of_task(tx, task)? else { continue };
        match &mut held {
            // It stays a turn of the first; the least of the limits holds.
            Some(held) => {
                if permission_rank(mode) < permission_rank(held.mode) {
                    (held.mode, held.publication) = (mode, publication);
                }
            }
            None => held = Some(Held { task: task.clone(), publication, mode }),
        }
    }
    let Some(held) = held else {
        for task in &about {
            // The secretary's has no limit: its grant, asked above, is what let it in.
            if super::secretary::made(tx, task)?.is_none()
                && super::sent_to_thread(tx, task)?.is_some_and(|sent| agent.as_deref() == Some(sent.as_str()))
            {
                return Ok(Err(UNSET));
            }
        }
        if cap.is_some_and(|cap| !super::secretary::lower(cap, resolved)) {
            return Ok(Err(NOT_ENFORCED));
        }
        return Ok(Ok(None));
    };
    let capabilities = resolved.adapter.capabilities();
    let mode = lesser(resolved.permission_mode, held.mode);
    if !ceiling::holds(&resolved.provider_id, capabilities.protocol) || !capabilities.allowed_permission_modes.contains(&mode)
    {
        return Ok(Err(NOT_ENFORCED));
    }
    resolved.permission_mode = mode;
    if cap.is_some_and(|cap| !super::secretary::lower(cap, resolved)) {
        return Ok(Err(NOT_ENFORCED));
    }
    Ok(Ok(Some(held)))
}

/// Whether the wake `key` of `thread` is about a client's task or work under one: the task it resumes,
/// the task of the hold it was released from, or else the one the thread is doing. That a client's task
/// was merely open when it was registered, which is enough to hold its turn to the limit, is not this:
/// such a wake may be anyone's.
pub(crate) fn of_client_work(tx: &Transaction<'_>, thread: &str, key: &str) -> rusqlite::Result<bool> {
    let about: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT resumes_task, held_task FROM thread_wakes WHERE thread_id = ?1 AND key = ?2",
            [thread, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let mut tasks: Vec<String> = about.into_iter().flat_map(|(resumes, held)| [resumes, held]).flatten().collect();
    if tasks.is_empty() {
        let agent: Option<String> =
            tx.query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |r| r.get(0)).optional()?.flatten();
        if let Some(agent) = agent {
            let open = lineage::open_tasks(tx, Some(thread), &agent).map_err(|_| rusqlite::Error::InvalidQuery)?;
            // The one it will be joined to; with more than one it is joined to none.
            if let [task] = open.as_slice() {
                tasks.push(task.clone());
            }
        }
    }
    for task in tasks {
        if of_task(tx, &task)?.is_some() || super::secretary::in_tree(tx, &task)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Why the task is not going on, where background work is what keeps it back.
pub(crate) fn waiting_reason(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Option<&'static str>> {
    let kept: bool = tx.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master WHERE type = 'table' AND name IN ('thread_wakes', 'wake_dispatches')",
        [],
        |r| r.get(0),
    )?;
    if !kept {
        return Ok(None);
    }
    // A task's dispatch is kept back so whatever the task is; it is said only of a client's work.
    let shown = of_task(tx, task)?.is_some() || super::secretary::in_tree(tx, task)?;
    let waits: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM thread_wakes WHERE state = 'registered' AND reason = ?2
                          AND (resumes_task = ?1 OR limited_by = ?1))
             OR (?3 AND EXISTS (SELECT 1 FROM wake_dispatches WHERE task_id = ?1 AND status = 'created'
                          AND last_error LIKE 'session_settings_changed%'))",
        params![task, crate::task_waits::WAITING_FOR_BACKGROUND, shown],
        |r| r.get(0),
    )?;
    Ok(waits.then_some(crate::task_waits::WAITING_FOR_BACKGROUND))
}

/// Whether a task a client sent to `thread` and has open holds the thread's turns to a limit.
pub(crate) fn holds_any(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    for task in open_sent(tx, thread)? {
        if of_task(tx, &task)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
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
        if task_of_turn(tx, &run)?.is_some() {
            return Ok(true);
        }
        let task = lineage::task_named_by_run(tx, &run, &agent).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if let Some(task) = task
            && of_task(tx, &task.task_id)?.is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}
