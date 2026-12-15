//! The routes the grimoire tool script calls for `start_service` and its siblings,
//! behind a thread's key. The project a service belongs to is the thread's, never an argument.

use crate::inbox_tools::{blocking, internal, project_of};
use crate::services::StartRequest;
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// The routes the plugin calls, behind Core's token: a person's view of a project's services.
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/projects/{project}/services", get(list))
        .route("/projects/{project}/services/{name}/stop", post(stop_named))
}

async fn list(State(state): State<Arc<AppState>>, Path(project): Path<String>) -> Result<Json<Value>, StatusCode> {
    blocking(move || state.services.status(&state.runs, &project, None).map(Json).map_err(internal)).await
}

async fn stop_named(
    State(state): State<Arc<AppState>>,
    Path((project, name)): Path<(String, String)>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        state.services.stop_as(&state.runs, &project, &name, "stopped by a person").map(Json).map_err(internal)
    }).await
}

pub(crate) fn tool_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tools/services/start", post(start))
        .route("/tools/services/stop", post(stop))
        .route("/tools/services/status", post(status))
        .route("/tools/services/logs", post(logs))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Maybe {
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tail {
    name: String,
    tail: Option<usize>,
}

fn no_project() -> Value {
    json!({
        "status": "refused",
        "message": "This thread has no project, and services belong to a project.",
    })
}

async fn start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<StartRequest>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (thread, project) = project_of(&state, &headers)?;
        let Some(project) = project else { return Ok(Json(no_project())) };
        state.services.start(&state.runs, &project, &thread, request).map(Json).map_err(internal)
    }).await
}

async fn stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<Named>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (_, project) = project_of(&state, &headers)?;
        let Some(project) = project else { return Ok(Json(no_project())) };
        state.services.stop(&state.runs, &project, &request.name).map(Json).map_err(internal)
    }).await
}

async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<Maybe>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (_, project) = project_of(&state, &headers)?;
        let Some(project) = project else { return Ok(Json(no_project())) };
        state.services.status(&state.runs, &project, request.name.as_deref()).map(Json).map_err(internal)
    }).await
}

async fn logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<Tail>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (_, project) = project_of(&state, &headers)?;
        let Some(project) = project else { return Ok(Json(no_project())) };
        state.services.logs(&state.runs, &project, &request.name, request.tail.unwrap_or(50))
            .map(Json).map_err(internal)
    }).await
}
