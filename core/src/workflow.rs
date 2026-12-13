use crate::delivery::{self, Backend, Backends, Intent, Lookup, SendResult};
use crate::events;
use crate::profiles::{self, ProfileError, ResolveRunInput};
use crate::provider::ProviderRegistry;
use crate::runs::{self, RunState, Runs, ThreadRun};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;

const MAX_CHILDREN: i64 = 4;
const MAX_DEPTH: i64 = 2;
const MAX_SEND_ATTEMPTS: i64 = 4;

pub(crate) enum Error {
    NotFound,
    Conflict,
    Database,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Question {
    external_id: String,
    thread_id: String,
    question: String,
    answer: Option<String>,
    revision: i64,
    status: String,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let has_parent: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('threads') WHERE name = 'parent_thread_id')",
        [],
        |row| row.get(0),
    )?;
    if !has_parent {
        tx.execute(
            "ALTER TABLE threads ADD COLUMN parent_thread_id TEXT REFERENCES threads(id)",
            [],
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS threads_by_parent ON threads (parent_thread_id);
        CREATE TABLE IF NOT EXISTS local_inbox (
            external_id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL REFERENCES threads(id),
            question TEXT NOT NULL,
            answer TEXT,
            revision INTEGER NOT NULL DEFAULT 1,
            status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'answered'))
        );
        CREATE INDEX IF NOT EXISTS inbox_by_thread ON local_inbox (thread_id, external_id);
        CREATE TABLE IF NOT EXISTS workflow_operations (
            operation_id TEXT PRIMARY KEY NOT NULL,
            action TEXT NOT NULL,
            scope TEXT NOT NULL REFERENCES threads(id),
            subject_id TEXT NOT NULL
        );",
    )
}

impl Runs {
    pub(crate) fn spawn_child_with_options(
        &self,
        providers: &ProviderRegistry,
        parent: &str,
        operation_id: &str,
        role_id: Option<&str>,
        profile_id: Option<&str>,
    ) -> profiles::Result<(bool, ThreadRun)> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parent_run = thread_run(&tx, parent).map_err(|err| match err {
            Error::NotFound => ProfileError::NotFound(
                "thread_not_found",
                format!("Parent thread '{parent}' was not found."),
            ),
            Error::Conflict => ProfileError::Conflict("conflict", "Conflict.".to_owned()),
            Error::Database => ProfileError::Database,
        })?;
        if let Some(id) = operation(&tx, operation_id, "spawn", parent).map_err(|err| match err {
            Error::Conflict => ProfileError::Conflict(
                "operation_conflict",
                format!("Operation '{operation_id}' was already used."),
            ),
            Error::NotFound => ProfileError::NotFound("not_found", "Not found.".to_owned()),
            Error::Database => ProfileError::Database,
        })? {
            return Ok((false, runs::read_run(&tx, &id)?));
        }
        let (depth, children): (i64, i64) = tx.query_row(
            "WITH RECURSIVE ancestors(id, parent_thread_id) AS (
                SELECT id, parent_thread_id FROM threads WHERE id = ?1
                UNION ALL
                SELECT threads.id, threads.parent_thread_id
                FROM threads JOIN ancestors ON threads.id = ancestors.parent_thread_id
             )
             SELECT (SELECT COUNT(*) - 1 FROM ancestors),
                    (SELECT COUNT(*) FROM threads WHERE parent_thread_id = ?1)",
            [parent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (parent_max_children, parent_max_depth) =
            profiles::read_thread_latest_limits(&tx, parent)?;

        let has_policy = role_id.is_some()
            || profile_id.is_some()
            || parent_max_children.is_some()
            || parent_max_depth.is_some();

        if parent_run.status == "completed" {
            return Err(ProfileError::Conflict(
                "parent_completed",
                "Cannot spawn child under a completed parent run.".to_owned(),
            ));
        }
        if !has_policy && (depth >= MAX_DEPTH || children >= MAX_CHILDREN) {
            return Err(ProfileError::Conflict(
                "spawn_limit_conflict",
                "Spawn depth or child count limit reached.".to_owned(),
            ));
        }

        let child: String = tx.query_row(
            "INSERT INTO threads (id, parent_thread_id)
             VALUES ('child-' || lower(hex(randomblob(16))), ?1) RETURNING id",
            [parent],
            |row| row.get(0),
        )?;
        let id = format!("{child}-run");

        if has_policy {
            let effective_max_depth =
                profiles::min_opt(Some(MAX_DEPTH), parent_max_depth).unwrap_or(MAX_DEPTH);
            let effective_max_children =
                profiles::min_opt(Some(MAX_CHILDREN), parent_max_children).unwrap_or(MAX_CHILDREN);
            if depth >= effective_max_depth || children >= effective_max_children {
                return Err(ProfileError::Forbidden(
                    "limit_exceeded",
                    "Child spawn exceeds maxChildren or maxSpawnDepth.".to_owned(),
                ));
            }
        }

        if role_id.is_some() || profile_id.is_some() {
            let resolve_input = ResolveRunInput {
                thread_id: &child,
                project_id: None,
                agent_id: None,
                memory_refs: &[],
                provider_id: None,
                role_id,
                profile_id,
                permission_mode: None,
                resume_session_id: None,
                spawn_source: Some("child_spawn"),
            };
            let resolved = profiles::resolve_execution_tx(&tx, providers, &resolve_input)?;
            tx.execute("INSERT INTO runs (id, thread_id) VALUES (?1, ?2)", params![id, child])?;
            profiles::insert_run_snapshot_tx(&tx, &id, &child, &resolved)?;
        } else {
            tx.execute("INSERT INTO runs (id, thread_id) VALUES (?1, ?2)", params![id, child])?;
        }

        remember(&tx, operation_id, "spawn", parent, &id)?;
        let result = runs::read_run(&tx, &id)?;
        let event = events::append(
            &tx,
            "thread_run_created",
            &child,
            &id,
            json!({ "status": "queued", "parentThreadId": parent }),
        )?;
        self.commit_with_event(tx, event)?;
        Ok((true, result))
    }

    pub(crate) fn complete_child(
        &self,
        parent: &str,
        run_id: &str,
        operation_id: &str,
        backend: &str,
    ) -> Result<RunState> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut child = tx.query_row(
            "SELECT runs.id, thread_id, status FROM runs JOIN threads ON threads.id = thread_id
             WHERE runs.id = ?1 AND parent_thread_id = ?2",
            params![run_id, parent],
            runs::read_run_state,
        ).optional()?.ok_or(Error::NotFound)?;
        let replay = operation(&tx, operation_id, "complete", parent)?;
        if replay.as_deref().is_some_and(|id| id != run_id) {
            return Err(Error::Conflict);
        }
        if replay.is_none() {
            remember(&tx, operation_id, "complete", parent, run_id)?;
        }
        if child.status == "completed" {
            tx.commit()?;
            return Ok(child);
        }
        if child.status != "finalizing" || has_unfinished_children(&tx, &child.run.thread_id)? {
            return Err(Error::Conflict);
        }
        tx.execute("UPDATE runs SET status = 'completed' WHERE id = ?1", [run_id])?;
        let intent = delivery::enqueue(&tx, parent, "child_completed", &child.run.thread_id, backend)?;
        let event = events::append(
            &tx, "run_status_changed", &child.run.thread_id, run_id,
            json!({ "status": "completed", "parentThreadId": parent, "deliveryId": intent }),
        )?;
        self.commit_with_event(tx, event)?;
        child.status = "completed".into();
        Ok(child)
    }

    pub(crate) fn ask(
        &self,
        thread: &str,
        operation_id: &str,
        text: &str,
    ) -> Result<(bool, Question)> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let run = thread_run(&tx, thread)?;
        if let Some(id) = operation(&tx, operation_id, "ask", thread)? {
            let existing = question(&tx, thread, &id)?;
            if existing.question != text {
                return Err(Error::Conflict);
            }
            return Ok((false, existing));
        }
        let id: String = tx.query_row(
            "INSERT INTO local_inbox (external_id, thread_id, question)
             VALUES ('local-' || lower(hex(randomblob(16))), ?1, ?2) RETURNING external_id",
            params![thread, text],
            |row| row.get(0),
        )?;
        remember(&tx, operation_id, "ask", thread, &id)?;
        let item = question(&tx, thread, &id)?;
        let event = events::append(
            &tx, "inbox_question_created", thread, &run.run.id,
            json!({
                "externalId": id,
                "question": item.question,
                "revision": item.revision,
                "status": item.status,
            }),
        )?;
        self.commit_with_event(tx, event)?;
        Ok((true, item))
    }

    pub(crate) fn answer(
        &self,
        thread: &str,
        id: &str,
        operation_id: &str,
        expected_revision: i64,
        answer: &str,
        backend: &str,
    ) -> Result<Question> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = question(&tx, thread, id)?;
        if let Some(prior) = operation(&tx, operation_id, "answer", thread)? {
            if prior == id && current.revision - 1 == expected_revision
                && current.answer.as_deref() == Some(answer)
            {
                return Ok(current);
            }
            return Err(Error::Conflict);
        }
        let changed = tx.execute(
            "UPDATE local_inbox SET revision = revision + 1, status = 'answered', answer = ?1
             WHERE external_id = ?2 AND thread_id = ?3 AND revision = ?4 AND status = 'open'",
            params![answer, id, thread, expected_revision],
        )?;
        if changed != 1 {
            return Err(Error::Conflict);
        }
        remember(&tx, operation_id, "answer", thread, id)?;
        let accepted = question(&tx, thread, id)?;
        let run = thread_run(&tx, thread)?;
        let intent = delivery::enqueue(&tx, thread, "inbox_answered", id, backend)?;
        let event = events::append(
            &tx, "inbox_answer_accepted", thread, &run.run.id,
            json!({
                "externalId": id,
                "answer": accepted.answer,
                "revision": accepted.revision,
                "status": accepted.status,
                "deliveryId": intent,
            }),
        )?;
        self.commit_with_event(tx, event)?;
        Ok(accepted)
    }

    pub(crate) fn inbox(&self, thread: &str) -> Result<Vec<Question>> {
        let db = self.connection.lock().unwrap();
        thread_run(&db, thread)?;
        Ok(questions(&db, Some(thread))?)
    }

    pub(crate) fn deliveries(&self, thread: &str) -> Result<Vec<Intent>> {
        let db = self.connection.lock().unwrap();
        thread_run(&db, thread)?;
        Ok(delivery::for_scope(&db, Some(thread))?)
    }

    pub(crate) fn reconcile(&self, backends: &mut Backends) -> rusqlite::Result<()> {
        let unresolved = delivery::unresolved(&self.connection.lock().unwrap())?;
        for mut intent in unresolved {
            let mut db = self.connection.lock().unwrap();
            let mut backend = backends.for_intent(&intent);
            match backend.lookup(&db, &intent)? {
                Lookup::Delivered if intent.status == "unknown" => {
                    self.record_delivery(&mut db, &intent, "delivered", "receipt_confirmed")?;
                    continue;
                }
                Lookup::Retry | Lookup::Delivered => continue,
                Lookup::Unconfirmed => {}
            }
            if intent.status != "pending" || !delivery::claim(&db, intent.id)? {
                continue;
            }
            intent.attempts += 1;
            let (status, reason) = match backend.send(&db, &intent)? {
                SendResult::Delivered => ("delivered", "acknowledged"),
                SendResult::Unknown => ("unknown", "network_drop_after_write"),
                SendResult::Conflict => ("failed", "conflict"),
                SendResult::Retry(reason) if intent.attempts < MAX_SEND_ATTEMPTS => ("pending", reason),
                SendResult::Retry(reason) => ("failed", reason),
            };
            self.record_delivery(&mut db, &intent, status, reason)?;
        }
        Ok(())
    }

    fn record_delivery(
        &self,
        db: &mut Connection,
        intent: &Intent,
        status: &str,
        reason: &str,
    ) -> rusqlite::Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if delivery::record(&tx, intent, status, reason)? && status == "delivered" {
            let run_id: String = tx.query_row(
                "SELECT id FROM runs WHERE thread_id = ?1",
                [&intent.thread_id],
                |row| row.get(0),
            )?;
            let event = events::append(
                &tx, "thread_delivery_received", &intent.thread_id, &run_id,
                json!({
                    "deliveryId": intent.id,
                    "kind": intent.kind,
                    "subjectId": intent.subject_id,
                    "backend": intent.backend,
                    "status": status,
                }),
            )?;
            self.commit_with_event(tx, event)?;
        } else {
            tx.commit()?;
        }
        Ok(())
    }
}

fn has_unfinished_children(db: &Connection, thread: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs JOIN threads ON threads.id = thread_id
         WHERE parent_thread_id = ?1 AND status <> 'completed')",
        [thread],
        |row| row.get(0),
    )
}

fn thread_run(db: &Connection, thread: &str) -> Result<RunState> {
    db.query_row(
        "SELECT id, thread_id, status FROM runs WHERE thread_id = ?1",
        [thread],
        runs::read_run_state,
    ).optional()?.ok_or(Error::NotFound)
}

fn operation(db: &Connection, id: &str, action: &str, scope: &str) -> Result<Option<String>> {
    let existing: Option<(String, String, String)> = db.query_row(
        "SELECT action, scope, subject_id FROM workflow_operations WHERE operation_id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    match existing {
        Some((old_action, old_scope, subject)) if old_action == action && old_scope == scope => Ok(Some(subject)),
        Some(_) => Err(Error::Conflict),
        None => Ok(None),
    }
}

fn remember(tx: &Transaction<'_>, id: &str, action: &str, scope: &str, subject: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO workflow_operations (operation_id, action, scope, subject_id) VALUES (?1, ?2, ?3, ?4)",
        params![id, action, scope, subject],
    )?;
    Ok(())
}

const SELECT_QUESTION: &str = "SELECT external_id, thread_id, question, answer, revision, status FROM local_inbox";

fn read_question(row: &rusqlite::Row<'_>) -> rusqlite::Result<Question> {
    Ok(Question {
        external_id: row.get(0)?,
        thread_id: row.get(1)?,
        question: row.get(2)?,
        answer: row.get(3)?,
        revision: row.get(4)?,
        status: row.get(5)?,
    })
}

fn question(db: &Connection, thread: &str, id: &str) -> Result<Question> {
    db.query_row(
        &format!("{SELECT_QUESTION} WHERE thread_id = ?1 AND external_id = ?2"),
        params![thread, id],
        read_question,
    ).optional()?.ok_or(Error::NotFound)
}

pub(crate) fn questions(db: &Connection, thread: Option<&str>) -> rusqlite::Result<Vec<Question>> {
    let mut statement = match thread {
        Some(_) => db.prepare(&format!("{SELECT_QUESTION} WHERE thread_id = ?1 ORDER BY external_id"))?,
        None => db.prepare(&format!("{SELECT_QUESTION} WHERE ?1 IS NULL ORDER BY external_id"))?,
    };
    statement.query_map([thread], read_question)?.collect()
}
