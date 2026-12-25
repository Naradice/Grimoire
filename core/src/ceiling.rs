//! The permission ceiling of an automatic start (`docs/task-platform/19-work-places-design.md` 19.12).
//! A run or Task that no person approved never has more than write in the folder with the commands its
//! request listed. Core keeps that with the thread, and every later run on it, or on a thread made
//! below it, is held to it. Nothing raises or removes it.

use crate::profiles::{self, ResolvedExecution};
use crate::provider::{PermissionMode, ProtocolFamily};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The only ceiling there is. Any other word is a request Core does not read.
#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) enum Ceiling {
    #[serde(rename = "workspace_write")]
    WorkspaceWrite,
}

pub(crate) const NOT_ENFORCED: &str = "ceiling_not_enforced";

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_ceilings (
            thread_id TEXT PRIMARY KEY NOT NULL,
            commands_json TEXT NOT NULL
        );",
    )
}

/// Claude is asked about every command beyond its own basic ones, and Core answers; the synthetic ACP
/// fixture refuses what Core refuses. The other CLIs run commands in their own sandbox without asking,
/// so a list of commands does not hold them.
pub(crate) fn holds(provider_id: &str, protocol: ProtocolFamily) -> bool {
    protocol == ProtocolFamily::SdkStream || provider_id == "acp-synthetic"
}

/// The mode under the ceiling.
pub(crate) fn lower(mode: PermissionMode) -> PermissionMode {
    if profiles::permission_rank(mode) > profiles::permission_rank(PermissionMode::WorkspaceWrite) {
        PermissionMode::WorkspaceWrite
    } else {
        mode
    }
}

/// What a thread held to a ceiling is told when it would start work elsewhere: what it started would
/// run with its own settings.
pub(crate) const NO_DELEGATION: &str = "This thread runs under a permission ceiling, so it starts no other thread or task.";

/// Holds the thread to the ceiling. The first commands kept stay: a later request cannot add to them.
pub(crate) fn bind(tx: &Transaction<'_>, thread: &str, commands: &[String]) -> rusqlite::Result<()> {
    let commands = serde_json::to_string(commands).map_err(|_| rusqlite::Error::InvalidQuery)?;
    tx.execute(
        "INSERT OR IGNORE INTO thread_ceilings (thread_id, commands_json) VALUES (?1, ?2)",
        params![thread, commands],
    )
    .map(drop)
}

/// The commands the thread's ceiling allows, or `None` for a thread without one. A thread below a
/// held one is held too.
pub(crate) fn of(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Option<Vec<String>>> {
    let kept: Vec<String> = tx
        .prepare(
            "WITH RECURSIVE up(id) AS (
                SELECT ?1
                UNION SELECT t.parent_thread_id FROM threads t JOIN up ON t.id = up.id
                       WHERE t.parent_thread_id IS NOT NULL)
             SELECT c.commands_json FROM thread_ceilings c JOIN up ON up.id = c.thread_id",
        )?
        .query_map([thread], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut allowed: Option<Vec<String>> = None;
    for text in kept {
        let commands: Vec<String> = serde_json::from_str(&text).map_err(|_| rusqlite::Error::InvalidQuery)?;
        allowed = Some(match allowed {
            Some(mut before) => {
                before.retain(|command| commands.contains(command));
                before
            }
            None => commands,
        });
    }
    Ok(allowed)
}

/// Whether nothing was ever run or started from the thread. Only such a thread is given a ceiling for
/// the first time: what an earlier turn left (background work, a child thread, a delegated task, a
/// service) may still be running with more, and Core cannot tell that it is not.
fn is_new(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)
            AND NOT EXISTS (SELECT 1 FROM runs WHERE thread_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM provider_sessions WHERE thread_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM threads WHERE parent_thread_id = ?1)
            AND NOT EXISTS (SELECT 1 FROM tasks WHERE requester_thread = ?1)
            AND NOT EXISTS (SELECT 1 FROM managed_services WHERE thread_id = ?1)",
        [thread],
        |r| r.get(0),
    )
}

/// The first run of an attempt that came with a ceiling gives it to the thread it runs on. `false`
/// where that thread has none yet and is not new.
fn bind_dispatch(tx: &Transaction<'_>, thread: &str, operation: &str) -> rusqlite::Result<bool> {
    let request: Option<Option<String>> = tx
        .query_row(
            "SELECT a.request_json FROM a2a_attempts a JOIN wake_dispatches d ON d.task_id = a.task_id
              WHERE d.dispatch_id = ?1",
            [operation],
            |r| r.get(0),
        )
        .optional()?;
    let Some(request) = request.flatten() else { return Ok(true) };
    let request: Value = serde_json::from_str(&request).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if request["permissionCeiling"].is_null() || of(tx, thread)?.is_some() {
        return Ok(true);
    }
    if !is_new(tx, thread)? {
        return Ok(false);
    }
    let commands: Vec<String> = match &request["execution"]["commands"] {
        Value::Null => Vec::new(),
        listed => serde_json::from_value(listed.clone()).map_err(|_| rusqlite::Error::InvalidQuery)?,
    };
    bind(tx, thread, &commands).map(|()| true)
}

/// Whether the thread is one an attempt works in and deny or ask rules apply to it: the role's now, or
/// the ones the attempt was made with.
fn attempt_with_rules(tx: &Transaction<'_>, thread: &str, operation: &str) -> rusqlite::Result<bool> {
    let projects: Vec<Option<String>> = tx
        .prepare(
            "SELECT a.project_json FROM a2a_attempts a WHERE a.task_id IN (
                SELECT task_id FROM tasks WHERE serving_thread = ?1
                UNION SELECT d.task_id FROM wake_dispatches d
                  JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                  JOIN runs r ON r.id = o.subject_id
                 WHERE r.thread_id = ?1
                UNION SELECT task_id FROM wake_dispatches WHERE dispatch_id = ?2)",
        )?
        .query_map([thread, operation], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if projects.is_empty() {
        return Ok(false);
    }
    let made_with_rules = projects.into_iter().flatten().any(|text| {
        serde_json::from_str::<Value>(&text).map_or(true, |project| {
            ["deny", "ask"].iter().any(|name| project[*name].as_array().is_some_and(|rules| !rules.is_empty()))
        })
    });
    let agent: Option<String> =
        tx.query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |r| r.get(0)).optional()?.flatten();
    Ok(made_with_rules || match agent {
        Some(agent) => crate::attempts::has_folder_rules(tx, &agent)?,
        None => false,
    })
}

/// Asked in the transaction that creates a run, whoever asks for it. Lowers the mode to the thread's
/// ceiling; `Some` is why there is no run.
pub(crate) fn admit_run(
    tx: &Transaction<'_>, thread: &str, operation: &str, resolved: &mut ResolvedExecution,
) -> rusqlite::Result<Option<&'static str>> {
    if !bind_dispatch(tx, thread, operation)? {
        return Ok(Some(NOT_ENFORCED));
    }
    if of(tx, thread)?.is_some() {
        let capabilities = resolved.adapter.capabilities();
        let mode = lower(resolved.permission_mode);
        if !holds(&resolved.provider_id, capabilities.protocol) || !capabilities.allowed_permission_modes.contains(&mode)
        {
            return Ok(Some(NOT_ENFORCED));
        }
        resolved.permission_mode = mode;
    }
    if resolved.permission_mode == PermissionMode::FullAccess && attempt_with_rules(tx, thread, operation)? {
        return Ok(Some(crate::work_places::HAS_RULES.code));
    }
    Ok(None)
}
