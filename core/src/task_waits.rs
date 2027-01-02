//! What the Task service asks of Core (`core/docs/task-service.md`):
//!
//! * A **hold** keeps a thread's open A2A task in `INPUT_REQUIRED` while the service waits.
//! * A **wake** resumes a thread's last provider session with a text, outside the task states.
//! * **Releasing** a hold changes the task and stores the wakes in one transaction.
//!
//! The routes take the service's `coreToken` and nothing else; `retire` is the plugin's, behind
//! Core's token.

use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, A2aError, ApplyStatus, Ctx};
use crate::a2a::model::{Message, Part, Role, TaskState};
use crate::profiles::{ProfileError, ResolveRunInput};
use crate::provider::ProviderRunRequest;
use crate::runs::Runs;
use crate::thread_execution::{self, Execution};
use crate::work_places;
use crate::{AppState, a2a_service, a2a_spawn, inbox_tools, provider_http, sessions_http};
use axum::extract::rejection::JsonRejection;
use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const MAX_WAKE_TEXT: usize = 64 * 1024;
const MAX_KEY: usize = 256;
const BUSY_RETRY_MS: i64 = 2_000;
const BLOCKED_RETRY_MS: i64 = 30_000;
/// Attempts to start a wake that was refused for a reason other than the thread being busy.
const MAX_FAILURES: i64 = 5;
const INTERRUPTED_LINE: &str = "Grimoire Core restarted while you were acting on this notice. \
    Check what was already done before acting.";

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS a2a_holds (
            wait_id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL,
            task_id TEXT,
            moved INTEGER NOT NULL,
            created_ms INTEGER NOT NULL,
            released_ms INTEGER,
            answer_json TEXT
         );
         CREATE INDEX IF NOT EXISTS a2a_holds_by_task ON a2a_holds (task_id, released_ms);
         CREATE TABLE IF NOT EXISTS thread_wakes (
            thread_id TEXT NOT NULL,
            key TEXT NOT NULL,
            text TEXT NOT NULL,
            state TEXT NOT NULL CHECK (state IN
                ('registered', 'starting', 'running', 'completed', 'failed', 'invalidated', 'undeliverable')),
            reason TEXT,
            registered_ms INTEGER NOT NULL,
            started_ms INTEGER,
            ended_ms INTEGER,
            interruptions INTEGER NOT NULL DEFAULT 0,
            failures INTEGER NOT NULL DEFAULT 0,
            next_attempt_ms INTEGER NOT NULL DEFAULT 0,
            operation_id TEXT,
            resumes_task TEXT,
            PRIMARY KEY (thread_id, key)
         );
         CREATE INDEX IF NOT EXISTS thread_wakes_by_state ON thread_wakes (state);
         CREATE TABLE IF NOT EXISTS retired_threads (
            thread_id TEXT PRIMARY KEY NOT NULL,
            reason TEXT NOT NULL,
            retired_ms INTEGER NOT NULL
         );",
    )?;
    // The task whose client's limit the hold was placed under, and which the wakes it releases keep.
    for column in ["blocked_ms", "orphan_ms"] {
        let kept: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('thread_wakes') WHERE name = ?1)",
            [column],
            |r| r.get(0),
        )?;
        if !kept {
            tx.execute(&format!("ALTER TABLE thread_wakes ADD COLUMN {column} INTEGER"), [])?;
        }
    }
    let noted: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('thread_wakes') WHERE name = 'held_task')",
        [],
        |r| r.get(0),
    )?;
    if !noted {
        tx.execute("ALTER TABLE thread_wakes ADD COLUMN held_task TEXT", [])?;
    }
    for table in ["a2a_holds", "thread_wakes"] {
        let kept: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = 'limited_by')",
            [table],
            |r| r.get(0),
        )?;
        if !kept {
            tx.execute(&format!("ALTER TABLE {table} ADD COLUMN limited_by TEXT"), [])?;
        }
    }
    Ok(())
}

fn now() -> i64 {
    crate::a2a::endpoint::now_ms()
}

/// Whether a wait holds the task where it is.
pub(crate) fn held(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM a2a_holds WHERE task_id = ?1 AND released_ms IS NULL)",
        [task_id],
        |r| r.get(0),
    )
}

/// Whether the end of a turn says nothing about the task: it is held, or a notice has still to be
/// acted on. That is the notice that released it, whose own run no longer counts once it has ended,
/// or one not yet started for a thread a wait held for the task: a notice sent on its own, such as
/// the one replacing an invalidated notice or one added by a repeated release.
pub(crate) fn turn_is_waiting(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    Ok(held(tx, task_id)?
        || tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM thread_wakes w WHERE w.resumes_task = ?1 AND (
                w.state = 'registered' OR (w.state IN ('starting', 'running') AND EXISTS (
                    SELECT 1 FROM workflow_operations o JOIN runs r ON r.id = o.subject_id
                     WHERE o.operation_id = w.operation_id AND r.status IN ('queued', 'running')))))
                OR EXISTS (SELECT 1 FROM thread_wakes w JOIN a2a_holds h ON h.thread_id = w.thread_id
                     WHERE h.task_id = ?1 AND w.state = 'registered' AND w.resumes_task IS NULL)",
            [task_id],
            |r| r.get(0),
        )?)
}

/// The open managed task the thread is doing now: the one its live run is about, else the only one
/// it serves.
fn open_task_of(tx: &Transaction<'_>, thread: &str) -> Result<Option<String>, A2aError> {
    let live: Option<String> = tx
        .query_row(
            "SELECT id FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running') ORDER BY rowid DESC LIMIT 1",
            [thread],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(run) = live {
        return Ok(crate::a2a::lineage::worked_by_run(tx, &run)?.map(|task| task.task_id));
    }
    let agent: Option<Option<String>> =
        tx.query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |r| r.get(0)).optional()?;
    let Some(agent) = agent.flatten() else { return Ok(None) };
    Ok(match crate::a2a::lineage::open_tasks(tx, Some(thread), &agent)?.as_slice() {
        [task] => Some(task.clone()),
        _ => None,
    })
}

pub(crate) fn task_of_thread(runs: &Runs, thread: &str) -> rusqlite::Result<Option<String>> {
    runs.with_transaction(|tx| {
        let found = open_task_of(tx, thread).map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })
}

fn exists(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1)", [thread], |r| r.get(0))
}

/// Why nothing may be delivered to the thread any more: deleted, archived, or its agent is.
fn retired(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Option<String>> {
    let told: Option<String> = tx
        .query_row("SELECT reason FROM retired_threads WHERE thread_id = ?1", [thread], |r| r.get(0))
        .optional()?;
    if told.is_some() {
        return Ok(told.map(|reason| format!("thread_{reason}")));
    }
    let archived: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM threads t JOIN agents a ON a.id = t.agent_id
          WHERE t.id = ?1 AND a.status = 'archived')",
        [thread],
        |r| r.get(0),
    )?;
    Ok(archived.then(|| "thread_archived".to_owned()))
}

// ---- Errors ---------------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Refused {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn refused(status: StatusCode, code: &'static str, message: &str) -> Refused {
    Refused { status, code, message: message.to_owned() }
}

fn invalid(message: &str) -> Refused {
    refused(StatusCode::BAD_REQUEST, "invalid_request", message)
}

fn thread_not_found() -> Refused {
    refused(StatusCode::NOT_FOUND, "thread_not_found", "No such thread, or it was deleted or archived.")
}

impl From<rusqlite::Error> for Refused {
    fn from(_: rusqlite::Error) -> Self {
        refused(StatusCode::INTERNAL_SERVER_ERROR, "database", "The database could not be used.")
    }
}

impl From<A2aError> for Refused {
    fn from(error: A2aError) -> Self {
        match error {
            A2aError::ThreadBusy => refused(StatusCode::CONFLICT, "thread_busy", "The thread works on another task."),
            A2aError::Database(error) => error.into(),
            _ => refused(StatusCode::CONFLICT, "task_refused", "The task cannot be changed now."),
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": { "code": self.code, "message": self.message } }))).into_response()
    }
}

async fn run<T: Send + 'static>(call: impl FnOnce() -> Result<T, Refused> + Send + 'static) -> Result<T, Refused> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Core could not finish the request."))?
}

fn safe_wait_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

// ---- Routes ---------------------------------------------------------------------------------

/// The service's routes. Core's token does not open them, and `coreToken` opens nothing else.
pub(crate) fn routes(state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/holds", get(list_holds))
        .route("/a2a/threads/{id}/holds/{wait}", put(place_hold))
        .route("/a2a/threads/{id}/holds/{wait}/release", post(release_hold))
        .route("/a2a/threads/{id}/wakes", post(register_wake))
        .route("/a2a/threads/{id}/wakes/{key}", get(read_wake))
        .route("/a2a/threads/{id}/wakes/{key}/invalidate", post(invalidate_wake))
        .route("/a2a/threads/{id}/notify-targets", get(notify_targets))
        .merge(crate::attempts::routes())
        .merge(crate::worktrees::routes())
        .route_layer(middleware::from_fn_with_state(state, authenticate))
}

async fn authenticate(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let Some(config) = state.task_service.config() else {
        return refused(StatusCode::NOT_FOUND, "task_service_off", "No Task service is set up.").into_response();
    };
    if !crate::has_token(request.headers(), &config.core_token) {
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")]).into_response();
    }
    next.run(request).await
}

// ---- Holds ----------------------------------------------------------------------------------

async fn place_hold(
    State(state): State<Arc<AppState>>,
    Path((thread, wait)): Path<(String, String)>,
) -> Result<Json<Value>, Refused> {
    run(move || hold(&state, &thread, &wait).map(Json)).await
}

fn binding_of(state: &AppState, thread: &str) -> rusqlite::Result<Option<work_places::Binding>> {
    state.runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((work_places::binding(tx, thread)?, Vec::new())))
}

/// The settings a wake of the thread would run with, where there are any.
fn settings_of(
    state: &AppState, thread: &str, bound: Option<&work_places::Binding>,
) -> rusqlite::Result<Option<Result<Execution, &'static str>>> {
    // A thread that worked in a place is woken as the attempt there ran, whatever else it has. With no
    // such execution there is nothing to wake it with: the caller does not look elsewhere.
    if let Some(bound) = bound {
        return Ok(crate::attempts::execution(state, &bound.task_id)?.map(Ok));
    }
    let Some(agent) = state.runs.thread_agent(thread)? else {
        return state.launch_secrets.recall(&state.runs, thread);
    };
    // A thread Core made for a delegated task has had no turn of the plugin's: it runs with what
    // that task's wakes run with.
    let task: Option<String> = state.runs.with_transaction(|tx| {
        let found = tx
            .query_row(
                "SELECT d.task_id FROM wake_dispatches d
                   JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                   JOIN runs r ON r.id = o.subject_id
                  WHERE r.thread_id = ?1 AND d.agent_id = ?2 ORDER BY r.rowid DESC LIMIT 1",
                [thread, agent.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })?;
    a2a_service::recall_for(state, thread, &agent, task.as_deref().unwrap_or_default())
}

/// What a wake of a thread with no settings of its own would run with: its agent's profile, and the
/// provider it last ran on where it has run.
fn profile_of(state: &AppState, thread: &str) -> rusqlite::Result<Option<(String, String)>> {
    let Some(agent) = state.runs.thread_agent(thread)? else { return Ok(None) };
    state.runs.with_transaction(|tx| {
        let mode = a2a_service::wake_mode(tx, &agent)?;
        let provider: Option<String> = tx
            .query_row(
                "SELECT COALESCE(
                    (SELECT provider_id FROM runs WHERE thread_id = ?1 AND provider_id IS NOT NULL
                      ORDER BY rowid DESC LIMIT 1),
                    (SELECT p.provider_id FROM agents a LEFT JOIN roles r ON r.id = a.role_id
                       JOIN profiles p ON p.id = COALESCE(a.profile_id, r.default_profile_id)
                      WHERE a.id = ?2))",
                [thread, agent.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        Ok::<_, rusqlite::Error>((provider.zip(mode), Vec::new()))
    })
}

/// A wake runs unattended, so `full_access` needs the same consent a task's wake needs.
fn full_access_refused(state: &AppState, mode: &str) -> rusqlite::Result<bool> {
    Ok(mode == "full_access" && !a2a_service::managed(&state.runs)?.allow_full_access)
}

pub(crate) fn hold(state: &AppState, thread: &str, wait: &str) -> Result<Value, Refused> {
    if !safe_wait_id(wait) {
        return Err(invalid("The wait id is not usable."));
    }
    let known = state.runs.with_transaction(|tx| {
        Ok::<_, rusqlite::Error>((exists(tx, thread)? && retired(tx, thread)?.is_none(), Vec::new()))
    })?;
    if !known {
        return Err(thread_not_found());
    }
    let bound = binding_of(state, thread)?;
    let mode = match settings_of(state, thread, bound.as_ref())? {
        Some(Ok(kept)) => Some(kept.permission_mode),
        // Kept, but needing secrets Core does not hold now: the wake waits for them.
        Some(Err(_)) => None,
        None if bound.is_some() => {
            return Err(refused(
                StatusCode::CONFLICT,
                "thread_not_resumable",
                "Core has no settings to resume this thread with.",
            ));
        }
        None => match profile_of(state, thread)? {
            Some((_, mode)) => Some(mode),
            None => {
                return Err(refused(
                    StatusCode::CONFLICT,
                    "thread_not_resumable",
                    "Core has no settings to resume this thread with.",
                ));
            }
        },
    };
    if let Some(mode) = mode
        && full_access_refused(state, &mode)?
        && !crate::a2a_serve::secretary::running_exempt(state, thread)?
    {
        return Err(refused(
            StatusCode::CONFLICT,
            "thread_not_resumable",
            "This thread runs with full access, and unattended full access is not allowed in Core's settings.",
        ));
    }
    state.runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now(), &crate::a2a::decider::PolicyDecider);
        let answer = |task: Option<String>| json!({ "waitId": wait, "threadId": thread, "a2aTaskId": task });
        let known: Option<(String, Option<String>, Option<i64>)> = tx
            .query_row(
                "SELECT thread_id, task_id, released_ms FROM a2a_holds WHERE wait_id = ?1",
                [wait],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((of, task, released)) = known {
            if of != thread {
                return Err(refused(StatusCode::CONFLICT, "hold_conflict", "The wait holds another thread."));
            }
            if released.is_some() {
                return Err(refused(StatusCode::CONFLICT, "hold_released", "This wait was already released."));
            }
            return Ok((answer(task), Vec::new()));
        }
        if retired(tx, thread)?.is_some() {
            return Err(thread_not_found());
        }
        // A second wait on a thread already held holds the same task.
        let earlier: Option<(String, bool)> = tx
            .query_row(
                "SELECT task_id, moved FROM a2a_holds
                  WHERE thread_id = ?1 AND released_ms IS NULL AND task_id IS NOT NULL
                  ORDER BY moved DESC LIMIT 1",
                [thread],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (task, mut moved) = match earlier {
            Some((task, moved)) => (Some(task), moved),
            None => (open_task_of(tx, thread)?, false),
        };
        if let Some(task_id) = &task
            && manager::read_task(tx, task_id)?.state == TaskState::Submitted
        {
            change(tx, &mut ctx, task_id, TaskState::Working, None, "scheduler")?;
        }
        tx.execute(
            "INSERT INTO a2a_holds (wait_id, thread_id, task_id, moved, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![wait, thread, task, moved, ctx.now],
        )?;
        if let Some(task_id) = &task {
            // Recorded first, so that the requester is not told that input is wanted.
            if manager::read_task(tx, task_id)?.state == TaskState::Working {
                change(tx, &mut ctx, task_id, TaskState::InputRequired, None, "scheduler")?;
                moved = true;
            }
            tx.execute("UPDATE a2a_holds SET moved = ?2 WHERE wait_id = ?1", params![wait, moved])?;
            drop_stall_resumes(tx, task_id, ctx.now)?;
        }
        let open = crate::a2a_serve::limit::open_sent(tx, thread)?.into_iter().next();
        tx.execute(
            "UPDATE a2a_holds SET limited_by = COALESCE(
                (SELECT s.task_id FROM served_turns s JOIN runs r ON r.id = s.run_id
                  WHERE r.thread_id = ?2 AND r.status IN ('queued', 'running') ORDER BY r.rowid DESC LIMIT 1), ?3)
              WHERE wait_id = ?1",
            params![wait, thread, open],
        )?;
        Ok((answer(task), ctx.feed))
    })
}

/// One change of the task's state made by Core, keeping what the task last said unless there is
/// something new.
fn change(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str, to: TaskState, message: Option<Message>, source: &str,
) -> Result<(), Refused> {
    let message = match message {
        Some(message) => Some(message),
        None => a2a_service::task_message(tx, task_id)?,
    };
    manager::apply_status(
        tx,
        ctx,
        ApplyStatus { task_id, to, message, source, event_id: None, failure_reason: None },
    )?;
    Ok(())
}

/// A resume of a stalled turn that was already decided no longer applies to a held task.
fn drop_stall_resumes(tx: &Transaction<'_>, task_id: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE wake_dispatches SET status = 'cancelled', last_error = 'held', finished_ms = ?2
          WHERE task_id = ?1 AND status = 'created' AND action_id IN
            (SELECT action_id FROM scheduler_actions WHERE task_id = ?1 AND purpose = 'stall_resume')",
        params![task_id, now],
    )?;
    tx.execute(
        "UPDATE scheduler_actions SET status = 'abandoned', abandon_reason = 'held', finished_ms = ?2,
                claim_token = NULL, lease_until_ms = NULL
          WHERE task_id = ?1 AND purpose = 'stall_resume' AND status IN ('pending', 'executing')",
        params![task_id, now],
    )?;
    Ok(())
}

async fn list_holds(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Refused> {
    run(move || {
        let holds = state.runs.with_transaction(|tx| {
            let holds = tx
                .prepare(
                    "SELECT wait_id, thread_id, task_id, strftime('%Y-%m-%dT%H:%M:%fZ', created_ms / 1000.0, 'unixepoch')
                       FROM a2a_holds WHERE released_ms IS NULL ORDER BY rowid",
                )?
                .query_map([], |r| {
                    Ok(json!({
                        "waitId": r.get::<_, String>(0)?,
                        "threadId": r.get::<_, String>(1)?,
                        "a2aTaskId": r.get::<_, Option<String>>(2)?,
                        "createdAt": r.get::<_, String>(3)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, rusqlite::Error>((holds, Vec::new()))
        })?;
        Ok(Json(json!({ "holds": holds })))
    })
    .await
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Action {
    Resume,
    Complete,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Release {
    action: Action,
    completion_text: Option<String>,
    #[serde(default)]
    wakes: Vec<WakeOf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WakeOf {
    thread_id: String,
    idempotency_key: String,
    text: String,
}

async fn release_hold(
    State(state): State<Arc<AppState>>,
    Path((thread, wait)): Path<(String, String)>,
    body: Result<Json<Release>, JsonRejection>,
) -> Result<Json<Value>, Refused> {
    let Json(body) = body.map_err(|_| invalid("The release is not readable."))?;
    run(move || release(&state, &thread, &wait, body).map(Json)).await
}

/// Releases the hold, changes the task and stores every wake, or does none of it.
pub(crate) fn release(state: &AppState, thread: &str, wait: &str, body: Release) -> Result<Value, Refused> {
    if !safe_wait_id(wait) {
        return Err(invalid("The wait id is not usable."));
    }
    let completion = body.completion_text.as_deref().filter(|text| !text.is_empty()).unwrap_or("approved");
    if completion.len() > MAX_WAKE_TEXT {
        return Err(invalid("completionText is too long."));
    }
    for wake in &body.wakes {
        check_wake(state, &wake.idempotency_key, &wake.text)?;
    }
    state.runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now(), &crate::a2a::decider::PolicyDecider);
        let known: Option<(String, Option<String>, bool, Option<String>)> = tx
            .query_row(
                "SELECT thread_id, task_id, moved, answer_json FROM a2a_holds WHERE wait_id = ?1",
                [wait],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (task, moved) = match known {
            Some((of, ..)) if of != thread => {
                return Err(refused(StatusCode::CONFLICT, "hold_conflict", "The wait holds another thread."));
            }
            Some((.., Some(answer))) => {
                let answer = serde_json::from_str(&answer).map_err(|_| Refused::from(rusqlite::Error::InvalidQuery))?;
                return Ok((answer, Vec::new()));
            }
            Some((_, task, moved, None)) => (task, moved),
            // Never placed, as far as Core knows: released all the same, so that a service whose
            // request was lost can finish, and a late `PUT` of it holds nothing.
            None => {
                tx.execute(
                    "INSERT INTO a2a_holds (wait_id, thread_id, moved, created_ms) VALUES (?1, ?2, 0, ?3)",
                    params![wait, thread, ctx.now],
                )?;
                (None, false)
            }
        };
        tx.execute("UPDATE a2a_holds SET released_ms = ?2 WHERE wait_id = ?1", params![wait, ctx.now])?;
        for wake in &body.wakes {
            // A release is never refused for a thread that is gone: the service has to finish it.
            store_wake(tx, &wake.thread_id, &wake.idempotency_key, &wake.text, ctx.now)?;
            // The task the hold was on, where it was on one.
            tx.execute(
                "UPDATE thread_wakes SET held_task = (SELECT task_id FROM a2a_holds WHERE wait_id = ?3)
                  WHERE thread_id = ?1 AND key = ?2 AND state = 'registered' AND held_task IS NULL",
                params![wake.thread_id, wake.idempotency_key, wait],
            )?;
            // Every turn the release wakes keeps the limit of what was held.
            tx.execute(
                "UPDATE thread_wakes SET limited_by = COALESCE(
                    (SELECT limited_by FROM a2a_holds WHERE wait_id = ?3), limited_by,
                    (SELECT task_id FROM a2a_holds WHERE wait_id = ?3))
                  WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
                params![wake.thread_id, wake.idempotency_key, wait],
            )?;
        }
        if let Some(task_id) = &task {
            let state_now = manager::read_task(tx, task_id)?.state;
            match body.action {
                // Another wait on the task keeps it where it is; the last release decides.
                Action::Complete if !state_now.is_terminal() && !held(tx, task_id)? => {
                    ctx.releasing_hold = true;
                    if state_now != TaskState::Working {
                        change(tx, &mut ctx, task_id, TaskState::Working, None, "system")?;
                    }
                    let said = Message {
                        message_id: stable_id("hold", &[wait, "completion"]),
                        context_id: None,
                        task_id: Some(task_id.clone()),
                        role: Role::Agent,
                        parts: vec![Part::text(completion)],
                        metadata: Some(json!({ "grimoire.writtenBy": "system" })),
                        extensions: Vec::new(),
                        reference_task_ids: Vec::new(),
                    };
                    change(tx, &mut ctx, task_id, TaskState::Completed, Some(said), "system")?;
                }
                // Only what the hold moved goes back, and only when no other wait holds it.
                Action::Resume if moved && state_now == TaskState::InputRequired && !held(tx, task_id)? => {
                    change(tx, &mut ctx, task_id, TaskState::Working, None, "system")?;
                }
                _ => {}
            }
            if body.action == Action::Resume
                && (held(tx, task_id)? || manager::read_task(tx, task_id)?.state == TaskState::Working)
            {
                for wake in body.wakes.iter().filter(|wake| wake.thread_id == thread) {
                    tx.execute(
                        "UPDATE thread_wakes SET resumes_task = ?3 WHERE thread_id = ?1 AND key = ?2",
                        params![thread, wake.idempotency_key, task_id],
                    )?;
                }
            }
        }
        let answer = json!({
            "waitId": wait,
            "threadId": thread,
            "a2aTaskId": task,
            "action": if body.action == Action::Complete { "complete" } else { "resume" },
            "wakes": body.wakes.iter()
                .map(|wake| json!({ "threadId": wake.thread_id, "key": wake.idempotency_key }))
                .collect::<Vec<_>>(),
        });
        tx.execute("UPDATE a2a_holds SET answer_json = ?2 WHERE wait_id = ?1", params![wait, answer.to_string()])?;
        Ok((answer, ctx.feed))
    })
}

// ---- Wakes ----------------------------------------------------------------------------------

fn check_wake(state: &AppState, key: &str, text: &str) -> Result<(), Refused> {
    if key.is_empty() || key.len() > MAX_KEY || key.chars().any(char::is_control) {
        return Err(invalid("The idempotency key is not usable."));
    }
    if text.is_empty() || text.len() > MAX_WAKE_TEXT || text.contains(&state.token) {
        return Err(invalid("The wake text is not usable."));
    }
    Ok(())
}

fn store_wake(tx: &Transaction<'_>, thread: &str, key: &str, text: &str, now: i64) -> Result<(), Refused> {
    let kept: Option<String> = tx
        .query_row("SELECT text FROM thread_wakes WHERE thread_id = ?1 AND key = ?2", [thread, key], |r| r.get(0))
        .optional()?;
    if let Some(kept) = kept {
        return if kept == text {
            Ok(())
        } else {
            Err(refused(StatusCode::CONFLICT, "idempotency_conflict", "The key was used for another wake."))
        };
    }
    let mut gone = retired(tx, thread)?;
    if gone.is_none() && !exists(tx, thread)? {
        gone = Some("thread_not_found".to_owned());
    }
    tx.execute(
        "INSERT INTO thread_wakes (thread_id, key, text, state, reason, registered_ms, ended_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            thread,
            key,
            text,
            if gone.is_some() { "undeliverable" } else { "registered" },
            gone,
            now,
            gone.is_some().then_some(now),
        ],
    )?;
    // Registered while a client's task is open on the thread: held to its limit, also if it ends first.
    let open = crate::a2a_serve::limit::open_sent(tx, thread)?.into_iter().next();
    tx.execute(
        "UPDATE thread_wakes SET limited_by = ?3
          WHERE thread_id = ?1 AND key = ?2 AND state = 'registered' AND limited_by IS NULL",
        params![thread, key, open],
    )?;
    Ok(())
}

fn read(tx: &Transaction<'_>, thread: &str, key: &str) -> Result<Value, Refused> {
    let at = |column: &str| format!("strftime('%Y-%m-%dT%H:%M:%fZ', {column} / 1000.0, 'unixepoch')");
    tx.query_row(
        &format!(
            "SELECT state, reason, {}, {}, {}, interruptions FROM thread_wakes WHERE thread_id = ?1 AND key = ?2",
            at("registered_ms"),
            at("started_ms"),
            at("ended_ms"),
        ),
        [thread, key],
        |r| {
            Ok(json!({
                "key": key,
                "state": r.get::<_, String>(0)?,
                "reason": r.get::<_, Option<String>>(1)?,
                "registeredAt": r.get::<_, String>(2)?,
                "startedAt": r.get::<_, Option<String>>(3)?,
                "endedAt": r.get::<_, Option<String>>(4)?,
                "interruptions": r.get::<_, i64>(5)?,
            }))
        },
    )
    .optional()?
    .ok_or_else(|| refused(StatusCode::NOT_FOUND, "wake_not_found", "No wake of this thread has that key."))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewWake {
    idempotency_key: String,
    text: String,
}

async fn register_wake(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    body: Result<Json<NewWake>, JsonRejection>,
) -> Result<Json<Value>, Refused> {
    let Json(body) = body.map_err(|_| invalid("The wake is not readable."))?;
    run(move || {
        check_wake(&state, &body.idempotency_key, &body.text)?;
        state.runs.with_transaction(|tx| {
            if !exists(tx, &thread)? && retired(tx, &thread)?.is_none() {
                return Err(thread_not_found());
            }
            store_wake(tx, &thread, &body.idempotency_key, &body.text, now())?;
            Ok((Json(read(tx, &thread, &body.idempotency_key)?), Vec::new()))
        })
    })
    .await
}

async fn read_wake(
    State(state): State<Arc<AppState>>,
    Path((thread, key)): Path<(String, String)>,
) -> Result<Json<Value>, Refused> {
    run(move || state.runs.with_transaction(|tx| Ok((Json(read(tx, &thread, &key)?), Vec::new())))).await
}

/// What to store with an invalidation, for either of its two answers.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct FollowUps {
    if_invalidated: Option<NewWake>,
    if_started: Option<NewWake>,
}

async fn invalidate_wake(
    State(state): State<Arc<AppState>>,
    Path((thread, key)): Path<(String, String)>,
    body: Bytes,
) -> Result<Json<Value>, Refused> {
    let follow: FollowUps = if body.is_empty() {
        FollowUps::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| invalid("The invalidation is not readable."))?
    };
    run(move || {
        for wake in [&follow.if_invalidated, &follow.if_started].into_iter().flatten() {
            check_wake(&state, &wake.idempotency_key, &wake.text)?;
        }
        invalidate(&state.runs, &thread, &key, &follow).map(Json)
    })
    .await
}

/// Against the start of its run this is one or the other: the start moves the wake out of
/// `registered` in the transaction that creates the run. The follow-up for the answer is stored in
/// the same one, so that no turn ends, and no failure falls, between a notice and its replacement.
/// It stands where the notice did: a task that was to be resumed by one waits for the other.
pub(crate) fn invalidate(runs: &Runs, thread: &str, key: &str, follow: &FollowUps) -> Result<Value, Refused> {
    runs.with_transaction(|tx| {
        read(tx, thread, key)?;
        tx.execute(
            "UPDATE thread_wakes SET state = 'invalidated', ended_ms = ?3, reason = NULL
              WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
            params![thread, key, now()],
        )?;
        // One that started before a restart will not run again, and still did start.
        let never_ran: bool = tx.query_row(
            "SELECT started_ms IS NULL FROM thread_wakes WHERE thread_id = ?1 AND key = ?2",
            [thread, key],
            |r| r.get(0),
        )?;
        let mut answer = read(tx, thread, key)?;
        answer["invalidated"] = json!(never_ran);
        if let Some(next) = if never_ran { &follow.if_invalidated } else { &follow.if_started } {
            store_wake(tx, thread, &next.idempotency_key, &next.text, now())?;
            tx.execute(
                "UPDATE thread_wakes SET
                    resumes_task = (SELECT resumes_task FROM thread_wakes WHERE thread_id = ?1 AND key = ?2),
                    held_task = (SELECT held_task FROM thread_wakes WHERE thread_id = ?1 AND key = ?2),
                    limited_by = COALESCE(
                        (SELECT limited_by FROM thread_wakes WHERE thread_id = ?1 AND key = ?2), limited_by)
                  WHERE thread_id = ?1 AND key = ?3 AND state = 'registered'",
                params![thread, key, next.idempotency_key],
            )?;
        }
        Ok((answer, Vec::new()))
    })
}

// ---- Who may be woken -----------------------------------------------------------------------

async fn notify_targets(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
) -> Result<Json<Value>, Refused> {
    run(move || {
        state.runs.with_transaction(|tx| Ok((Json(json!({ "targets": targets(tx, &thread)? })), Vec::new())))
    })
    .await
}

fn targets(tx: &Transaction<'_>, thread: &str) -> Result<Vec<Value>, Refused> {
    if !exists(tx, thread)? || retired(tx, thread)?.is_some() {
        return Err(thread_not_found());
    }
    // The task it is doing, else the one it was last held for, else the last one it served: a task
    // completed by an approval still has a requester to tell.
    let mut task = open_task_of(tx, thread)?;
    if task.is_none() {
        task = tx
            .query_row(
                "SELECT task_id FROM a2a_holds WHERE thread_id = ?1 AND task_id IS NOT NULL ORDER BY rowid DESC LIMIT 1",
                [thread],
                |r| r.get(0),
            )
            .optional()?;
    }
    if task.is_none() {
        task = tx
            .query_row(
                "SELECT d.task_id FROM wake_dispatches d
                   JOIN tasks t ON t.task_id = d.task_id AND t.assignee_agent = d.agent_id
                   JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                   JOIN runs r ON r.id = o.subject_id
                  WHERE r.thread_id = ?1 ORDER BY r.rowid DESC LIMIT 1",
                [thread],
                |r| r.get(0),
            )
            .optional()?;
    }
    let mut found = vec![(thread.to_owned(), "self")];
    if let Some(task) = task {
        let task = manager::read_task(tx, &task)?;
        if let Some(requester) = task.requester_thread.clone() {
            found.push((requester, "requester"));
        }
        if let Some(root) = manager::read_task(tx, &task.root_task_id)?.requester_thread {
            found.push((root, "root"));
        }
    }
    let parent: Option<Option<String>> = tx
        .query_row("SELECT parent_thread_id FROM threads WHERE id = ?1", [thread], |r| r.get(0))
        .optional()?;
    if let Some(parent) = parent.flatten() {
        found.push((parent, "parent"));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut targets = Vec::new();
    for (target, relation) in found {
        if seen.insert(target.clone()) && retired(tx, &target)?.is_none() {
            targets.push(json!({ "threadId": target, "relation": relation }));
        }
    }
    Ok(targets)
}

// ---- Retiring a thread (the plugin) ---------------------------------------------------------

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Gone {
    Deleted,
    Archived,
}

#[derive(Deserialize)]
pub(crate) struct Retirement {
    reason: Gone,
}

/// Told by the plugin: nothing is delivered to the thread from now on, and no other thread takes
/// its place. Behind Core's token.
pub(crate) async fn retire_thread(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    body: Result<Json<Retirement>, JsonRejection>,
) -> Result<StatusCode, Refused> {
    let Json(body) = body.map_err(|_| invalid("Give the reason: deleted or archived."))?;
    if !inbox_tools::safe_id(&thread) {
        return Err(invalid("The thread id is not usable."));
    }
    let reason = match body.reason {
        Gone::Deleted => "deleted",
        Gone::Archived => "archived",
    };
    run(move || {
        state.runs.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO retired_threads (thread_id, reason, retired_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT (thread_id) DO NOTHING",
                params![thread, reason, now()],
            )?;
            tx.execute(
                "UPDATE thread_wakes SET state = 'undeliverable', reason = ?2, ended_ms = ?3
                  WHERE thread_id = ?1 AND state = 'registered'",
                params![thread, format!("thread_{reason}"), now()],
            )?;
            let mut ctx = crate::a2a::manager::Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            crate::a2a_serve::thread_retired(tx, &mut ctx, &thread)?;
            Ok::<_, Refused>((StatusCode::NO_CONTENT, ctx.feed))
        })
    })
    .await
}

// ---- Running wakes --------------------------------------------------------------------------

/// Before anything is served: a wake whose run a restart ended is queued once more, and failed the
/// second time.
pub(crate) fn recover_at_startup(runs: &Runs) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        follow_runs(tx, true)?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

/// What the runs of started wakes say of them.
fn follow_runs(tx: &Transaction<'_>, restarted: bool) -> rusqlite::Result<()> {
    let started: Vec<(String, String, Option<String>, Option<String>, i64)> = tx
        .prepare(
            "SELECT w.thread_id, w.key, r.status, r.error_message, w.interruptions
               FROM thread_wakes w
               LEFT JOIN workflow_operations o ON o.operation_id = w.operation_id AND o.action = 'start_run'
               LEFT JOIN runs r ON r.id = o.subject_id
              WHERE w.state IN ('starting', 'running')",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (thread, key, status, error, interruptions) in started {
        let (state, reason) = match status.as_deref() {
            Some("completed") => ("completed", None),
            Some("cancelled") => ("failed", Some("cancelled".to_owned())),
            _ if restarted && interruptions == 0 => ("registered", Some("interrupted".to_owned())),
            _ if restarted => ("failed", Some("interrupted".to_owned())),
            Some("running") => ("running", None),
            Some("queued") => continue,
            _ => ("failed", Some(error.map_or_else(|| "run_failed".to_owned(), |e| e.chars().take(500).collect()))),
        };
        let ended = matches!(state, "completed" | "failed").then(now);
        tx.execute(
            "UPDATE thread_wakes SET state = ?3, reason = ?4, ended_ms = ?5,
                    interruptions = interruptions + ?6, next_attempt_ms = 0
              WHERE thread_id = ?1 AND key = ?2 AND state != ?3",
            params![thread, key, state, reason, ended, i64::from(state == "registered")],
        )?;
    }
    Ok(())
}

struct Due {
    thread: String,
    key: String,
    text: String,
    interruptions: i64,
    resumes_task: Option<String>,
}

/// One pass: follow the started wakes, then start the oldest due wake of each idle thread.
pub(crate) fn pass(state: &Arc<AppState>) -> rusqlite::Result<()> {
    fail_orphans(state)?;
    let waiting: bool = state.runs.with_transaction(|tx| {
        let found: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM thread_wakes WHERE state IN ('registered', 'starting', 'running'))",
            [],
            |r| r.get(0),
        )?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })?;
    if !waiting {
        return Ok(());
    }
    sessions_http::reap_exited(state);
    // A wait on background work is over when none is running: the next one is timed from its start.
    state.runs.with_transaction(|tx| {
        tx.execute(
            "UPDATE thread_wakes SET reason = NULL, blocked_ms = NULL
              WHERE state = 'registered' AND blocked_ms IS NOT NULL AND NOT EXISTS
                (SELECT 1 FROM background_tasks b JOIN provider_sessions p ON p.id = b.session_id
                  WHERE p.thread_id = thread_wakes.thread_id AND b.status = 'running')",
            [],
        )?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })?;
    let due: Vec<Due> = state.runs.with_transaction(|tx| {
        follow_runs(tx, false)?;
        let due = tx
            .prepare(
                "SELECT thread_id, key, text, interruptions, resumes_task FROM thread_wakes w
                  WHERE rowid = (SELECT MIN(rowid) FROM thread_wakes o
                                  WHERE o.thread_id = w.thread_id AND o.state = 'registered')
                    AND next_attempt_ms <= ?1
                    AND NOT EXISTS (SELECT 1 FROM runs r
                                     WHERE r.thread_id = w.thread_id AND r.status IN ('queued', 'running'))",
            )?
            .query_map([now()], |r| {
                Ok(Due { thread: r.get(0)?, key: r.get(1)?, text: r.get(2)?, interruptions: r.get(3)?, resumes_task: r.get(4)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok::<_, rusqlite::Error>((due, Vec::new()))
    })?;
    if state.task_service.config().is_none() {
        return Ok(());
    }
    let paused = a2a_service::paused(&state.runs)?;
    for wake in due {
        if paused {
            put_off(&state.runs, &wake, Some("paused"), BUSY_RETRY_MS)?;
        } else {
            start(state, &wake)?;
        }
    }
    Ok(())
}

/// Leaves the wake registered for later.
fn put_off(runs: &Runs, wake: &Due, reason: Option<&str>, delay: i64) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        tx.execute(
            "UPDATE thread_wakes SET reason = COALESCE(?3, reason), next_attempt_ms = ?4
              WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
            params![wake.thread, wake.key, reason, now() + delay],
        )?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

fn end(runs: &Runs, wake: &Due, state: &str, reason: &str) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        tx.execute(
            "UPDATE thread_wakes SET state = ?3, reason = ?4, ended_ms = ?5
              WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
            params![wake.thread, wake.key, state, reason, now()],
        )?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

/// A refusal that may not last: tried a few times, then given up.
fn failed_attempt(runs: &Runs, wake: &Due, reason: &str) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        tx.execute(
            "UPDATE thread_wakes SET failures = failures + 1, reason = ?3,
                    next_attempt_ms = ?4 + (failures + 1) * 5000,
                    state = CASE WHEN failures + 1 >= ?5 THEN 'failed' ELSE state END,
                    ended_ms = CASE WHEN failures + 1 >= ?5 THEN ?4 ELSE ended_ms END
              WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
            params![wake.thread, wake.key, reason, now(), MAX_FAILURES],
        )?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

fn start(state: &Arc<AppState>, wake: &Due) -> rusqlite::Result<()> {
    let thread = wake.thread.as_str();
    let found = state.runs.with_transaction(|tx| {
        let row: Option<(Option<String>, Option<String>)> = tx
            .query_row("SELECT project_id, agent_id FROM threads WHERE id = ?1", [thread], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok::<_, rusqlite::Error>(((retired(tx, thread)?, row), Vec::new()))
    })?;
    let (project_id, agent_id) = match found {
        (Some(reason), _) => return end(&state.runs, wake, "undeliverable", &reason),
        (None, None) => return end(&state.runs, wake, "undeliverable", "thread_not_found"),
        (None, Some(row)) => row,
    };
    // Read once: admission refuses the start if it is no longer so.
    let bound = binding_of(state, thread)?;
    let kept = match settings_of(state, thread, bound.as_ref())? {
        Some(Ok(kept)) => Some(kept),
        Some(Err(_)) => return put_off(&state.runs, wake, Some("waiting_for_settings"), BUSY_RETRY_MS),
        None if bound.is_some() => return end(&state.runs, wake, "failed", "not_resumable"),
        None => None,
    };
    let (provider_id, permission_mode) = match &kept {
        Some(kept) => (kept.provider_id.clone(), kept.permission_mode.clone()),
        None => match profile_of(state, thread)? {
            Some(found) => found,
            None => return end(&state.runs, wake, "failed", "not_resumable"),
        },
    };
    if full_access_refused(state, &permission_mode)?
        && !crate::a2a_serve::secretary::wake_exempt(state, thread, &wake.key)?
    {
        return end(&state.runs, wake, "failed", "full_access_not_allowed");
    }
    // The task's tools for an agent's thread, whose key may not exist yet.
    if let (Some(agent), Some(_)) = (&agent_id, &wake.resumes_task) {
        inbox_tools::describe_a2a_thread(&state.runs, thread, agent)?;
    }
    let mut mcp_servers = kept.as_ref().map(|k| k.mcp_servers.clone()).unwrap_or_default();
    if let Some(grimoire) = state.inbox_tools.server_for(&state.runs, thread)? {
        mcp_servers.retain(|server| server.name != grimoire.name);
        mcp_servers.push(grimoire);
    }
    // The reference the person approved, for a folder in a place.
    let mut approved = None;
    let mut owner = None;
    let project = match kept.as_ref().and_then(|k| k.project.as_ref()) {
        Some(input) if work_places::is_place_folder(&input.working_folder) => {
            if let Some(bound) = &bound {
                approved = crate::attempts::place_reference(state, &bound.task_id)?;
                owner = crate::attempts::worktree_owner(state, &bound.task_id)?;
            }
            let agent = agent_id.as_deref().unwrap_or_default();
            match work_places::start(state, &provider_id, &input.working_folder, agent, owner.as_ref())? {
                Ok(launch) => Some(launch),
                // The folder may come back, as one in the vault may; anything else does not.
                Err(refused) if refused == work_places::UNAVAILABLE => {
                    return put_off(&state.runs, wake, Some(refused.code), BLOCKED_RETRY_MS);
                }
                Err(refused) => return end(&state.runs, wake, "failed", refused.code),
            }
        }
        Some(input) => {
            let folder = crate::database_path::resolve_provider_root()
                .and_then(|root| crate::project_launch::resolve(input, &root));
            match folder {
                Some(folder) => Some(folder),
                None => return put_off(&state.runs, wake, Some("working_folder_unavailable"), BLOCKED_RETRY_MS),
            }
        }
        None => None,
    };
    let (session, had_session) = state.runs.with_transaction(|tx| {
        let found = (thread_execution::last_session(tx, thread, &provider_id)?, thread_execution::had_session(tx, thread)?);
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })?;
    let resumes = state.providers.get_adapter(&provider_id).is_some_and(|adapter| adapter.capabilities().supports_resume);
    let resume_session_id = session.filter(|_| resumes);
    let session_mode = match (&resume_session_id, had_session) {
        (Some(_), _) => "resumed",
        (None, false) => "new",
        (None, true) => "replaced",
    };
    let display = if wake.interruptions > 0 {
        format!("{INTERRUPTED_LINE}\n\n{}", wake.text)
    } else {
        wake.text.clone()
    };
    let mut prompt = display.clone();
    if session_mode != "resumed"
        && let Some(agent) = &agent_id
        && let Some(instructions) = a2a_service::role_instructions(&state.runs, agent)?
    {
        prompt = format!("Your role:\n{instructions}\n\n{prompt}");
    }
    if session_mode == "replaced" {
        prompt = match a2a_spawn::recent_exchanges(&state.runs, thread)? {
            Some(earlier) => format!(
                "This is a new session. The recent conversation of this thread was:\n\n{earlier}\n\n---\n\n{prompt}"
            ),
            None => format!("{prompt}\nThis is a new session: your earlier conversation on this thread is not available."),
        };
    }
    let model = kept.as_ref().and_then(|k| k.model.clone());
    let reasoning = kept.as_ref().and_then(|k| k.reasoning.clone());
    let auto_compact_tokens = kept.as_ref().and_then(|k| k.auto_compact_tokens);
    let settings = provider_http::launch_fingerprint(
        model.as_deref(), reasoning.as_deref(), auto_compact_tokens, &mcp_servers, project.as_ref(),
    );
    let memory_refs = kept.as_ref().map(|k| k.memory_refs.clone()).unwrap_or_default();
    let operation = stable_id("wake", &[thread, &wake.key, &wake.interruptions.to_string()]);
    let input = ResolveRunInput {
        thread_id: thread,
        project_id: project_id.as_deref(),
        agent_id: agent_id.as_deref(),
        memory_refs: &memory_refs,
        provider_id: kept.as_ref().map(|_| provider_id.as_str()),
        role_id: None,
        profile_id: kept.as_ref().and_then(|k| k.profile_id.as_deref()),
        permission_mode: kept.as_ref().map(|_| permission_mode.as_str()),
        resume_session_id: resume_session_id.as_deref(),
        spawn_source: Some("a2a"),
    };
    // The wake leaves `registered` in the transaction that creates its run, or neither happens:
    // an invalidation or a retirement is wholly before or wholly after.
    let admit = |tx: &Transaction<'_>| -> rusqlite::Result<Option<&'static str>> {
        if retired(tx, thread)?.is_some() {
            return Ok(Some("retired"));
        }
        // Asked in the transaction that creates the run.
        let refused = state.places.refused_at_admission(
            tx, thread, bound.as_ref(), project.as_ref(), approved.as_deref(), owner.as_ref(),
            agent_id.as_deref().unwrap_or_default(),
        )?;
        if refused.is_some() {
            return Ok(refused);
        }
        let taken = tx.execute(
            "UPDATE thread_wakes SET state = 'starting', reason = NULL, started_ms = COALESCE(started_ms, ?3),
                    operation_id = ?4
              WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
            params![thread, wake.key, now(), operation],
        )?;
        Ok((taken == 0).then_some("not_registered"))
    };
    work_places::test_pause();
    match state.runs.create_provider_run_admitted(
        &state.providers, &operation, &input, &settings, crate::a2a_serve::limit::Origin::Core, &admit,
    ) {
        Ok((true, created, Some(resolved))) => {
            let run_id = created.run.id.clone();
            let task = join_task(state, wake, &run_id, &operation)?;
            let _ = state.runs.with_transaction(|tx| {
                let event = crate::events::append(
                    tx,
                    "a2a_wake",
                    thread,
                    &run_id,
                    json!({ "taskId": task, "wakeKey": wake.key, "sessionMode": session_mode }),
                )?;
                Ok::<_, rusqlite::Error>(((), vec![event]))
            });
            a2a_spawn::record_run(&state.runs, &run_id, &display, task.is_some(), None)?;
            a2a_spawn::keep_said(&state.runs, &run_id, thread, &display)?;
            provider_http::launch_run(
                state,
                resolved.adapter,
                resolved.provider_id,
                ProviderRunRequest {
                    run_id,
                    thread_id: thread.to_owned(),
                    prompt,
                    resume_session_id,
                    permission_mode: resolved.permission_mode,
                    mcp_servers,
                    model,
                    reasoning,
                    auto_compact_tokens,
                    project: project.clone(),
                    images: Vec::new(),
                },
            );
            Ok(())
        }
        Ok(_) => Ok(()),
        // Background work of the thread runs with other settings than this turn would have, a lower
        // limit among them. Waited for, with the reason shown, but not for ever.
        Err(ProfileError::Conflict("session_settings_changed", _)) => wait_for_background(state, wake),
        // Busy is waited out, however long, and is no attempt.
        Err(ProfileError::Conflict(code, _))
            if code == "session_busy" || code == "session_lease_conflict" =>
        {
            put_off(&state.runs, wake, None, BUSY_RETRY_MS)
        }
        Err(ProfileError::Conflict("dispatch_not_admitted", reason))
            if work_places::ends_a_start(&reason) =>
        {
            end(&state.runs, wake, "failed", &reason)
        }
        // A turn held to a client's limit that these settings cannot be held to is not run.
        Err(ProfileError::Conflict("dispatch_not_admitted", reason))
            if reason == crate::a2a_serve::limit::UNSET || reason == crate::a2a_serve::limit::NOT_ENFORCED
                || reason.starts_with("secretary_") =>
        {
            end(&state.runs, wake, "failed", &reason)
        }
        // Invalidated or retired meanwhile: the next pass sees which.
        Err(ProfileError::Conflict("dispatch_not_admitted", _)) => Ok(()),
        Err(ProfileError::Conflict(code, _)) => failed_attempt(&state.runs, wake, code),
        Err(ProfileError::Database) => failed_attempt(&state.runs, wake, "database"),
        Err(_) => failed_attempt(&state.runs, wake, "cannot_run_with_these_settings"),
    }
}

/// Why a wake is waiting while the thread's background work runs.
pub(crate) const WAITING_FOR_BACKGROUND: &str = "waiting_for_background_work";
/// Why it, and a client's task it was to resume, failed after that wait.
pub(crate) const BACKGROUND_TIMEOUT: &str = "background_work_timeout";
/// How long a wake waits for background work, from the first time it was kept back.
const BACKGROUND_WAIT_MS: i64 = 60 * 60 * 1000;

fn wait_for_background(state: &AppState, wake: &Due) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        let now = now();
        // The reason and the limit are for wakes about a client's work. Any other waits as it did before
        // them: however long, with nothing said.
        if !crate::a2a_serve::limit::of_client_work(tx, &wake.thread, &wake.key)? {
            tx.execute(
                "UPDATE thread_wakes SET reason = CASE WHEN reason = ?3 THEN NULL ELSE reason END,
                        blocked_ms = NULL, next_attempt_ms = ?4
                  WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
                params![wake.thread, wake.key, WAITING_FOR_BACKGROUND, now + BUSY_RETRY_MS],
            )?;
            return Ok::<_, rusqlite::Error>(((), Vec::new()));
        }
        let since: Option<i64> = tx
            .query_row(
                "SELECT COALESCE(blocked_ms, ?3) FROM thread_wakes
                  WHERE thread_id = ?1 AND key = ?2 AND state = 'registered'",
                params![wake.thread, wake.key, now],
                |r| r.get(0),
            )
            .optional()?;
        let Some(since) = since else { return Ok::<_, rusqlite::Error>(((), Vec::new())) };
        if now - since < BACKGROUND_WAIT_MS {
            tx.execute(
                "UPDATE thread_wakes SET reason = ?3, blocked_ms = ?4, next_attempt_ms = ?5
                  WHERE thread_id = ?1 AND key = ?2",
                params![wake.thread, wake.key, WAITING_FOR_BACKGROUND, since, now + BUSY_RETRY_MS],
            )?;
            return Ok(((), Vec::new()));
        }
        tx.execute(
            "UPDATE thread_wakes SET state = 'failed', reason = ?3, ended_ms = ?4 WHERE thread_id = ?1 AND key = ?2",
            params![wake.thread, wake.key, BACKGROUND_TIMEOUT, now],
        )?;
        // A client's task that only this wake was to carry on would otherwise wait on with nobody.
        // One that something else will carry on is left as it is.
        let mut ctx = Ctx::new(now, &crate::a2a::decider::PolicyDecider);
        if let Some(task) = &wake.resumes_task
            && crate::a2a_serve::limit::sent_and_open(tx, task)?
            && carried_by_nothing(tx, task)?
        {
            crate::a2a_serve::fail_sent(tx, &mut ctx, task, BACKGROUND_TIMEOUT)?;
        }
        Ok(((), ctx.feed))
    })
}

/// Whether nothing stands to carry the task on: it is working, and there is no hold, question,
/// approval, wake, dispatch or decided wake, open work under it or turn on its thread. Background work
/// left behind does not count: it is what kept the wake back, and may never end.
/// A task that waits for an answer, or for permission, is waiting for someone, and is not this.
fn carried_by_nothing(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<bool> {
    let working: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE task_id = ?1 AND state = 'TASK_STATE_WORKING')",
        [task],
        |r| r.get(0),
    )?;
    if !working
        || held(tx, task)?
        || crate::a2a::human::has_open(tx, task)?
        || crate::a2a::approval::held(tx, task)?
    {
        return Ok(false);
    }
    let carried: bool = tx.query_row(
        "WITH mine(id) AS (SELECT ?1 UNION SELECT task_id FROM tasks WHERE parent_task_id = ?1)
         SELECT EXISTS (SELECT 1 FROM thread_wakes w WHERE (w.resumes_task = ?1 OR w.limited_by = ?1)
                          AND (w.state = 'registered' OR (w.state IN ('starting', 'running') AND EXISTS (
                              SELECT 1 FROM workflow_operations o JOIN runs r ON r.id = o.subject_id
                               WHERE o.operation_id = w.operation_id AND r.status IN ('queued', 'running')))))
             OR EXISTS (SELECT 1 FROM tasks WHERE parent_task_id = ?1 AND state NOT IN
                          ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED'))
             OR EXISTS (SELECT 1 FROM wake_dispatches WHERE task_id IN mine
                          AND status IN ('created', 'attempted', 'started', 'unknown'))
             OR EXISTS (SELECT 1 FROM scheduler_actions WHERE task_id IN mine AND kind = 'Wake'
                          AND status IN ('pending', 'executing', 'unknown'))
             OR EXISTS (SELECT 1 FROM runs r JOIN tasks t ON t.serving_thread = r.thread_id
                         WHERE t.task_id = ?1 AND r.status IN ('queued', 'running'))",
        [task],
        |r| r.get(0),
    )?;
    Ok(!carried)
}

/// How long a task is found with nothing to carry it on before it is failed.
const ORPHAN_GRACE_MS: i64 = 10 * 60 * 1000;

/// A client's task whose wake timed out was left to what else would carry it on. Where that has gone
/// too, it fails with the same reason instead of waiting for its deadline.
fn fail_orphans(state: &AppState) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        let found: Vec<(i64, String, Option<i64>)> = tx
            .prepare(
                "SELECT w.rowid, t.task_id, w.orphan_ms FROM thread_wakes w
                   JOIN tasks t ON t.task_id = COALESCE(w.resumes_task, w.held_task)
                  WHERE w.state = 'failed' AND w.reason = ?1 AND t.state NOT IN
                    ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
            )?
            .query_map([BACKGROUND_TIMEOUT], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let now = now();
        let mut ctx = Ctx::new(now, &crate::a2a::decider::PolicyDecider);
        for (wake, task, since) in found {
            let since = if !crate::a2a_serve::limit::sent_and_open(tx, &task)? || !carried_by_nothing(tx, &task)? {
                None
            } else {
                Some(since.unwrap_or(now))
            };
            if since.is_some_and(|since| now - since >= ORPHAN_GRACE_MS) {
                crate::a2a_serve::fail_sent(tx, &mut ctx, &task, BACKGROUND_TIMEOUT)?;
            } else {
                tx.execute("UPDATE thread_wakes SET orphan_ms = ?2 WHERE rowid = ?1", params![wake, since])?;
            }
        }
        Ok::<_, rusqlite::Error>(((), ctx.feed))
    })
}

/// A woken turn of a thread doing a task is a turn of that task: it ends as one.
fn join_task(state: &AppState, wake: &Due, run_id: &str, operation: &str) -> rusqlite::Result<Option<String>> {
    state.runs.with_transaction(|tx| {
        let task = match &wake.resumes_task {
            Some(task) => Some(task.clone()),
            None => {
                let agent: Option<Option<String>> = tx
                    .query_row("SELECT agent_id FROM threads WHERE id = ?1", [&wake.thread], |r| r.get(0))
                    .optional()?;
                match agent.flatten() {
                    Some(agent) => {
                        match crate::a2a::lineage::open_tasks(tx, Some(&wake.thread), &agent)
                            .map_err(|_| rusqlite::Error::InvalidQuery)?
                            .as_slice()
                        {
                            [task] => Some(task.clone()),
                            _ => None,
                        }
                    }
                    None => None,
                }
            }
        };
        let Some(task) = task else { return Ok((None, Vec::new())) };
        let row = manager::read_task(tx, &task).map_err(|_| rusqlite::Error::InvalidQuery)?;
        if row.state != TaskState::Working {
            return Ok((None, Vec::new()));
        }
        tx.execute(
            "INSERT OR IGNORE INTO a2a_resumed (run_id, task_id, operation_id) VALUES (?1, ?2, ?3)",
            [run_id, task.as_str(), operation],
        )?;
        tx.execute(
            "UPDATE thread_wakes SET resumes_task = ?3 WHERE thread_id = ?1 AND key = ?2",
            params![wake.thread, wake.key, task],
        )?;
        Ok::<_, rusqlite::Error>((Some(task), Vec::new()))
    })
}

/// The one worker that starts wakes. It does nothing while there are none.
pub(crate) async fn run_worker(state: Arc<AppState>) {
    let mut stopping = state.shutdown.subscribe();
    let mut interval = tokio::time::interval(Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = async { let _ = stopping.wait_for(|stopping| *stopping).await; } => return,
            _ = interval.tick() => {}
        }
        let worker = state.clone();
        if !matches!(tokio::task::spawn_blocking(move || pass(&worker)).await, Ok(Ok(()))) {
            eprintln!("Could not run the queued wakes. Retrying.");
        }
    }
}
