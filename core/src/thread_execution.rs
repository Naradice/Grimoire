//! How a thread's turns are run, remembered so that a turn Core starts itself (an A2A wake) is run
//! the way the thread's own last turn was: the same provider, model, permission mode, folders and MCP
//! servers, in the same provider session.
//!
//! This is not a second configuration system. It is a copy of the launch settings of the last turn
//! somebody started on the thread, written by `POST /threads/{id}/runs` and read by wakes.
//!
//! Secrets are not written down: an MCP server's environment, headers and URL are kept in memory
//! only. After a restart a thread whose servers need them cannot be woken until it has had a turn
//! again; the wake says so rather than running without its tools.

use crate::project_launch::ProjectInput;
use crate::provider::McpServer;
use crate::runs::Runs;
use crate::events::DurableEvent;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

/// Full MCP server settings of the threads that have had a turn since Core started.
#[derive(Default)]
pub(crate) struct LaunchSecrets(Mutex<HashMap<String, Vec<McpServer>>>);

#[derive(Clone, Serialize, Deserialize)]
struct Stored {
    name: String,
    command: String,
    args: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Execution {
    pub(crate) provider_id: String,
    pub(crate) permission_mode: String,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) auto_compact_tokens: Option<u64>,
    pub(crate) profile_id: Option<String>,
    pub(crate) memory_refs: Vec<String>,
    pub(crate) project: Option<ProjectInput>,
    pub(crate) mcp_servers: Vec<McpServer>,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_execution (
            thread_id TEXT PRIMARY KEY NOT NULL,
            provider_id TEXT NOT NULL,
            permission_mode TEXT NOT NULL,
            model TEXT,
            reasoning TEXT,
            auto_compact_tokens INTEGER,
            profile_id TEXT,
            memory_refs_json TEXT NOT NULL,
            project_json TEXT,
            servers_json TEXT NOT NULL,
            needs_secrets INTEGER NOT NULL
        );",
    )
}

fn secret_free(server: &McpServer) -> bool {
    server.env.is_empty() && server.headers.is_empty() && server.url.is_none()
}

impl LaunchSecrets {
    pub(crate) fn remember(&self, runs: &Runs, thread: &str, execution: &Execution) -> rusqlite::Result<()> {
        let servers: Vec<Stored> = execution
            .mcp_servers
            .iter()
            .map(|s| Stored { name: s.name.clone(), command: s.command.clone(), args: s.args.clone() })
            .collect();
        let needs_secrets = !execution.mcp_servers.iter().all(secret_free);
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(thread.to_owned(), execution.mcp_servers.clone());
        let json = |value: serde_json::Result<String>| value.map_err(|_| rusqlite::Error::InvalidQuery);
        let project = match &execution.project {
            Some(project) => Some(json(serde_json::to_string(project))?),
            None => None,
        };
        let servers = json(serde_json::to_string(&servers))?;
        let memory = json(serde_json::to_string(&execution.memory_refs))?;
        runs.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO thread_execution (thread_id, provider_id, permission_mode, model, reasoning,
                    auto_compact_tokens, profile_id, memory_refs_json, project_json, servers_json, needs_secrets)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (thread_id) DO UPDATE SET provider_id = ?2, permission_mode = ?3, model = ?4,
                    reasoning = ?5, auto_compact_tokens = ?6, profile_id = ?7, memory_refs_json = ?8,
                    project_json = ?9, servers_json = ?10, needs_secrets = ?11",
                params![
                    thread,
                    execution.provider_id,
                    execution.permission_mode,
                    execution.model,
                    execution.reasoning,
                    execution.auto_compact_tokens.map(|n| n as i64),
                    execution.profile_id,
                    memory,
                    project,
                    servers,
                    needs_secrets,
                ],
            )?;
            Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
        })
    }

    /// The thread's remembered settings; `Err` with a reason when they cannot be reproduced now.
    pub(crate) fn recall(&self, runs: &Runs, thread: &str) -> rusqlite::Result<Option<Result<Execution, &'static str>>> {
        type Row = (String, String, Option<String>, Option<String>, Option<i64>, Option<String>, String, Option<String>, String, bool);
        let row: Option<Row> = runs.with_transaction(|tx| {
            let row = tx
                .query_row(
                    "SELECT provider_id, permission_mode, model, reasoning, auto_compact_tokens, profile_id,
                            memory_refs_json, project_json, servers_json, needs_secrets
                       FROM thread_execution WHERE thread_id = ?1",
                    [thread],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>((row, Vec::<DurableEvent>::new()))
        })?;
        let Some((provider_id, permission_mode, model, reasoning, compact, profile_id, memory, project, servers, needs_secrets)) = row
        else {
            return Ok(None);
        };
        let kept = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(thread).cloned();
        let mcp_servers = match kept {
            Some(servers) => servers,
            None if needs_secrets => return Ok(Some(Err("the thread's MCP settings are not known since Core restarted; give it a turn"))),
            None => serde_json::from_str::<Vec<Stored>>(&servers)
                .map_err(|_| rusqlite::Error::InvalidQuery)?
                .into_iter()
                .map(|s| McpServer { name: s.name, command: s.command, args: s.args, env: Default::default(), transport: None, url: None, headers: Default::default() })
                .collect(),
        };
        Ok(Some(Ok(Execution {
            provider_id,
            permission_mode,
            model,
            reasoning,
            auto_compact_tokens: compact.and_then(|n| u64::try_from(n).ok()),
            profile_id,
            memory_refs: serde_json::from_str(&memory).unwrap_or_default(),
            project: project.and_then(|text| serde_json::from_str(&text).ok()),
            mcp_servers,
        })))
    }
}

/// The provider session the thread's conversation is in: the last one a run of this provider reported.
/// `None` when the latest turn was refused because that session is gone, so that the next one starts
/// afresh instead of failing the same way for ever.
pub(crate) fn last_session(tx: &Transaction<'_>, thread: &str, provider_id: &str) -> rusqlite::Result<Option<String>> {
    let latest_error: Option<Option<String>> = tx
        .query_row(
            "SELECT error_message FROM runs WHERE thread_id = ?1 AND provider_id = ?2 ORDER BY rowid DESC LIMIT 1",
            [thread, provider_id],
            |r| r.get(0),
        )
        .optional()?;
    if latest_error.flatten().is_some_and(|error| session_is_gone(&error)) {
        return Ok(None);
    }
    tx.query_row(
        "SELECT session_id FROM runs WHERE thread_id = ?1 AND provider_id = ?2 AND session_id IS NOT NULL
          ORDER BY rowid DESC LIMIT 1",
        [thread, provider_id],
        |r| r.get(0),
    )
    .optional()
}

/// The providers' words for it, as the plugin reads them too.
fn session_is_gone(error: &str) -> bool {
    let error = error.to_lowercase();
    error.contains("no conversation found")
        || error.contains("no rollout found")
        || (error.contains("session") && (error.contains("not found") || error.contains("does not exist")))
}

/// Whether the thread has had any provider session before, of any provider.
pub(crate) fn had_session(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM runs WHERE thread_id = ?1 AND session_id IS NOT NULL)", [thread], |r| r.get(0))
}

/// The session a surface's turn should continue. A surface remembers the session of the last turn it
/// ran itself; where a wake has since moved the conversation on to another, that one is meant.
pub(crate) fn continued_session(
    tx: &Transaction<'_>, thread: &str, provider_id: &str, given: &str,
) -> rusqlite::Result<String> {
    let moved: Option<String> = tx
        .query_row(
            "SELECT later.session_id FROM runs later JOIN run_snapshots s ON s.run_id = later.id
              WHERE later.thread_id = ?1 AND later.provider_id = ?2 AND s.spawn_source = 'a2a'
                AND later.session_id IS NOT NULL AND later.session_id != ?3
                AND later.rowid > (SELECT MAX(rowid) FROM runs WHERE thread_id = ?1 AND session_id = ?3)
              ORDER BY later.rowid DESC LIMIT 1",
            [thread, provider_id, given],
            |r| r.get(0),
        )
        .optional()?;
    Ok(moved.unwrap_or_else(|| given.to_owned()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_lost_session_is_told_apart_from_other_failures() {
        for lost in ["No conversation found with session ID x", "no rollout found", "Session abc was not found"] {
            assert!(super::session_is_gone(lost), "{lost}");
        }
        for other in ["rate limited", "model not found"] {
            assert!(!super::session_is_gone(other), "{other}");
        }
    }
}
