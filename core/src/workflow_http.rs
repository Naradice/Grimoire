use crate::profiles_http::map_profile_error;
use crate::{AppState, database_call, delivery::Intent, runs::{RunState, ThreadRun}, workflow::{self, Question}};
use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/fixtures/threads/{thread}/children", post(spawn_child))
        .route("/fixtures/threads/{thread}/children/{run}/advance", post(advance_child))
        .route("/fixtures/threads/{thread}/children/{run}/complete", post(complete_child))
        .route("/fixtures/threads/{thread}/inbox", get(inbox).post(ask))
        .route("/fixtures/threads/{thread}/inbox/{id}/answer", post(answer))
        .route("/fixtures/threads/{thread}/deliveries", get(deliveries))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpawnChildRequest {
    operation_id: String,
    role_id: Option<String>,
    profile_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Operation {
    operation_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ask {
    operation_id: String,
    question: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Answer {
    operation_id: String,
    expected_revision: i64,
    answer: String,
}

async fn spawn_child(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    input: Result<Json<SpawnChildRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ThreadRun>), Response> {
    let input = payload(input).map_err(IntoResponse::into_response)?;
    check_operation(&state, &input.operation_id).map_err(IntoResponse::into_response)?;
    if let Some(ref role_id) = input.role_id {
        check_operation(&state, role_id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref profile_id) = input.profile_id {
        check_operation(&state, profile_id).map_err(IntoResponse::into_response)?;
    }
    tokio::task::spawn_blocking(move || {
        state.runs.spawn_child_with_options(
            &state.providers,
            &thread,
            &input.operation_id,
            input.role_id.as_deref(),
            input.profile_id.as_deref(),
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map(created)
    .map_err(map_profile_error)
}

async fn advance_child(
    State(state): State<Arc<AppState>>,
    Path((thread, run)): Path<(String, String)>,
) -> Result<Json<RunState>, StatusCode> {
    database_call(move || state.runs.advance_child(&thread, &run))
        .await?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn complete_child(
    State(state): State<Arc<AppState>>,
    Path((thread, run)): Path<(String, String)>,
    input: Result<Json<Operation>, JsonRejection>,
) -> Result<Json<RunState>, StatusCode> {
    let input = payload(input)?;
    check_operation(&state, &input.operation_id)?;
    workflow_call(move || state.runs.complete_child(&thread, &run, &input.operation_id, state.delivery_backend))
        .await
        .map(Json)
}

async fn ask(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    input: Result<Json<Ask>, JsonRejection>,
) -> Result<(StatusCode, Json<Question>), StatusCode> {
    let input = payload(input)?;
    check_operation(&state, &input.operation_id)?;
    check_text(&state, &input.question)?;
    workflow_call(move || state.runs.ask(&thread, &input.operation_id, &input.question))
        .await
        .map(created)
}

async fn answer(
    State(state): State<Arc<AppState>>,
    Path((thread, id)): Path<(String, String)>,
    input: Result<Json<Answer>, JsonRejection>,
) -> Result<Json<Question>, StatusCode> {
    let input = payload(input)?;
    check_operation(&state, &input.operation_id)?;
    check_text(&state, &input.answer)?;
    workflow_call(move || state.runs.answer(
        &thread, &id, &input.operation_id, input.expected_revision, &input.answer, state.delivery_backend,
    )).await.map(Json)
}

async fn inbox(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
) -> Result<Json<Vec<Question>>, StatusCode> {
    workflow_call(move || state.runs.inbox(&thread)).await.map(Json)
}

async fn deliveries(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
) -> Result<Json<Vec<Intent>>, StatusCode> {
    workflow_call(move || state.runs.deliveries(&thread)).await.map(Json)
}

fn payload<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, StatusCode> {
    input.map(|Json(value)| value).map_err(|_| StatusCode::BAD_REQUEST)
}

fn check_operation(state: &AppState, id: &str) -> Result<(), StatusCode> {
    if id.is_empty() || id.len() > 128 || id.contains(&state.token)
        || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn check_text(state: &AppState, text: &str) -> Result<(), StatusCode> {
    if text.trim().is_empty() || text.len() > 4096 || text.contains(&state.token) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn created<T>((created, result): (bool, T)) -> (StatusCode, Json<T>) {
    (if created { StatusCode::CREATED } else { StatusCode::OK }, Json(result))
}

async fn workflow_call<T: Send + 'static>(
    call: impl FnOnce() -> workflow::Result<T> + Send + 'static,
) -> Result<T, StatusCode> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|error| match error {
            workflow::Error::NotFound => StatusCode::NOT_FOUND,
            workflow::Error::Conflict => StatusCode::CONFLICT,
            workflow::Error::Database => StatusCode::INTERNAL_SERVER_ERROR,
        })
}
