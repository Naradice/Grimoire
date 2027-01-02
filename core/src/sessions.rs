//! Provider sessions: the record of a provider process that may outlive its run,
//! and of the background tasks it holds. See `docs/background-work.md`.

use crate::profiles::ProfileError;
use crate::runs::Runs;
use crate::{delivery, events};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;
use std::time::{SystemTime, UNIX_EPOCH};

/// Sessions kept alive only for their tasks. One more is closed, and says so.
pub(crate) const MAX_WAITING_SESSIONS: i64 = 8;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionRecord {
    pub id: String,
    pub thread_id: String,
    pub provider_id: String,
    pub native_session_id: Option<String>,
    pub state: String,
    pub close_reason: Option<String>,
    pub tasks: Vec<TaskRecord>,
}

/// A run the session's process began by itself.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WokenRun {
    pub id: String,
    pub status: String,
    pub output: String,
    pub created_at_ms: i64,
    /// The provider session the turn was in, so the thread's next turn continues it.
    pub session_id: Option<String>,
    /// `background_task` (the provider's own) or `a2a` (Core's).
    pub source: String,
    /// For a run Core began: the words to show as what was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    /// For a run Core began: whether Core tells the requester when it ends, so a surface must not.
    pub owns_completion: bool,
    /// What external agents answered, where this run reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external: Option<serde_json::Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TaskRecord {
    pub task_id: String,
    pub status: String,
}

const OPEN_SESSIONS_OF: &str =
    "SELECT id FROM provider_sessions WHERE thread_id = ?1 AND state != 'closed' ORDER BY rowid";
const WOKEN_RUNS: &str =
    "SELECT runs.id, status, COALESCE(output_text, ''), created_at_ms, runs.session_id, spawn_source,
            a.display, COALESCE(a.owns_completion, 0), a.external_json
     FROM runs JOIN run_snapshots ON run_snapshots.run_id = runs.id
     LEFT JOIN a2a_runs a ON a.run_id = runs.id
     WHERE runs.thread_id = ?1 AND spawn_source IN ('background_task', 'a2a')
     ORDER BY runs.rowid";

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS provider_sessions (
            id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL REFERENCES threads(id),
            provider_id TEXT NOT NULL,
            native_session_id TEXT,
            settings TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN ('active', 'waiting', 'closed')),
            last_run_id TEXT NOT NULL,
            close_reason TEXT,
            opened_at_ms INTEGER NOT NULL,
            closed_at_ms INTEGER
        );
        CREATE UNIQUE INDEX IF NOT EXISTS one_live_session_per_thread
            ON provider_sessions (thread_id) WHERE state != 'closed';
        CREATE TABLE IF NOT EXISTS background_tasks (
            session_id TEXT NOT NULL REFERENCES provider_sessions(id),
            task_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            status TEXT NOT NULL
                CHECK (status IN ('running', 'completed', 'failed', 'stopped', 'lost')),
            started_at_ms INTEGER NOT NULL,
            ended_at_ms INTEGER,
            PRIMARY KEY (session_id, task_id)
        );
        CREATE INDEX IF NOT EXISTS background_tasks_by_run ON background_tasks (run_id);",
    )?;
    for (table, column) in [("runs", "provider_session"), ("session_leases", "session_ref")] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            [table, column],
            |row| row.get(0),
        )?;
        if !exists {
            tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"), [])?;
        }
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS runs_by_provider_session ON runs (provider_session);")?;
    Ok(())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// What a new run needs from a session: the live one of its thread, or a new one.
pub(crate) struct Attach<'a> {
    pub thread_id: &'a str,
    pub run_id: &'a str,
    pub provider_id: &'a str,
    /// Fingerprint of everything the process is started with.
    pub settings: &'a str,
    pub resume_session_id: Option<&'a str>,
    pub keeps_sessions: bool,
}

/// Gives the run its thread's live session, or opens one. Refuses a run that the
/// live process cannot serve: a second process must never resume its session.
pub(crate) fn attach_tx(tx: &Transaction<'_>, run: &Attach<'_>) -> Result<(), ProfileError> {
    let live: Option<(String, String, String, String, Option<String>)> = tx
        .query_row(
            "SELECT id, provider_id, settings, state, native_session_id FROM provider_sessions
             WHERE thread_id = ?1 AND state != 'closed'",
            [run.thread_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    let session = match live {
        Some((_, _, _, state, _)) if state == "active" => {
            return Err(ProfileError::Conflict(
                "session_busy",
                "The thread's provider session is running a turn.".to_owned(),
            ));
        }
        Some((id, provider, settings, _, native)) => {
            if provider != run.provider_id
                || settings != run.settings
                || native.as_deref() != run.resume_session_id
            {
                return Err(ProfileError::Conflict(
                    "session_settings_changed",
                    "Background tasks are running with other settings. Stop them first.".to_owned(),
                ));
            }
            tx.execute(
                "UPDATE provider_sessions SET state = 'active', last_run_id = ?1 WHERE id = ?2",
                params![run.run_id, id],
            )?;
            id
        }
        None if run.keeps_sessions => tx.query_row(
            "INSERT INTO provider_sessions
                 (id, thread_id, provider_id, native_session_id, settings, state, last_run_id, opened_at_ms)
             VALUES ('session-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, 'active', ?5, ?6)
             RETURNING id",
            params![run.thread_id, run.provider_id, run.resume_session_id, run.settings, run.run_id, now_ms()],
            |row| row.get(0),
        )?,
        None => return Ok(()),
    };
    tx.execute(
        "UPDATE runs SET provider_session = ?1 WHERE id = ?2",
        params![session, run.run_id],
    )?;
    Ok(())
}

pub(crate) fn of_run(db: &Connection, run_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(db
        .query_row("SELECT provider_session FROM runs WHERE id = ?1", [run_id], |row| row.get(0))
        .optional()?
        .flatten())
}

/// Whether the thread still has background work, so it is not finished yet.
pub(crate) fn has_running_tasks(db: &Connection, thread_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM background_tasks JOIN provider_sessions ON id = session_id
         WHERE thread_id = ?1 AND status = 'running')",
        [thread_id],
        |row| row.get(0),
    )
}

fn read(db: &Connection, id: &str) -> rusqlite::Result<SessionRecord> {
    let tasks = db
        .prepare("SELECT task_id, status FROM background_tasks WHERE session_id = ?1 ORDER BY rowid")?
        .query_map([id], |row| Ok(TaskRecord { task_id: row.get(0)?, status: row.get(1)? }))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    db.query_row(
        "SELECT id, thread_id, provider_id, native_session_id, state, close_reason
         FROM provider_sessions WHERE id = ?1",
        [id],
        |row| {
            Ok(SessionRecord {
                id: row.get(0)?,
                thread_id: row.get(1)?,
                provider_id: row.get(2)?,
                native_session_id: row.get(3)?,
                state: row.get(4)?,
                close_reason: row.get(5)?,
                tasks,
            })
        },
    )
}

impl Runs {
    pub(crate) fn provider_sessions(&self) -> rusqlite::Result<Vec<SessionRecord>> {
        let db = self.connection.lock().unwrap();
        let ids = db
            .prepare("SELECT id FROM provider_sessions ORDER BY rowid")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter().map(|id| read(&db, id)).collect()
    }

    /// The thread's sessions that are not closed. A chat asks for these every few seconds, so
    /// this reads only the thread's own, by `one_live_session_per_thread`: closed sessions are
    /// kept for good, and reading them all held the connection longer the more Core was used.
    pub(crate) fn open_sessions_of(&self, thread_id: &str) -> rusqlite::Result<Vec<SessionRecord>> {
        let db = self.connection.lock().unwrap();
        let ids = db
            .prepare(OPEN_SESSIONS_OF)?
            .query_map([thread_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ids.iter().map(|id| read(&db, id)).collect()
    }

    /// The person's answer the thread's task waits for. It only reads, so it takes no write lock.
    pub(crate) fn waiting_on(&self, thread_id: &str) -> rusqlite::Result<Option<serde_json::Value>> {
        crate::a2a::human::waiting_on(&self.connection.lock().unwrap(), thread_id)
    }

    pub(crate) fn woken_runs(&self, thread_id: &str) -> rusqlite::Result<Vec<WokenRun>> {
        self.connection
            .lock()
            .unwrap()
            .prepare(WOKEN_RUNS)?
            .query_map([thread_id], |row| {
                Ok(WokenRun {
                    id: row.get(0)?, status: row.get(1)?, output: row.get(2)?, created_at_ms: row.get(3)?,
                    session_id: row.get(4)?, source: row.get(5)?, display: row.get(6)?, owns_completion: row.get(7)?,
                    external: row.get::<_, Option<String>>(8)?.and_then(|text| serde_json::from_str(&text).ok()),
                })
            })?
            .collect()
    }

    pub(crate) fn provider_session(&self, id: &str) -> rusqlite::Result<Option<SessionRecord>> {
        let db = self.connection.lock().unwrap();
        read(&db, id).optional()
    }

    pub(crate) fn session_of_run(&self, run_id: &str) -> rusqlite::Result<Option<String>> {
        of_run(&self.connection.lock().unwrap(), run_id)
    }

    /// Records what a turn left running. `true` when the session stays alive.
    pub(crate) fn finish_turn(
        &self,
        session_id: &str,
        live_tasks: &[String],
        // A person's turn is already with the process, so it stays in use.
        sent_turn: bool,
        delivery_backend: &str,
    ) -> rusqlite::Result<bool> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((thread, run)) = live(&tx, session_id)? else {
            return Ok(false);
        };
        let mut emitted = Vec::new();
        let recorded = tx
            .prepare("SELECT task_id FROM background_tasks WHERE session_id = ?1 AND status = 'running'")?
            .query_map([session_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for task in recorded.iter().filter(|task| !live_tasks.contains(task)) {
            emitted.push(end_task(&tx, session_id, task, "completed", &thread, &run)?);
        }
        for task in live_tasks.iter().filter(|task| !recorded.contains(task)) {
            tx.execute(
                "INSERT INTO background_tasks (session_id, task_id, run_id, status, started_at_ms)
                 VALUES (?1, ?2, ?3, 'running', ?4) ON CONFLICT DO NOTHING",
                params![session_id, task, run, now_ms()],
            )?;
            emitted.push(events::append(
                &tx, "task_status_changed", &thread, &run,
                json!({ "sessionRef": session_id, "taskId": task, "status": "running" }),
            )?);
        }
        let waiting: i64 = tx.query_row(
            "SELECT COUNT(*) FROM provider_sessions WHERE state = 'waiting'",
            [],
            |row| row.get(0),
        )?;
        let keep = !live_tasks.is_empty() && waiting < MAX_WAITING_SESSIONS;
        if sent_turn {
            self.commit_with_events(tx, emitted)?;
            return Ok(true);
        }
        if keep {
            tx.execute("UPDATE provider_sessions SET state = 'waiting' WHERE id = ?1", [session_id])?;
            emitted.push(events::append(
                &tx, "session_state_changed", &thread, &run,
                json!({ "sessionRef": session_id, "state": "waiting" }),
            )?);
        } else {
            let reason = if live_tasks.is_empty() { "idle" } else { "session_limit" };
            emitted.extend(close(&tx, session_id, reason, "stopped", false, delivery_backend)?);
        }
        self.commit_with_events(tx, emitted)?;
        Ok(keep)
    }

    /// Ends a session; its unfinished tasks are recorded as `task_status`.
    pub(crate) fn close_provider_session(
        &self,
        session_id: &str,
        reason: &str,
        task_status: &str,
        delivery_backend: &str,
    ) -> rusqlite::Result<()> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let emitted = close(&tx, session_id, reason, task_status, false, delivery_backend)?;
        self.commit_with_events(tx, emitted)
    }

    /// Sessions left open by a Core that ended abnormally. Their processes died with
    /// its job objects, so their tasks are lost, and nothing is resent.
    pub(crate) fn reconcile_orphan_sessions(&self, delivery_backend: &str) -> rusqlite::Result<()> {
        let open = self
            .provider_sessions()?
            .into_iter()
            .filter(|session| session.state != "closed");
        for session in open {
            self.close_provider_session(&session.id, "core_restarted", "lost", delivery_backend)?;
        }
        Ok(())
    }
}

/// Thread and latest run of a session that is not closed.
fn live(tx: &Transaction<'_>, session_id: &str) -> rusqlite::Result<Option<(String, String)>> {
    tx.query_row(
        "SELECT thread_id, last_run_id FROM provider_sessions WHERE id = ?1 AND state != 'closed'",
        [session_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .optional()
}

fn end_task(
    tx: &Transaction<'_>,
    session_id: &str,
    task_id: &str,
    status: &str,
    thread: &str,
    run: &str,
) -> rusqlite::Result<events::DurableEvent> {
    tx.execute(
        "UPDATE background_tasks SET status = ?1, ended_at_ms = ?2
         WHERE session_id = ?3 AND task_id = ?4 AND status = 'running'",
        params![status, now_ms(), session_id, task_id],
    )?;
    events::append(
        tx, "task_status_changed", thread, run,
        json!({ "sessionRef": session_id, "taskId": task_id, "status": status }),
    )
}

fn close(
    tx: &Transaction<'_>,
    session_id: &str,
    reason: &str,
    task_status: &str,
    // A completed child is already being held back for its tasks.
    held: bool,
    delivery_backend: &str,
) -> rusqlite::Result<Vec<events::DurableEvent>> {
    let Some((thread, run)) = live(tx, session_id)? else {
        return Ok(Vec::new());
    };
    let had_tasks = held || has_running_tasks(tx, &thread)?;
    let running = tx
        .prepare("SELECT task_id FROM background_tasks WHERE session_id = ?1 AND status = 'running'")?
        .query_map([session_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut emitted = Vec::new();
    for task in &running {
        emitted.push(end_task(tx, session_id, task, task_status, &thread, &run)?);
    }
    tx.execute(
        "UPDATE provider_sessions SET state = 'closed', close_reason = ?1, closed_at_ms = ?2
         WHERE id = ?3",
        params![reason, now_ms(), session_id],
    )?;
    tx.execute("DELETE FROM session_leases WHERE session_ref = ?1", [session_id])?;
    emitted.push(events::append(
        tx, "session_state_changed", &thread, &run,
        json!({ "sessionRef": session_id, "state": "closed", "reason": reason }),
    )?);
    // A completed child held back for its tasks is complete now.
    if had_tasks {
        let parent: Option<String> = tx.query_row(
            "SELECT parent_thread_id FROM threads WHERE id = ?1",
            [&thread],
            |row| row.get(0),
        )?;
        let completed: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1 AND status = 'completed')",
            [&run],
            |row| row.get(0),
        )?;
        if let Some(parent) = parent.filter(|_| completed) {
            delivery::enqueue(tx, &parent, "child_completed", &thread, delivery_backend)?;
        }
    }
    Ok(emitted)
}

impl Runs {
    pub(crate) fn running_tasks(&self, session_id: &str) -> rusqlite::Result<Vec<String>> {
        self.connection
            .lock()
            .unwrap()
            .prepare("SELECT task_id FROM background_tasks WHERE session_id = ?1 AND status = 'running'")?
            .query_map([session_id], |row| row.get(0))?
            .collect()
    }

    pub(crate) fn claim_waiting_session(&self, session_id: &str) -> rusqlite::Result<bool> {
        Ok(self.connection.lock().unwrap().execute(
            "UPDATE provider_sessions SET state = 'active' WHERE id = ?1 AND state = 'waiting'",
            [session_id],
        )? == 1)
    }

    pub(crate) fn release_claimed_session(&self, session_id: &str) -> rusqlite::Result<()> {
        self.connection.lock().unwrap().execute(
            "UPDATE provider_sessions SET state = 'waiting' WHERE id = ?1 AND state = 'active'",
            [session_id],
        )?;
        Ok(())
    }

    pub(crate) fn stop_background_task(&self, session_id: &str, task_id: &str) -> rusqlite::Result<()> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((thread, run)) = live(&tx, session_id)? else {
            return Ok(());
        };
        let event = end_task(&tx, session_id, task_id, "stopped", &thread, &run)?;
        self.commit_with_events(tx, vec![event])
    }
}

impl Runs {
    /// Records that a task ended by itself. A waiting session with none left closes.
    pub(crate) fn end_background_task(
        &self,
        session_id: &str,
        task_id: &str,
        status: &str,
        delivery_backend: &str,
    ) -> rusqlite::Result<()> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((thread, run)) = live(&tx, session_id)? else {
            return Ok(());
        };
        let mut emitted = vec![end_task(&tx, session_id, task_id, status, &thread, &run)?];
        let idle: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM provider_sessions WHERE id = ?1 AND state = 'waiting')",
            [session_id],
            |row| row.get(0),
        )?;
        // A process that answers the end of a task reports it inside that turn instead.
        if idle && !has_running_tasks(&tx, &thread)? {
            emitted.extend(close(&tx, session_id, "idle", "stopped", true, delivery_backend)?);
        }
        self.commit_with_events(tx, emitted)
    }

    /// A run for a turn the session's process began by itself. It has the settings
    /// of the run before it, and takes over the session's lease.
    pub(crate) fn create_woken_run(&self, session_id: &str) -> rusqlite::Result<Option<String>> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some((thread, last_run)) = live(&tx, session_id)? else {
            return Ok(None);
        };
        let run_id: String = tx.query_row(
            "INSERT INTO runs (id, thread_id, status, provider_id, permission_mode, project_id,
                               agent_id, session_id, provider_session)
             SELECT 'run-' || lower(hex(randomblob(16))), thread_id, 'queued', provider_id,
                    permission_mode, project_id, agent_id, session_id, provider_session
             FROM runs WHERE id = ?1
             RETURNING id",
            [&last_run],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO run_snapshots
             SELECT ?1, thread_id, project_id, agent_id, agent_version, profile_id, profile_version,
                    role_id, role_version, provider_id, model, reasoning, permission_mode,
                    knowledge_ref_path, memory_refs_json, isolation_boundary_json,
                    'background_task', resolved_json, ?2
             FROM run_snapshots WHERE run_id = ?3",
            params![run_id, now_ms(), last_run],
        )?;
        crate::a2a_serve::limit::inherit(&tx, session_id, &last_run, &run_id)?;
        tx.execute(
            "UPDATE session_leases SET run_id = ?1 WHERE session_ref = ?2",
            params![run_id, session_id],
        )?;
        tx.execute(
            "UPDATE provider_sessions SET state = 'active', last_run_id = ?1 WHERE id = ?2",
            params![run_id, session_id],
        )?;
        let event = events::append(
            &tx, "run_created", &thread, &run_id,
            json!({ "status": "queued", "spawnSource": "background_task" }),
        )?;
        self.commit_with_event(tx, event)?;
        Ok(Some(run_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What every open chat asks for again and again must not read other threads' history.
    #[test]
    fn the_background_queries_search_by_thread_and_scan_no_table() {
        let runs = Runs::open(std::path::Path::new(":memory:"), 1024).unwrap();
        let db = runs.connection.lock().unwrap();
        for query in [OPEN_SESSIONS_OF, WOKEN_RUNS] {
            let plan = db
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map(["t"], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(plan.iter().any(|step| step.contains("(thread_id=?)")), "{plan:?}");
            assert!(!plan.iter().any(|step| step.starts_with("SCAN")), "{plan:?}");
        }
    }

    #[test]
    fn open_sessions_are_the_threads_own_with_their_tasks() {
        let runs = Runs::open(std::path::Path::new(":memory:"), 1024).unwrap();
        runs.connection
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO threads (id) VALUES ('mine'), ('other');
                 INSERT INTO provider_sessions
                     (id, thread_id, provider_id, settings, state, last_run_id, opened_at_ms) VALUES
                     ('old', 'mine', 'p', '{}', 'closed', 'r1', 1),
                     ('live', 'mine', 'p', '{}', 'waiting', 'r2', 2),
                     ('theirs', 'other', 'p', '{}', 'active', 'r3', 3);
                 INSERT INTO background_tasks (session_id, task_id, run_id, status, started_at_ms)
                     VALUES ('live', 'task', 'r2', 'running', 2);",
            )
            .unwrap();
        let open = runs.open_sessions_of("mine").unwrap();
        assert_eq!(open.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(), ["live"]);
        assert_eq!(open[0].tasks.len(), 1);
        assert!(runs.open_sessions_of("none").unwrap().is_empty());
    }
}
