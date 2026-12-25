//! Running turns on live sessions, and the routes that list and end them.

use crate::AppState;
use crate::provider::{FailureKind, ProviderAdapter, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::provider_http::CoreProviderSink;
use crate::provider_session::{SessionHost, TurnOutcome, ended_message};
use crate::sessions::{SessionRecord, WokenRun};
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
        .route("/threads/{id}/background", get(thread_background))
        .route("/provider-sessions/{id}/close", post(close))
        .route("/provider-sessions/{id}/tasks/{task}/stop", post(stop_task))
}

/// How long one look for something an idle session's process said may wait.
const LISTEN_WAIT: Duration = Duration::from_millis(50);

struct Host {
    state: Arc<AppState>,
    session_id: String,
    provider_id: String,
}

impl Host {
    /// Records a finished turn, then lets the run complete.
    fn finish(&self, sink: &dyn ProviderSink, outcome: TurnOutcome, sent_turn: bool) {
        let kept = self.state.runs.finish_turn(
            &self.session_id,
            &outcome.live_tasks,
            sent_turn,
            self.state.delivery_backend,
        );
        match kept {
            Ok(true) => {}
            // Already recorded as closed; the process is left to end by itself.
            Ok(false) => end(&self.state, &self.session_id, "idle", "stopped"),
            Err(_) => end(&self.state, &self.session_id, "record_failed", "lost"),
        }
        // After the session is recorded: a client that sees the run complete may send again.
        sink.on_event(ProviderEvent::Completed {
            session_id: Some(outcome.session_id),
            output: outcome.output,
        });
    }
}

impl SessionHost for Host {
    fn claim_idle(&self) -> bool {
        matches!(self.state.runs.claim_waiting_session(&self.session_id), Ok(true))
    }

    fn start_woken(&self) -> Option<(String, Box<dyn ProviderSink>)> {
        let session = self.state.sessions.get(&self.session_id)?;
        let run_id = self.state.runs.create_woken_run(&self.session_id).ok()??;
        let sink = CoreProviderSink {
            state: self.state.clone(),
            cancel_flag: self.state.run_cancels.register(&run_id),
            run_id: run_id.clone(),
            provider_id: self.provider_id.clone(),
        };
        let _ = self
            .state
            .runs
            .mark_run_running(&run_id, &self.provider_id, session.pid());
        Some((run_id, Box::new(sink)))
    }

    fn finish_woken(&self, sink: &dyn ProviderSink, run_id: &str, outcome: Result<TurnOutcome, String>) {
        match outcome {
            Ok(outcome) => {
                let sent = self
                    .state
                    .sessions
                    .get(&self.session_id)
                    .is_some_and(|session| session.has_sent_turn());
                self.finish(sink, outcome, sent);
            }
            Err(message) => sink.on_event(ProviderEvent::Failed {
                kind: FailureKind::ProcessCrashed,
                message,
            }),
        }
        self.state.run_cancels.unregister(run_id);
    }

    fn rate_limit(&self, window: &str, payload: &serde_json::Value) {
        self.state.usage.record(&self.provider_id, window, payload);
    }

    fn task_status(&self, task_id: &str, status: &str) {
        let _ = self.state.runs.end_background_task(
            &self.session_id,
            task_id,
            status,
            self.state.delivery_backend,
        );
        // A session that lost its last task while idle is now closed.
        if matches!(self.state.runs.provider_session(&self.session_id), Ok(Some(record)) if record.state == "closed")
        {
            end(&self.state, &self.session_id, "idle", "stopped");
        }
    }
}

/// Watches an open session for turns and task changes its process starts.
fn listen(host: Host) {
    std::thread::spawn(move || {
        while let Some(session) = host.state.sessions.get(&host.session_id) {
            if session.listen(&host, LISTEN_WAIT).is_err() {
                crashed(&host.state, &host.session_id);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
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
        if reason == "idle" {
            session.close();
        } else {
            session.terminate();
        }
    }
    let _ = state
        .runs
        .close_provider_session(id, reason, task_status, state.delivery_backend);
}

/// The process stopped answering. A session Core is ending itself has already left
/// the registry, and keeps the reason it was ended for.
fn crashed(state: &AppState, id: &str) {
    if state.sessions.get(id).is_some() {
        end(state, id, "process_crashed", "lost");
    }
}

pub(crate) fn end_all(state: &AppState) {
    for (id, _) in state.sessions.entries() {
        end(state, &id, "core_shutdown", "stopped");
    }
}

/// Runs one turn on the run's session, opening its process first if needed.
pub(crate) fn run_turn(
    state: &Arc<AppState>,
    session_id: &str,
    adapter: &dyn ProviderAdapter,
    request: &ProviderRunRequest,
    sink: &dyn ProviderSink,
) {
    let fail = |kind: FailureKind, message: &str| {
        sink.on_event(ProviderEvent::Failed { kind, message: message.to_owned() });
    };
    let provider_id = adapter.id();
    let host = || Host {
        state: state.clone(),
        session_id: session_id.to_owned(),
        provider_id: provider_id.to_owned(),
    };
    let session = match state.sessions.get(session_id) {
        Some(session) => session,
        None => match adapter.open_session(request.project.as_ref()) {
            Some(Ok(session)) => {
                state.sessions.insert(session_id, session.clone());
                // Its process is remembered until it is confirmed gone: the worktree is not removed before.
                let worktree = request.project.as_ref().and_then(|p| p.place.as_ref()).and_then(|p| p.worktree.as_ref());
                if worktree.is_some() {
                    crate::work_places::test_pause_at("hold-spawn");
                }
                if let Some(id) = worktree
                    && !crate::worktrees::process_started(state, id, session.pid())
                {
                    end(state, session_id, "spawn_failed", "lost");
                    return fail(FailureKind::SpawnFailed, crate::worktrees::REMOVING.message);
                }
                listen(host());
                session
            }
            _ => {
                end(state, session_id, "spawn_failed", "lost");
                return fail(FailureKind::SpawnFailed, "Could not spawn the provider session.");
            }
        },
    };
    let _ = state.runs.mark_run_running(&request.run_id, provider_id, session.pid());
    let host = host();
    match session.turn(request, sink, &host) {
        // Cancelled before it was sent: the session is as the last turn left it.
        Ok(None) => {
            let kept = state.runs.running_tasks(session_id).and_then(|tasks| {
                state.runs.finish_turn(session_id, &tasks, false, state.delivery_backend)
            });
            match kept {
                Ok(true) => {}
                Ok(false) => end(state, session_id, "idle", "stopped"),
                Err(_) => end(state, session_id, "record_failed", "lost"),
            }
        }
        Ok(Some(outcome)) => host.finish(sink, outcome, false),
        Err(error) => {
            crashed(state, session_id);
            fail(FailureKind::ProcessCrashed, &ended_message(Some(&error)));
        }
    }
}

/// Interrupts the run's turn and waits for the session to take turns again.
pub(crate) fn interrupt(state: &AppState, session_id: &str, run_id: &str) {
    let Some(session) = state.sessions.get(session_id) else {
        return;
    };
    session.interrupt(run_id);
    let deadline = Instant::now() + Duration::from_secs(5);
    // The session stays in use only if a person's turn is waiting behind this one.
    let recorded = || {
        session.has_sent_turn()
            || !matches!(state.runs.provider_session(session_id), Ok(Some(record)) if record.state == "active")
    };
    while Instant::now() < deadline && !(!session.is_working_on(run_id) && recorded()) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Serialize)]
struct Background {
    sessions: Vec<SessionRecord>,
    runs: Vec<WokenRun>,
    /// Set while the thread's task waits for a person's answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<serde_json::Value>,
}

/// What a thread's chat cannot learn from the runs it started itself.
async fn thread_background(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
) -> Result<Json<Background>, StatusCode> {
    blocking(move || {
        reap_exited(&state);
        let failed = |_| StatusCode::INTERNAL_SERVER_ERROR;
        let mut sessions = state.runs.provider_sessions().map_err(failed)?;
        sessions.retain(|session| session.thread_id == thread && session.state != "closed");
        let runs = state.runs.woken_runs(&thread).map_err(failed)?;
        let waiting = state
            .runs
            .with_transaction(|tx| Ok::<_, rusqlite::Error>((crate::a2a::human::waiting_on(tx, &thread)?, Vec::new())))
            .map_err(failed)?;
        Ok(Background { sessions, runs, waiting })
    })
    .await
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
        let host = Host {
            state: state.clone(),
            session_id: id.clone(),
            provider_id: current.provider_id.clone(),
        };
        match session.stop_task(&task, &host) {
            Ok(live) => {
                let _ = state.runs.stop_background_task(&id, &task);
                if live.is_empty() {
                    end(&state, &id, "idle", "stopped");
                } else {
                    let _ = state.runs.release_claimed_session(&id);
                }
            }
            Err(_) => crashed(&state, &id),
        }
        record(&state, &id)
    })
    .await
}
