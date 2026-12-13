use crate::AppState;
use crate::knowledge::{KnowledgeError, KnowledgeNote};
use axum::extract::rejection::JsonRejection;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/knowledge/notes", get(read_note).put(write_note))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WriteNoteRequest {
    path: String,
    content: String,
    expected_revision: Option<String>,
}

async fn read_note(
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
) -> Result<Json<KnowledgeNote>, Response> {
    let raw_path = extract_path_query(query.as_deref())
        .map_err(|code| (StatusCode::BAD_REQUEST, Json(json!({ "error": code }))).into_response())?;
    if raw_path.contains(&state.token) {
        return Err(
            (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_path" }))).into_response(),
        );
    }
    let result = tokio::task::spawn_blocking(move || state.knowledge.read_note(&raw_path))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    match result {
        Ok(note) => Ok(Json(note)),
        Err(error) => Err(map_knowledge_error(error)),
    }
}

async fn write_note(
    State(state): State<Arc<AppState>>,
    input: Result<Json<WriteNoteRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<KnowledgeNote>), Response> {
    let req = match input {
        Ok(Json(req)) => req,
        Err(_) => {
            return Err(
                (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_json" }))).into_response(),
            );
        }
    };
    if req.path.contains(&state.token) || req.content.contains(&state.token) {
        return Err(
            (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_payload" }))).into_response(),
        );
    }
    if let Some(ref rev) = req.expected_revision {
        if rev.is_empty() || rev.len() > 128 || rev.contains(&state.token) {
            return Err(
                (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_revision" })))
                    .into_response(),
            );
        }
    }

    let result = tokio::task::spawn_blocking(move || {
        state
            .knowledge
            .write_note(&req.path, &req.content, req.expected_revision.as_deref())
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;

    match result {
        Ok((created, note)) => {
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((status, Json(note)))
        }
        Err(error) => Err(map_knowledge_error(error)),
    }
}

fn map_knowledge_error(error: KnowledgeError) -> Response {
    match error {
        KnowledgeError::BadRequest(code) => {
            (StatusCode::BAD_REQUEST, Json(json!({ "error": code }))).into_response()
        }
        KnowledgeError::Forbidden(code) => {
            (StatusCode::FORBIDDEN, Json(json!({ "error": code }))).into_response()
        }
        KnowledgeError::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "note_not_found" })),
        )
            .into_response(),
        KnowledgeError::Conflict { current_revision } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "revision_conflict",
                "currentRevision": current_revision,
            })),
        )
            .into_response(),
        KnowledgeError::Io => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn extract_path_query(query: Option<&str>) -> Result<String, &'static str> {
    let mut matches = query.unwrap_or_default().split('&').filter_map(|part| {
        let (key, value) = part.split_once('=')?;
        (key == "path").then_some(value)
    });
    let encoded = matches.next().ok_or("missing_path")?;
    if matches.next().is_some() {
        return Err("duplicate_path");
    }
    percent_decode(encoded).ok_or("invalid_percent_encoding")
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_digit(bytes[i + 1])?;
            let lo = hex_digit(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
