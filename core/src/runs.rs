use crate::agents;
use crate::events::{self, CatchUp, DurableEvent, EventWindow, ResyncRequired};
use crate::profiles::{self, ResolveRunInput, ResolvedExecution};
use crate::provider::ProviderRegistry;
use crate::slow::TimedMutex;
use crate::{delivery, inbox_tools, sessions, workflow};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::broadcast;

const THREAD_ID: &str = "synthetic-thread";
const RUN_ID: &str = "synthetic-run";
const STAGES: [&str; 7] = [
    "queued",
    "starting",
    "running",
    "waiting_child",
    "waiting_human",
    "finalizing",
    "completed",
];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Thread {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Run {
    pub id: String,
    pub thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_text: Option<String>,
    /// How full the provider's context was at its last report; only for a run that reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<Value>,
    /// The tokens the run used, where the provider reports them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// What the provider did besides speak (tool calls, thinking), in order; only the ones
    /// after the sequence number the reader asked for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<RunEvent>,
}

/// One thing a provider did during a run. `output_at` is how much of the run's text, in
/// UTF-16 units as the plugin counts them, had been said when it happened, so a reader that
/// polls can put it back between the words it belongs between.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunEvent {
    pub seq: i64,
    pub output_at: i64,
    pub payload: Value,
}

/// A run keeps at most this many events, and each at most this many bytes: the list is
/// there to be drawn, not to be a second transcript.
const MAX_RUN_EVENTS: i64 = 1_000;
const MAX_RUN_EVENT_BYTES: usize = 24_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ThreadRun {
    pub thread: Thread,
    pub run: Run,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct RunState {
    #[serde(flatten)]
    pub run: Run,
    pub status: String,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    threads: Vec<Thread>,
    runs: Vec<RunState>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inbox: Vec<workflow::Question>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deliveries: Vec<delivery::Intent>,
    #[serde(flatten)]
    window: EventWindow,
}

pub(crate) struct Runs {
    pub(crate) connection: TimedMutex<Connection>,
    retention: i64,
    committed: broadcast::Sender<DurableEvent>,
}

impl Runs {
    pub(crate) fn open(path: &Path, retention: i64) -> rusqlite::Result<Self> {
        let mut connection =
            Connection::open_with_flags(path, OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS threads (
                id TEXT PRIMARY KEY NOT NULL
            );
            CREATE TABLE IF NOT EXISTS runs (
                id TEXT PRIMARY KEY NOT NULL,
                thread_id TEXT NOT NULL REFERENCES threads(id),
                status TEXT NOT NULL DEFAULT 'queued'
            );",
        )?;
        for (column, ddl) in [
            ("status", "ALTER TABLE runs ADD COLUMN status TEXT NOT NULL DEFAULT 'queued'"),
            ("provider_id", "ALTER TABLE runs ADD COLUMN provider_id TEXT"),
            ("session_id", "ALTER TABLE runs ADD COLUMN session_id TEXT"),
            ("permission_mode", "ALTER TABLE runs ADD COLUMN permission_mode TEXT"),
            ("error_message", "ALTER TABLE runs ADD COLUMN error_message TEXT"),
            ("output_text", "ALTER TABLE runs ADD COLUMN output_text TEXT"),
            ("context_usage", "ALTER TABLE runs ADD COLUMN context_usage TEXT"),
            ("output_len", "ALTER TABLE runs ADD COLUMN output_len INTEGER NOT NULL DEFAULT 0"),
            ("usage", "ALTER TABLE runs ADD COLUMN usage TEXT"),
            // Whether its provider was ever live: a run can fail or be cancelled straight from the queue.
            ("started", "ALTER TABLE runs ADD COLUMN started INTEGER NOT NULL DEFAULT 0"),
            // When it ran and ended. Recorded by triggers, so that every way a run changes is covered.
            ("started_at_ms", "ALTER TABLE runs ADD COLUMN started_at_ms INTEGER"),
            ("ended_at_ms", "ALTER TABLE runs ADD COLUMN ended_at_ms INTEGER"),
        ] {
            let exists = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info('runs') WHERE name = ?1)",
                [column],
                |row| row.get::<_, bool>(0),
            )?;
            if !exists {
                transaction.execute(ddl, [])?;
            }
        }
        transaction.execute_batch(
            "CREATE TABLE IF NOT EXISTS run_events (
                run_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                output_at INTEGER NOT NULL,
                payload TEXT NOT NULL,
                PRIMARY KEY (run_id, seq)
            );
            CREATE INDEX IF NOT EXISTS runs_by_thread ON runs (thread_id);
            CREATE TRIGGER IF NOT EXISTS runs_started_at AFTER UPDATE OF status ON runs
            WHEN NEW.status = 'running' AND NEW.started_at_ms IS NULL
            BEGIN
                UPDATE runs SET started_at_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
                 WHERE id = NEW.id;
            END;
            CREATE TRIGGER IF NOT EXISTS runs_ended_at AFTER UPDATE OF status ON runs
            WHEN NEW.status IN ('completed', 'cancelled', 'failed')
              AND OLD.status NOT IN ('completed', 'cancelled', 'failed') AND NEW.ended_at_ms IS NULL
            BEGIN
                UPDATE runs SET ended_at_ms = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
                 WHERE id = NEW.id;
            END;",
        )?;
        workflow::initialize(&transaction)?;
        profiles::initialize(&transaction)?;
        agents::initialize(&transaction)?;
        sessions::initialize(&transaction)?;
        inbox_tools::initialize(&transaction)?;
        crate::services::initialize(&transaction)?;
        delivery::initialize(&transaction)?;
        events::initialize(&transaction)?;
        crate::a2a::store::initialize(&transaction)?;
        crate::a2a_remote::initialize(&transaction)?;
        crate::a2a_serve::initialize(&transaction)?;
        crate::thread_execution::initialize(&transaction)?;
        crate::work_places::initialize(&transaction)?;
        crate::worktrees::initialize(&transaction)?;
        crate::a2a_handoff::initialize(&transaction)?;
        crate::a2a_spawn::initialize(&transaction)?;
        crate::task_waits::initialize(&transaction)?;
        crate::ceiling::initialize(&transaction)?;
        crate::triggers::initialize(&transaction)?;
        events::prune(&transaction, retention)?;
        transaction.commit()?;
        Ok(Self {
            connection: TimedMutex::new(connection),
            retention,
            committed: broadcast::channel(512).0,
        })
    }

    pub(crate) fn create_fixture(&self) -> rusqlite::Result<(bool, ThreadRun)> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO threads (id) VALUES (?1) ON CONFLICT(id) DO NOTHING",
            [THREAD_ID],
        )?;
        let created = transaction.execute(
            "INSERT INTO runs (id, thread_id) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
            [RUN_ID, THREAD_ID],
        )? == 1;
        let fixture = read_run(&transaction, RUN_ID)?;
        if created {
            self.commit_event(transaction, "thread_run_created", &fixture.run, STAGES[0])?;
        } else {
            transaction.commit()?;
        }
        Ok((created, fixture))
    }

    pub(crate) fn advance(&self, id: &str) -> rusqlite::Result<Option<RunState>> {
        if id != RUN_ID {
            return Ok(None);
        }
        self.advance_run(id, None)
    }

    pub(crate) fn advance_child(&self, parent: &str, id: &str) -> rusqlite::Result<Option<RunState>> {
        self.advance_run(id, Some(parent))
    }

    fn advance_run(&self, id: &str, parent: Option<&str>) -> rusqlite::Result<Option<RunState>> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state = transaction
            .query_row(
                "SELECT runs.id, thread_id, status FROM runs JOIN threads ON threads.id = thread_id
                 WHERE runs.id = ?1 AND parent_thread_id IS ?2",
                params![id, parent],
                read_run_state,
            )
            .optional()?;
        let Some(mut state) = state else {
            return Ok(None);
        };
        let index = STAGES
            .iter()
            .position(|stage| *stage == state.status)
            .ok_or(rusqlite::Error::InvalidQuery)?;
        // The scoped completion command owns the child's final transition and notification.
        if let Some(next) = STAGES.get(index + 1).filter(|next| parent.is_none() || **next != "completed") {
            transaction.execute(
                "UPDATE runs SET status = ?1 WHERE id = ?2",
                params![next, id],
            )?;
            self.commit_event(transaction, "run_status_changed", &state.run, next)?;
            state.status = (*next).to_owned();
        } else {
            transaction.commit()?;
        }
        Ok(Some(state))
    }

    pub(crate) fn commit_event(
        &self,
        transaction: Transaction<'_>,
        event_type: &str,
        run: &Run,
        status: &str,
    ) -> rusqlite::Result<()> {
        let event = events::append(
            &transaction,
            event_type,
            &run.thread_id,
            &run.id,
            json!({ "status": status }),
        )?;
        self.commit_with_event(transaction, event)
    }

    /// One transaction of the A2A module: runs `change`, then commits with the client-feed
    /// events it returns, or rolls back if it fails. The connection lock is held throughout.
    pub(crate) fn with_transaction<T, E: From<rusqlite::Error>>(
        &self,
        change: impl FnOnce(&Transaction<'_>) -> Result<(T, Vec<DurableEvent>), E>,
    ) -> Result<T, E> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (value, feed) = change(&transaction)?;
        self.commit_with_events(transaction, feed)?;
        Ok(value)
    }

    pub(crate) fn commit_with_event(
        &self,
        transaction: Transaction<'_>,
        event: DurableEvent,
    ) -> rusqlite::Result<()> {
        events::prune(&transaction, self.retention)?;
        transaction.commit()?;
        // The connection lock is still held, so concurrent commits publish in sequence order.
        let _ = self.committed.send(event);
        Ok(())
    }

    /// Commits several events of one change and publishes them in order.
    pub(crate) fn commit_with_events(
        &self,
        transaction: Transaction<'_>,
        emitted: Vec<DurableEvent>,
    ) -> rusqlite::Result<()> {
        events::prune(&transaction, self.retention)?;
        transaction.commit()?;
        for event in emitted {
            let _ = self.committed.send(event);
        }
        Ok(())
    }

    pub(crate) fn snapshot(&self, project_id: Option<&str>) -> rusqlite::Result<Snapshot> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction()?;
        let (threads, runs) = match project_id {
            Some(pid) => {
                let threads = transaction
                    .prepare(
                        "SELECT id, parent_thread_id, project_id, agent_id
                         FROM threads WHERE project_id = ?1 ORDER BY id",
                    )?
                    .query_map([pid], |row| {
                        Ok(Thread {
                            id: row.get(0)?,
                            parent_thread_id: row.get(1)?,
                            project_id: row.get(2)?,
                            agent_id: row.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let runs = transaction
                    .prepare(
                        "SELECT id, thread_id, status, provider_id, session_id, permission_mode,
                                error_message, output_text, project_id, agent_id
                         FROM runs WHERE project_id = ?1 ORDER BY id",
                    )?
                    .query_map([pid], read_full_run_state)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                (threads, runs)
            }
            None => {
                let threads = transaction
                    .prepare(
                        "SELECT id, parent_thread_id, project_id, agent_id FROM threads ORDER BY id",
                    )?
                    .query_map([], |row| {
                        Ok(Thread {
                            id: row.get(0)?,
                            parent_thread_id: row.get(1)?,
                            project_id: row.get(2)?,
                            agent_id: row.get(3)?,
                        })
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let runs = transaction
                    .prepare(
                        "SELECT id, thread_id, status, provider_id, session_id, permission_mode,
                                error_message, output_text, project_id, agent_id
                         FROM runs ORDER BY id",
                    )?
                    .query_map([], read_full_run_state)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                (threads, runs)
            }
        };
        let window = events::window(&transaction)?;
        let (inbox, deliveries) = match project_id {
            Some(_) => {
                let mut inbox = Vec::new();
                let mut deliveries = Vec::new();
                for thread in &threads {
                    inbox.extend(workflow::questions(&transaction, Some(&thread.id))?);
                    deliveries.extend(delivery::for_scope(&transaction, Some(&thread.id))?);
                }
                (inbox, deliveries)
            }
            None => (
                workflow::questions(&transaction, None)?,
                delivery::for_scope(&transaction, None)?,
            ),
        };
        transaction.commit()?;
        Ok(Snapshot {
            threads,
            runs,
            inbox,
            deliveries,
            window,
        })
    }

    pub(crate) fn catch_up(&self, cursor: u64) -> rusqlite::Result<Result<CatchUp, ResyncRequired>> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction()?;
        let result = events::after(&transaction, cursor)?;
        transaction.commit()?;
        Ok(result)
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<DurableEvent> {
        self.committed.subscribe()
    }

    pub(crate) fn create_thread_with_options(
        &self,
        requested_id: Option<&str>,
        parent_thread_id: Option<&str>,
        role_id: Option<&str>,
        profile_id: Option<&str>,
        project_id: Option<&str>,
        agent_id: Option<&str>,
    ) -> profiles::Result<Thread> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let agent = match agent_id {
            Some(aid) => {
                let loaded = agents::read_agent_tx(&transaction, aid)?.ok_or_else(|| {
                    profiles::ProfileError::NotFound(
                        "agent_not_found",
                        format!("Agent '{aid}' was not found."),
                    )
                })?;
                if loaded.status == "archived" {
                    return Err(profiles::ProfileError::Conflict(
                        "agent_archived",
                        format!("Agent '{aid}' is archived."),
                    ));
                }
                Some(loaded)
            }
            None => None,
        };
        if let (Some(pid), Some(a)) = (project_id, &agent) {
            if a.project_id != pid {
                return Err(profiles::ProfileError::Forbidden(
                    "project_scope_violation",
                    format!(
                        "Agent '{}' belongs to project '{}' and cannot be attached to project '{pid}'.",
                        a.id, a.project_id
                    ),
                ));
            }
        }
        let effective_project_id: Option<String> = project_id
            .map(str::to_owned)
            .or_else(|| agent.as_ref().map(|a| a.project_id.clone()));
        if let Some(ref pid) = effective_project_id {
            if agents::read_project_tx(&transaction, pid)?.is_none() {
                return Err(profiles::ProfileError::NotFound(
                    "project_not_found",
                    format!("Project '{pid}' was not found."),
                ));
            }
        }

        if let Some(parent) = parent_thread_id {
            let parent_project_id: Option<Option<String>> = transaction
                .query_row(
                    "SELECT project_id FROM threads WHERE id = ?1",
                    [parent],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(parent_project_id) = parent_project_id else {
                return Err(profiles::ProfileError::NotFound(
                    "thread_not_found",
                    format!("Parent thread '{parent}' was not found."),
                ));
            };
            if let (Some(pp), Some(cp)) = (&parent_project_id, &effective_project_id) {
                if pp != cp {
                    return Err(profiles::ProfileError::Forbidden(
                        "project_scope_violation",
                        format!(
                            "Child thread project '{cp}' does not match parent thread project '{pp}'."
                        ),
                    ));
                }
            }
            let (_, parent_depth, _) = profiles::thread_hierarchy_stats(&transaction, parent)?;
            let existing_children: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM threads WHERE parent_thread_id = ?1",
                [parent],
                |row| row.get(0),
            )?;
            let (parent_max_children, parent_max_depth) =
                profiles::read_thread_latest_limits(&transaction, parent)?;

            let role = match role_id {
                Some(rid) => Some(profiles::read_role_tx(&transaction, rid)?.ok_or_else(|| {
                    profiles::ProfileError::NotFound(
                        "role_not_found",
                        format!("Role '{rid}' was not found."),
                    )
                })?),
                None => None,
            };
            let effective_pid = profile_id
                .map(str::to_owned)
                .or_else(|| role.as_ref().and_then(|r| r.default_profile_id.clone()));
            let profile = match effective_pid.as_deref() {
                Some(pid) => {
                    let prof =
                        profiles::read_profile_tx(&transaction, pid)?.ok_or_else(|| {
                            profiles::ProfileError::NotFound(
                                "profile_not_found",
                                format!("Profile '{pid}' was not found."),
                            )
                        })?;
                    if prof.status == "deprecated" {
                        return Err(profiles::ProfileError::Conflict(
                            "profile_deprecated",
                            format!("Profile '{pid}' is deprecated."),
                        ));
                    }
                    if let Some(ref r) = role {
                        if !r.allowed_profile_ids.is_empty()
                            && !r.allowed_profile_ids.iter().any(|allowed| allowed == &prof.id)
                        {
                            return Err(profiles::ProfileError::Forbidden(
                                "profile_not_allowed",
                                format!(
                                    "Profile '{}' is not allowed by role '{}'.",
                                    prof.id, r.id
                                ),
                            ));
                        }
                    }
                    Some(prof)
                }
                None => None,
            };

            let effective_max_depth = profiles::min_opt(
                Some(profiles::GLOBAL_MAX_SPAWN_DEPTH),
                profiles::min_opt(
                    parent_max_depth,
                    role.as_ref().and_then(|r| r.max_spawn_depth),
                ),
            )
            .unwrap_or(profiles::GLOBAL_MAX_SPAWN_DEPTH);
            if parent_depth + 1 > effective_max_depth {
                return Err(profiles::ProfileError::Forbidden(
                    "limit_exceeded",
                    format!(
                        "Child depth {} exceeds maxSpawnDepth {effective_max_depth}.",
                        parent_depth + 1
                    ),
                ));
            }

            let effective_max_children = profiles::min_opt(
                Some(profiles::GLOBAL_MAX_CHILDREN),
                profiles::min_opt(
                    parent_max_children,
                    profiles::min_opt(
                        role.as_ref().and_then(|r| r.max_children),
                        profile.as_ref().and_then(|p| p.max_children),
                    ),
                ),
            )
            .unwrap_or(profiles::GLOBAL_MAX_CHILDREN);
            if existing_children + 1 > effective_max_children {
                return Err(profiles::ProfileError::Forbidden(
                    "limit_exceeded",
                    format!(
                        "Child count {} exceeds maxChildren {effective_max_children}.",
                        existing_children + 1
                    ),
                ));
            }
        }

        let id = match requested_id {
            Some(id) => {
                let inserted = transaction.execute(
                    "INSERT INTO threads (id, parent_thread_id, project_id, agent_id) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO NOTHING",
                    params![id, parent_thread_id, effective_project_id, agent_id],
                )?;
                if inserted == 0 {
                    return Err(profiles::ProfileError::Conflict(
                        "thread_exists",
                        format!("Thread '{id}' already exists."),
                    ));
                }
                id.to_owned()
            }
            None => transaction.query_row(
                "INSERT INTO threads (id, parent_thread_id, project_id, agent_id)
                 VALUES ('thread-' || lower(hex(randomblob(16))), ?1, ?2, ?3) RETURNING id",
                params![parent_thread_id, effective_project_id, agent_id],
                |row| row.get(0),
            )?,
        };
        transaction.commit()?;
        Ok(Thread {
            id,
            parent_thread_id: parent_thread_id.map(str::to_owned),
            project_id: effective_project_id,
            agent_id: agent_id.map(str::to_owned),
        })
    }

    pub(crate) fn create_resolved_provider_run(
        &self,
        providers: &ProviderRegistry,
        operation_id: &str,
        input: &ResolveRunInput<'_>,
        settings: &str,
    ) -> profiles::Result<(bool, ThreadRun, Option<ResolvedExecution>)> {
        let origin = crate::a2a_serve::limit::Origin::Core;
        self.create_provider_run_admitted(providers, operation_id, input, settings, origin, &|_| Ok(None))
    }

    /// As `create_resolved_provider_run`, but `admit` decides inside the same transaction whether a
    /// new run may exist at all; a replay of an operation that already has a run is not asked.
    pub(crate) fn create_provider_run_admitted(
        &self,
        providers: &ProviderRegistry,
        operation_id: &str,
        input: &ResolveRunInput<'_>,
        settings: &str,
        origin: crate::a2a_serve::limit::Origin,
        admit: &dyn Fn(&rusqlite::Transaction<'_>) -> rusqlite::Result<Option<&'static str>>,
    ) -> profiles::Result<(bool, ThreadRun, Option<ResolvedExecution>)> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let thread_exists: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)",
            [input.thread_id],
            |row| row.get(0),
        )?;
        if !thread_exists {
            return Err(profiles::ProfileError::NotFound(
                "thread_not_found",
                format!("Thread '{}' was not found.", input.thread_id),
            ));
        }

        let existing_op: Option<(String, String, String)> = transaction
            .query_row(
                "SELECT action, scope, subject_id FROM workflow_operations WHERE operation_id = ?1",
                [operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((action, scope, subject_id)) = existing_op {
            if action == "start_run" && scope == input.thread_id {
                let existing = read_run(&transaction, &subject_id)?;
                transaction.commit()?;
                return Ok((false, existing, None));
            }
            return Err(profiles::ProfileError::Conflict(
                "operation_conflict",
                format!("Operation '{operation_id}' was already used with a different scope."),
            ));
        }

        if let Some(reason) = admit(&transaction)? {
            return Err(profiles::ProfileError::Conflict("dispatch_not_admitted", reason.to_owned()));
        }
        // One turn per thread at a time, however it was asked for: by the plugin, by a wake, or by a
        // provider's own background turn that is still running.
        let busy: bool = transaction.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running'))",
            [input.thread_id],
            |row| row.get(0),
        )?;
        if busy {
            return Err(profiles::ProfileError::Conflict(
                "session_busy",
                "The thread is running a turn.".to_owned(),
            ));
        }
        let mut resolved = profiles::resolve_execution_tx(&transaction, providers, input)?;
        // What the thread's ceiling and rules allow, whoever asks for the run.
        if let Some(reason) = crate::ceiling::admit_run(&transaction, input.thread_id, operation_id, &mut resolved)? {
            return Err(profiles::ProfileError::Conflict("dispatch_not_admitted", reason.to_owned()));
        }
        // And what the limit on work a client began allows.
        let limited = match crate::a2a_serve::limit::admit_run(
            &transaction, input.thread_id, operation_id, origin, &mut resolved,
        )? {
            Ok(held) => held,
            Err(reason) => {
                return Err(profiles::ProfileError::Conflict("dispatch_not_admitted", reason.to_owned()));
            }
        };
        let mode_str = resolved.permission_mode.as_str();
        let resolved_project_id = resolved.project.as_ref().map(|p| p.id.as_str());
        let resolved_agent_id = resolved.agent.as_ref().map(|a| a.id.as_str());
        let run_id: String = transaction.query_row(
            "INSERT INTO runs (id, thread_id, status, provider_id, permission_mode, project_id, agent_id)
             VALUES ('run-' || lower(hex(randomblob(16))), ?1, 'queued', ?2, ?3, ?4, ?5)
             RETURNING id",
            params![
                input.thread_id,
                resolved.provider_id,
                mode_str,
                resolved_project_id,
                resolved_agent_id,
            ],
            |row| row.get(0),
        )?;
        if let Some(held) = &limited {
            crate::a2a_serve::limit::note_turn(&transaction, &run_id, held)?;
        }
        // Before the lease: a live session of this thread already holds its own.
        sessions::attach_tx(&transaction, &sessions::Attach {
            thread_id: input.thread_id,
            run_id: &run_id,
            provider_id: &resolved.provider_id,
            settings: &format!("{mode_str}:{settings}"),
            resume_session_id: input.resume_session_id,
            keeps_sessions: resolved.adapter.capabilities().supports_background_tasks,
        })?;
        if let Some(native_session_id) = input.resume_session_id {
            agents::acquire_session_lease_tx(
                &transaction,
                &resolved.provider_id,
                native_session_id,
                &run_id,
                input.thread_id,
                resolved_agent_id,
            )?;
            // The session holds it from now, even if this turn never reports its id.
            transaction.execute(
                "UPDATE session_leases SET session_ref = (SELECT provider_session FROM runs WHERE id = ?1)
                 WHERE run_id = ?1",
                [&run_id],
            )?;
        }
        transaction.execute(
            "INSERT INTO workflow_operations (operation_id, action, scope, subject_id)
             VALUES (?1, 'start_run', ?2, ?3)",
            params![operation_id, input.thread_id, run_id],
        )?;
        let snapshot =
            profiles::insert_run_snapshot_tx(&transaction, &run_id, input.thread_id, &resolved)?;
        let created = read_run(&transaction, &run_id)?;
        let mut payload = json!({
            "status": "queued",
            "providerId": resolved.provider_id,
            "permissionMode": mode_str,
            "spawnSource": snapshot.spawn_source,
        });
        if let Some(obj) = payload.as_object_mut() {
            if let Some(ref pid) = snapshot.project_id {
                obj.insert("projectId".to_owned(), json!(pid));
            }
            if let Some(ref aid) = snapshot.agent_id {
                obj.insert("agentId".to_owned(), json!(aid));
            }
            if let Some(ref pid) = snapshot.profile_id {
                obj.insert("profileId".to_owned(), json!(pid));
            }
            if let Some(pv) = snapshot.profile_version {
                obj.insert("profileVersion".to_owned(), json!(pv));
            }
            if let Some(ref rid) = snapshot.role_id {
                obj.insert("roleId".to_owned(), json!(rid));
            }
            if let Some(rv) = snapshot.role_version {
                obj.insert("roleVersion".to_owned(), json!(rv));
            }
        }
        let event = events::append(&transaction, "run_created", input.thread_id, &run_id, payload)?;
        self.commit_with_event(transaction, event)?;
        Ok((true, created, Some(resolved)))
    }

    pub(crate) fn mark_run_running(
        &self,
        run_id: &str,
        provider_id: &str,
        pid: u32,
    ) -> rusqlite::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let thread_id: Option<String> = transaction
            .query_row(
                "SELECT thread_id FROM runs WHERE id = ?1 AND status = 'queued'",
                [run_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(thread_id) = thread_id else {
            transaction.commit()?;
            return Ok(false);
        };
        transaction.execute(
            "UPDATE runs SET status = 'running', started = 1 WHERE id = ?1 AND status = 'queued'",
            [run_id],
        )?;
        let event = events::append(
            &transaction,
            "run_status_changed",
            &thread_id,
            run_id,
            json!({
                "status": "running",
                "providerId": provider_id,
                "pid": pid,
            }),
        )?;
        self.commit_with_event(transaction, event)?;
        Ok(true)
    }

    pub(crate) fn bind_run_session(
        &self,
        run_id: &str,
        provider_id: &str,
        session_id: &str,
    ) -> rusqlite::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(String, Option<String>)> = transaction
            .query_row(
                "SELECT thread_id, agent_id FROM runs WHERE id = ?1 AND status NOT IN ('completed', 'cancelled', 'failed')",
                [run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((thread_id, agent_id)) = row else {
            transaction.commit()?;
            return Ok(false);
        };
        transaction.execute(
            "UPDATE runs SET session_id = ?1 WHERE id = ?2",
            params![session_id, run_id],
        )?;
        let _ = agents::bind_session_lease_tx(
            &transaction,
            provider_id,
            session_id,
            run_id,
            &thread_id,
            agent_id.as_deref(),
        )?;
        if let Some(session) = sessions::of_run(&transaction, run_id)? {
            transaction.execute(
                "UPDATE provider_sessions SET native_session_id = ?1 WHERE id = ?2",
                params![session_id, session],
            )?;
            transaction.execute(
                "UPDATE session_leases SET session_ref = ?1 WHERE run_id = ?2",
                params![session, run_id],
            )?;
        }
        let event = events::append(
            &transaction,
            "run_session_bound",
            &thread_id,
            run_id,
            json!({
                "providerId": provider_id,
                "sessionId": session_id,
            }),
        )?;
        self.commit_with_event(transaction, event)?;
        Ok(true)
    }

    pub(crate) fn append_run_delta(&self, run_id: &str, delta: &str) -> rusqlite::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let thread_id: Option<String> = transaction
            .query_row(
                "SELECT thread_id FROM runs WHERE id = ?1 AND status NOT IN ('completed', 'cancelled', 'failed')",
                [run_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(thread_id) = thread_id else {
            transaction.commit()?;
            return Ok(false);
        };
        transaction.execute(
            "UPDATE runs SET output_text = COALESCE(output_text, '') || ?1,
                output_len = output_len + ?3 WHERE id = ?2",
            params![delta, run_id, delta.encode_utf16().count() as i64],
        )?;
        let event = events::append(
            &transaction,
            "run_output_delta",
            &thread_id,
            run_id,
            json!({ "delta": delta }),
        )?;
        self.commit_with_event(transaction, event)?;
        Ok(true)
    }

    /// Keeps one thing the provider did, after the words it had said so far. Past the cap
    /// the event is dropped: a run that long has already shown what it was doing.
    pub(crate) fn append_run_event(&self, run_id: &str, payload: &Value) -> rusqlite::Result<()> {
        let mut text = payload.to_string();
        if text.len() > MAX_RUN_EVENT_BYTES {
            text = json!({ "kind": payload["kind"], "truncated": true }).to_string();
        }
        self.connection.lock().unwrap().execute(
            "INSERT INTO run_events (run_id, seq, output_at, payload)
             SELECT ?1, COALESCE((SELECT MAX(seq) FROM run_events WHERE run_id = ?1), 0) + 1,
                    runs.output_len, ?2
             FROM runs WHERE runs.id = ?1 AND runs.status NOT IN ('completed', 'cancelled', 'failed')
               AND (SELECT COUNT(*) FROM run_events WHERE run_id = ?1) < ?3",
            params![run_id, text, MAX_RUN_EVENTS],
        )?;
        Ok(())
    }

    /// The run with the events after `after`, or all of them for `0`.
    pub(crate) fn get_with_events(&self, id: &str, after: i64) -> rusqlite::Result<Option<ThreadRun>> {
        let connection = self.connection.lock().unwrap();
        let Some(mut found) = read_run(&connection, id).optional()? else {
            return Ok(None);
        };
        let mut statement = connection.prepare(
            "SELECT seq, output_at, payload FROM run_events
             WHERE run_id = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        found.run.events = statement
            .query_map(params![id, after], |row| {
                let payload: String = row.get(2)?;
                Ok(RunEvent {
                    seq: row.get(0)?,
                    output_at: row.get(1)?,
                    payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Some(found))
    }

    /// Keeps how full the provider's context is; each report replaces the last.
    pub(crate) fn set_run_context_usage(&self, run_id: &str, usage: &Value) -> rusqlite::Result<()> {
        self.connection.lock().unwrap().execute(
            "UPDATE runs SET context_usage = ?1
             WHERE id = ?2 AND status NOT IN ('completed', 'cancelled', 'failed')",
            params![usage.to_string(), run_id],
        )?;
        Ok(())
    }

    /// Keeps the tokens a run used. Only counts are kept, and also for a run that was stopped or
    /// failed: they were spent all the same.
    pub(crate) fn set_run_usage(&self, run_id: &str, usage: &Value) -> rusqlite::Result<()> {
        let mut kept = serde_json::Map::new();
        for name in ["inputTokens", "outputTokens", "cacheWriteTokens", "cacheReadTokens"] {
            if let Some(count) = usage[name].as_u64() {
                kept.insert(name.to_owned(), json!(count));
            }
        }
        if let Some(cost) = usage["costUsd"].as_f64().filter(|cost| cost.is_finite() && *cost >= 0.0) {
            kept.insert("costUsd".to_owned(), json!(cost));
        }
        if usage["mainLoopOnly"] == true {
            kept.insert("mainLoopOnly".to_owned(), json!(true));
        }
        if kept.is_empty() {
            return Ok(());
        }
        self.connection.lock().unwrap().execute(
            "UPDATE runs SET usage = ?1 WHERE id = ?2",
            params![Value::Object(kept).to_string(), run_id],
        )?;
        Ok(())
    }

    pub(crate) fn complete_provider_run(
        &self,
        run_id: &str,
        session_id: Option<&str>,
        output: &str,
        delivery_backend: &str,
    ) -> rusqlite::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let thread_id: Option<String> = transaction
            .query_row(
                "SELECT thread_id FROM runs WHERE id = ?1 AND status NOT IN ('completed', 'cancelled', 'failed')",
                [run_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(thread_id) = thread_id else {
            transaction.commit()?;
            return Ok(false);
        };
        transaction.execute(
            "UPDATE runs SET status = 'completed', session_id = COALESCE(?1, session_id), output_text = ?2
             WHERE id = ?3 AND status NOT IN ('completed', 'cancelled', 'failed')",
            params![session_id, output, run_id],
        )?;
        agents::release_session_lease_tx(&transaction, run_id)?;
        let mut feed = workflow::close_run_questions(&transaction, run_id)?;
        let parent: Option<String> = transaction.query_row(
            "SELECT parent_thread_id FROM threads WHERE id = ?1",
            [&thread_id],
            |row| row.get(0),
        )?;
        // A thread with background work left is not finished; closing its session reports it.
        if let Some(parent) = parent
            && !sessions::has_running_tasks(&transaction, &thread_id)?
        {
            delivery::enqueue(&transaction, &parent, "child_completed", &thread_id, delivery_backend)?;
        }
        let event = events::append(
            &transaction,
            "run_status_changed",
            &thread_id,
            run_id,
            json!({
                "status": "completed",
                "sessionId": session_id,
                "output": output,
            }),
        )?;
        feed.push(event);
        self.commit_with_events(transaction, feed)?;
        Ok(true)
    }

    pub(crate) fn fail_provider_run(
        &self,
        run_id: &str,
        kind: &str,
        message: &str,
    ) -> rusqlite::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let thread_id: Option<String> = transaction
            .query_row(
                "SELECT thread_id FROM runs WHERE id = ?1 AND status NOT IN ('completed', 'cancelled', 'failed')",
                [run_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(thread_id) = thread_id else {
            transaction.commit()?;
            return Ok(false);
        };
        transaction.execute(
            "UPDATE runs SET status = 'failed', error_message = ?1
             WHERE id = ?2 AND status NOT IN ('completed', 'cancelled', 'failed')",
            params![message, run_id],
        )?;
        agents::release_session_lease_tx(&transaction, run_id)?;
        let mut feed = workflow::close_run_questions(&transaction, run_id)?;
        let event = events::append(
            &transaction,
            "run_status_changed",
            &thread_id,
            run_id,
            json!({
                "status": "failed",
                "failureKind": kind,
                "error": message,
            }),
        )?;
        feed.push(event);
        self.commit_with_events(transaction, feed)?;
        Ok(true)
    }

    pub(crate) fn thread_agent(&self, thread: &str) -> rusqlite::Result<Option<String>> {
        Ok(self
            .connection
            .lock()
            .unwrap()
            .query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |row| row.get::<_, Option<String>>(0))
            .optional()?
            .flatten())
    }

    pub(crate) fn bind_thread_agent(&self, thread: &str, agent: &str) -> Result<(), crate::a2a::manager::A2aError> {
        use crate::a2a::manager::A2aError;
        self.with_transaction(|tx| {
            let project: String = tx
                .query_row("SELECT project_id FROM agents WHERE id = ?1 AND status != 'archived'", [agent], |r| r.get(0))
                .optional()?
                .ok_or_else(|| A2aError::Invalid("unknown_or_archived_agent"))?;
            let changed = tx.execute(
                "UPDATE threads SET agent_id = ?2, project_id = COALESCE(project_id, ?3)
                  WHERE id = ?1 AND (agent_id IS NULL OR agent_id = ?2)",
                rusqlite::params![thread, agent, project],
            )?;
            if changed == 0 {
                return Err(A2aError::Invalid("thread_unknown_or_taken"));
            }
            Ok::<_, A2aError>(((), Vec::new()))
        })
    }

    pub(crate) fn is_run_cancelled(&self, run_id: &str) -> rusqlite::Result<bool> {
        self.connection.lock().unwrap().query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1 AND status = 'cancelled')",
            [run_id],
            |row| row.get(0),
        )
    }

    /// Takes back a start its caller got no answer to. The run it made is named, to be
    /// stopped; where none was made yet, the operation is used up so that none ever is.
    pub(crate) fn withdraw_start(&self, thread_id: &str, operation_id: &str) -> workflow::Result<Option<String>> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<(String, String, String)> = transaction
            .query_row(
                "SELECT action, scope, subject_id FROM workflow_operations WHERE operation_id = ?1",
                [operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let run = match existing {
            Some((action, scope, run)) if action == "start_run" && scope == thread_id => Some(run),
            Some((action, scope, _)) if action == "withdraw_start" && scope == thread_id => None,
            Some(_) => return Err(workflow::Error::Conflict),
            None => {
                let known: bool = transaction.query_row(
                    "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)",
                    [thread_id],
                    |row| row.get(0),
                )?;
                if !known {
                    return Err(workflow::Error::NotFound);
                }
                transaction.execute(
                    "INSERT INTO workflow_operations (operation_id, action, scope, subject_id)
                     VALUES (?1, 'withdraw_start', ?2, '')",
                    [operation_id, thread_id],
                )?;
                None
            }
        };
        transaction.commit()?;
        Ok(run)
    }

    pub(crate) fn cancel_run(&self, run_id: &str) -> workflow::Result<RunState> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut state = transaction
            .query_row(
                "SELECT id, thread_id, status, provider_id, session_id, permission_mode, error_message, output_text, project_id, agent_id
                 FROM runs WHERE id = ?1",
                [run_id],
                read_full_run_state,
            )
            .optional()?
            .ok_or(workflow::Error::NotFound)?;

        if state.status == "cancelled" {
            agents::release_session_lease_tx(&transaction, run_id)?;
            transaction.commit()?;
            return Ok(state);
        }
        if state.status == "completed" || state.status == "failed" {
            return Err(workflow::Error::Conflict);
        }

        let feed = mark_run_cancelled(&transaction, run_id, &state.run.thread_id)?;
        state.status = "cancelled".to_owned();
        self.commit_with_events(transaction, feed)?;
        Ok(state)
    }

    /// Cancels a run that is not over, together with what `also` changes; `false` where it
    /// was over, and then nothing changes. A failure of `also` undoes its own changes only.
    pub(crate) fn cancel_live_run<E: std::fmt::Debug>(
        &self,
        run_id: &str,
        also: impl FnOnce(&Transaction<'_>) -> Result<Vec<DurableEvent>, E>,
    ) -> workflow::Result<bool> {
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (thread_id, status): (String, String) = transaction
            .query_row("SELECT thread_id, status FROM runs WHERE id = ?1", [run_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?
            .ok_or(workflow::Error::NotFound)?;
        if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
            return Ok(false);
        }
        transaction.execute_batch("SAVEPOINT also")?;
        let mut events = match also(&transaction) {
            Ok(events) => events,
            Err(error) => {
                eprintln!("Could not cancel what a stopped run was doing: {error:?}");
                transaction.execute_batch("ROLLBACK TO also")?;
                Vec::new()
            }
        };
        transaction.execute_batch("RELEASE also")?;
        events.extend(mark_run_cancelled(&transaction, run_id, &thread_id)?);
        self.commit_with_events(transaction, events)?;
        Ok(true)
    }

    /// Reconciles Provider Runs (`provider_id IS NOT NULL`) left in `queued` or `running`
    /// when a previous Core instance exited abnormally, before HTTP serving begins.
    /// Existing 7-stage synthetic fixture runs (`provider_id IS NULL`) are untouched.
    pub(crate) fn reconcile_orphan_provider_runs(&self) -> rusqlite::Result<usize> {
        const REASON: &str = "core_restarted_before_completion";
        let mut connection = self.connection.lock().unwrap();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let orphans: Vec<(String, String, String, String)> = {
            let mut stmt = transaction.prepare(
                "SELECT id, thread_id, provider_id, status
                 FROM runs
                 WHERE provider_id IS NOT NULL AND status IN ('queued', 'running')
                 ORDER BY id",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };

        for (run_id, thread_id, provider_id, previous_status) in &orphans {
            transaction.execute(
                "UPDATE runs SET status = 'failed', error_message = ?1
                 WHERE id = ?2 AND provider_id IS NOT NULL AND status IN ('queued', 'running')",
                params![REASON, run_id],
            )?;
            agents::release_session_lease_tx(&transaction, run_id)?;
            workflow::close_run_questions(&transaction, run_id)?;
            events::append(
                &transaction,
                "run_failed",
                thread_id,
                run_id,
                json!({
                    "status": "failed",
                    "previousStatus": previous_status,
                    "providerId": provider_id,
                    "failureKind": REASON,
                    "error": REASON,
                }),
            )?;
        }

        agents::release_terminal_session_leases_tx(&transaction)?;

        if !orphans.is_empty() {
            events::prune(&transaction, self.retention)?;
        }
        transaction.commit()?;
        Ok(orphans.len())
    }
}

pub(crate) fn read_run_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunState> {
    Ok(RunState {
        run: Run {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            project_id: None,
            agent_id: None,
            provider_id: None,
            session_id: None,
            permission_mode: None,
            error_message: None,
            output_text: None,
            context_usage: None,
            usage: None,
            events: Vec::new(),
        },
        status: row.get(2)?,
    })
}

fn mark_run_cancelled(
    transaction: &Transaction<'_>,
    run_id: &str,
    thread_id: &str,
) -> workflow::Result<Vec<DurableEvent>> {
    transaction.execute("UPDATE runs SET status = 'cancelled' WHERE id = ?1", [run_id])?;
    agents::release_session_lease_tx(transaction, run_id)?;
    let mut feed = workflow::close_run_questions(transaction, run_id)?;
    feed.push(events::append(
        transaction,
        "run_status_changed",
        thread_id,
        run_id,
        json!({ "status": "cancelled" }),
    )?);
    Ok(feed)
}

fn read_full_run_state(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunState> {
    Ok(RunState {
        run: Run {
            id: row.get(0)?,
            thread_id: row.get(1)?,
            project_id: row.get(8)?,
            agent_id: row.get(9)?,
            provider_id: row.get(3)?,
            session_id: row.get(4)?,
            permission_mode: row.get(5)?,
            error_message: row.get(6)?,
            output_text: row.get(7)?,
            context_usage: None,
            usage: None,
            events: Vec::new(),
        },
        status: row.get(2)?,
    })
}

pub(crate) fn read_run(connection: &Connection, id: &str) -> rusqlite::Result<ThreadRun> {
    connection.query_row(
        "SELECT threads.id, runs.id, runs.thread_id, threads.parent_thread_id,
                runs.status, runs.provider_id, runs.session_id, runs.permission_mode,
                runs.error_message, runs.output_text,
                threads.project_id, threads.agent_id, runs.project_id, runs.agent_id,
                runs.context_usage, runs.usage
        FROM runs JOIN threads ON threads.id = runs.thread_id
        WHERE runs.id = ?1",
        [id],
        |row| {
            let status: String = row.get(4)?;
            let provider_id: Option<String> = row.get(5)?;
            let expose_status = provider_id.is_some().then_some(status);
            Ok(ThreadRun {
                thread: Thread {
                    id: row.get(0)?,
                    parent_thread_id: row.get(3)?,
                    project_id: row.get(10)?,
                    agent_id: row.get(11)?,
                },
                run: Run {
                    id: row.get(1)?,
                    thread_id: row.get(2)?,
                    project_id: row.get(12)?,
                    agent_id: row.get(13)?,
                    provider_id,
                    session_id: row.get(6)?,
                    permission_mode: row.get(7)?,
                    error_message: row.get(8)?,
                    output_text: row.get(9)?,
                    context_usage: row
                        .get::<_, Option<String>>(14)?
                        .and_then(|text| serde_json::from_str(&text).ok()),
                    usage: row
                        .get::<_, Option<String>>(15)?
                        .and_then(|text| serde_json::from_str(&text).ok()),
                    events: Vec::new(),
                },
                status: expose_status,
            })
        },
    )
}
