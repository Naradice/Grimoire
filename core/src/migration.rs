use crate::AppState;
use crate::runs::Runs;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use rusqlite::{TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;

const VALID_RUN_STATUSES: [&str; 9] = [
    "queued",
    "starting",
    "running",
    "waiting_child",
    "waiting_human",
    "finalizing",
    "completed",
    "cancelled",
    "failed",
];

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/migration/import", post(import_legacy))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ImportRequest {
    #[serde(default)]
    pub threads: Vec<LegacyThread>,
    #[serde(default)]
    pub inbox: Vec<LegacyInboxItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LegacyThread {
    pub id: String,
    pub parent_thread_id: Option<String>,
    #[serde(default)]
    pub runs: Vec<LegacyRun>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LegacyRun {
    pub id: String,
    pub status: Option<String>,
    pub provider_id: Option<String>,
    pub session_id: Option<String>,
    pub permission_mode: Option<String>,
    pub error_message: Option<String>,
    pub output_text: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LegacyInboxItem {
    pub external_id: String,
    pub thread_id: String,
    pub question: String,
    pub answer: Option<String>,
    pub revision: Option<i64>,
    pub status: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportSummary {
    pub threads_imported: usize,
    pub threads_skipped: usize,
    pub runs_imported: usize,
    pub runs_skipped: usize,
    pub inbox_imported: usize,
    pub inbox_skipped: usize,
}

pub(crate) enum ImportError {
    BadRequest(&'static str),
    Database,
}

impl From<rusqlite::Error> for ImportError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

async fn import_legacy(
    State(state): State<Arc<AppState>>,
    input: Result<Json<ImportRequest>, JsonRejection>,
) -> Result<Json<ImportSummary>, Response> {
    let req = match input {
        Ok(Json(req)) => req,
        Err(_) => {
            return Err(
                (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_json" }))).into_response(),
            );
        }
    };
    validate_request(&req, &state.token).map_err(|code| {
        (StatusCode::BAD_REQUEST, Json(json!({ "error": code }))).into_response()
    })?;

    let result = tokio::task::spawn_blocking(move || state.runs.import_legacy(&req))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;

    match result {
        Ok(summary) => Ok(Json(summary)),
        Err(ImportError::BadRequest(code)) => {
            Err((StatusCode::BAD_REQUEST, Json(json!({ "error": code }))).into_response())
        }
        Err(ImportError::Database) => Err(StatusCode::INTERNAL_SERVER_ERROR.into_response()),
    }
}

fn validate_request(req: &ImportRequest, token: &str) -> Result<(), &'static str> {
    if req.threads.len() > 10_000 || req.inbox.len() > 10_000 {
        return Err("batch_too_large");
    }
    for thread in &req.threads {
        check_id(&thread.id, token)?;
        if let Some(ref parent) = thread.parent_thread_id {
            check_id(parent, token)?;
            if parent == &thread.id {
                return Err("self_parent_thread");
            }
        }
        for run in &thread.runs {
            check_id(&run.id, token)?;
            if let Some(ref status) = run.status {
                if !VALID_RUN_STATUSES.contains(&status.as_str()) {
                    return Err("invalid_run_status");
                }
            }
            if let Some(ref provider) = run.provider_id {
                check_id(provider, token)?;
            }
            if let Some(ref session) = run.session_id {
                check_optional_text(session, 256, token)?;
            }
            if let Some(ref perm) = run.permission_mode {
                check_optional_text(perm, 64, token)?;
            }
            if let Some(ref err) = run.error_message {
                check_optional_text(err, 4096, token)?;
            }
            if let Some(ref out) = run.output_text {
                if out.len() > 1_048_576 || out.contains(token) {
                    return Err("invalid_output_text");
                }
            }
        }
    }
    for item in &req.inbox {
        check_id(&item.external_id, token)?;
        check_id(&item.thread_id, token)?;
        if item.question.trim().is_empty()
            || item.question.len() > 4096
            || item.question.contains(token)
        {
            return Err("invalid_inbox_question");
        }
        if let Some(ref answer) = item.answer {
            if answer.trim().is_empty() || answer.len() > 4096 || answer.contains(token) {
                return Err("invalid_inbox_answer");
            }
        }
        if let Some(rev) = item.revision {
            if rev < 1 {
                return Err("invalid_inbox_revision");
            }
        }
        if let Some(ref status) = item.status {
            if status != "open" && status != "answered" {
                return Err("invalid_inbox_status");
            }
            if status == "answered" && item.answer.is_none() {
                return Err("missing_inbox_answer");
            }
            if status == "open" && item.answer.is_some() {
                return Err("unexpected_inbox_answer");
            }
        }
    }
    Ok(())
}

fn check_id(id: &str, token: &str) -> Result<(), &'static str> {
    if id.is_empty()
        || id.len() > 128
        || id.contains(token)
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
    {
        return Err("invalid_identifier");
    }
    Ok(())
}

fn check_optional_text(text: &str, max_len: usize, token: &str) -> Result<(), &'static str> {
    if text.len() > max_len || text.contains(token) {
        return Err("invalid_field");
    }
    Ok(())
}

impl Runs {
    pub(crate) fn import_legacy(&self, req: &ImportRequest) -> Result<ImportSummary, ImportError> {
        let mut connection = self.connection.lock().unwrap();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut summary = ImportSummary {
            threads_imported: 0,
            threads_skipped: 0,
            runs_imported: 0,
            runs_skipped: 0,
            inbox_imported: 0,
            inbox_skipped: 0,
        };

        // Insert threads in topological order so parent_thread_id foreign keys are satisfied.
        let mut remaining: Vec<&LegacyThread> = req.threads.iter().collect();
        let mut known_threads: HashSet<String> = {
            let mut stmt = tx.prepare("SELECT id FROM threads")?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<HashSet<_>>>()?;
            rows
        };

        while !remaining.is_empty() {
            let mut progressed = false;
            let mut next_remaining = Vec::new();
            for thread in remaining {
                let parent_ready = match &thread.parent_thread_id {
                    None => true,
                    Some(parent) => known_threads.contains(parent),
                };
                if parent_ready {
                    let changed = tx.execute(
                        "INSERT INTO threads (id, parent_thread_id) VALUES (?1, ?2)
                         ON CONFLICT(id) DO NOTHING",
                        params![thread.id, thread.parent_thread_id],
                    )?;
                    if changed == 1 {
                        summary.threads_imported += 1;
                    } else {
                        summary.threads_skipped += 1;
                    }
                    known_threads.insert(thread.id.clone());
                    progressed = true;
                } else {
                    next_remaining.push(thread);
                }
            }
            if !progressed {
                return Err(ImportError::BadRequest("unresolved_parent_thread"));
            }
            remaining = next_remaining;
        }

        for thread in &req.threads {
            for run in &thread.runs {
                let status = run.status.as_deref().unwrap_or("completed");
                let changed = tx.execute(
                    "INSERT INTO runs (
                        id, thread_id, status, provider_id, session_id,
                        permission_mode, error_message, output_text
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(id) DO NOTHING",
                    params![
                        run.id,
                        thread.id,
                        status,
                        run.provider_id,
                        run.session_id,
                        run.permission_mode,
                        run.error_message,
                        run.output_text,
                    ],
                )?;
                if changed == 1 {
                    summary.runs_imported += 1;
                } else {
                    summary.runs_skipped += 1;
                }
            }
        }

        for item in &req.inbox {
            if !known_threads.contains(&item.thread_id) {
                return Err(ImportError::BadRequest("unknown_inbox_thread"));
            }
            let status = match &item.status {
                Some(status) => status.as_str(),
                None if item.answer.is_some() => "answered",
                None => "open",
            };
            let revision = item.revision.unwrap_or(if status == "answered" { 2 } else { 1 });
            let changed = tx.execute(
                "INSERT INTO local_inbox (
                    external_id, thread_id, question, answer, revision, status
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(external_id) DO NOTHING",
                params![
                    item.external_id,
                    item.thread_id,
                    item.question,
                    item.answer,
                    revision,
                    status,
                ],
            )?;
            if changed == 1 {
                summary.inbox_imported += 1;
            } else {
                summary.inbox_skipped += 1;
            }
        }

        tx.commit()?;
        Ok(summary)
    }
}
