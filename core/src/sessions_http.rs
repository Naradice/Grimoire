//! Running turns on live sessions, and the routes that list and end them.

use crate::AppState;
use crate::provider::{FailureKind, ProviderAdapter, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::sessions::SessionRecord;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/provider-sessions", get(list))
        .route("/provider-sessions/{id}/close", post(close))
        .route("/provider-sessions/{id}/tasks/{task}/stop", post(stop_task))
}

/// Records sessions whose process ended while nothing was talking to it.
pub(crate) fn reap_exited(state: &AppState) {
    for (id, session) in state.sessions.entries() {
        if session.exited() {
            end(state, &id, "process_crashed", "lost");
        }
    }
}

/// Stops the session's process and records how its tasks ended.
pub(crate) fn end(state: &AppState, id: &str, reason: &str, task_status: &str) {
    if let Some(session) = state.sessions.remove(id) {
        session.terminate();
    }
    let _ = state
        .runs
        .close_provider_session(id, reason, task_status, state.delivery_backend);
}

pub(crate) fn end_all(state: &AppState) {
    for (id, _) in state.sessions.entries() {
        end(state, &id, "core_shutdown", "stopped");
    }
}

/// Runs one turn on the run's session, opening its process first if needed.
pub(crate) fn run_turn(
    state: &AppState,
    session_id: &str,
    adapter: &dyn ProviderAdapter,
    request: &ProviderRunRequest,
    sink: &dyn ProviderSink,
) {
    let fail = |kind: FailureKind, message: &str| {
        sink.on_event(ProviderEvent::Failed { kind, message: message.to_owned() });
    };
    let session = match state.sessions.get(session_id) {
        Some(session) => session,
        None => match adapter.open_session() {
            Some(Ok(session)) => {
                let session = Arc::new(session);
                state.sessions.insert(session_id, session.clone());
                session
            }
            _ => {
                end(state, session_id, "spawn_failed", "lost");
                return fail(FailureKind::SpawnFailed, "Could not spawn the provider session.");
            }
        },
    };
    let provider_id = adapter.id();
    let _ = state.runs.mark_run_running(&request.run_id, provider_id, session.pid());
    match session.turn(request, sink) {
        // Cancelled before it was sent: the session is as the last turn left it.
        Ok(None) => {
            let kept = state
                .runs
                .running_tasks(session_id)
                .and_then(|tasks| state.runs.finish_turn(session_id, &tasks, state.delivery_backend));
            if !matches!(kept, Ok(true)) {
                end(state, session_id, "record_failed", "lost");
            }
        }
        Ok(Some(outcome)) => {
            let kept = state
                .runs
                .finish_turn(session_id, &outcome.live_tasks, state.delivery_backend);
            if !matches!(kept, Ok(true)) {
                end(state, session_id, "record_failed", "lost");
            }
            // After the session is recorded: a client that sees the run complete may send again.
            sink.on_event(ProviderEvent::Completed {
                session_id: Some(outcome.session_id),
                output: outcome.output,
            });
        }
        Err(_) => {
            end(state, session_id, "process_crashed", "lost");
            fail(FailureKind::ProcessCrashed, "The provider session ended during the turn.");
        }
    }
}

/// Interrupts the run's turn and waits for the session to take turns again.
pub(crate) fn interrupt(state: &AppState, session_id: &str) {
    let Some(session) = state.sessions.get(session_id) else {
        return;
    };
    session.interrupt();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && matches!(state.runs.provider_session(session_id), Ok(Some(record)) if record.state == "active")
    {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Serialize)]
struct Sessions {
    sessions: Vec<SessionRecord>,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, StatusCode> + Send + 'static,
) -> Result<Json<T>, StatusCode> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
}

fn record(state: &AppState, id: &str) -> Result<SessionRecord, StatusCode> {
    state
        .runs
        .provider_session(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Sessions>, StatusCode> {
    blocking(move || {
        reap_exited(&state);
        let sessions = state
            .runs
            .provider_sessions()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(Sessions { sessions })
    })
    .await
}

async fn close(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<SessionRecord>, StatusCode> {
    blocking(move || {
        // A running turn loses its process; its run is recorded as failed by its own thread.
        record(&state, &id)?;
        end(&state, &id, "closed_by_request", "stopped");
        record(&state, &id)
    })
    .await
}

async fn stop_task(
    State(state): State<Arc<AppState>>,
    Path((id, task)): Path<(String, String)>,
) -> Result<Json<SessionRecord>, StatusCode> {
    blocking(move || {
        let current = record(&state, &id)?;
        if !current.tasks.iter().any(|known| known.task_id == task && known.status == "running") {
            return Err(StatusCode::NOT_FOUND);
        }
        let session = state.sessions.get(&id).ok_or(StatusCode::CONFLICT)?;
        // Held like a turn, so none starts while the process is being asked.
        if !matches!(state.runs.claim_waiting_session(&id), Ok(true)) {
            return Err(StatusCode::CONFLICT);
        }
        match session.stop_task(&task) {
            Ok(live) => {
                let _ = state.runs.stop_background_task(&id, &task);
                if live.is_empty() {
                    end(&state, &id, "idle", "stopped");
                } else {
                    let _ = state.runs.release_claimed_session(&id);
                }
            }
            Err(_) => end(&state, &id, "process_crashed", "lost"),
        }
        record(&state, &id)
    })
    .await
}
