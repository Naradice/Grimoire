//! The A2A 1.0 HTTP+JSON binding, on its own listener. Core's own API is not on it, and Core's token
//! and thread keys open nothing here. What leaves through it is built field by field: nothing of a
//! task's metadata, of the person's messages or of another client's work is in it.

use super::operator::token_hash;
use super::{Publication, agent_for, audit, limit, client_agent, context_of, directed, publication, served_agent, thread_agent};
use crate::AppState;
use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, A2aError, Ctx, Mechanism, NewTask, Remote, TaskFilter};
use crate::a2a::model::{Message, rfc3339};
use crate::events::DurableEvent;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_BODY: usize = 256 * 1024;
const MAX_TEXT: usize = 32 * 1024;
/// Messages of the client on one task, the first included.
const MAX_MESSAGES: i64 = 20;
/// Requests that stay open (blocking sends and streams) at once.
const MAX_WAITING: usize = 32;
const LONGEST_WAIT: Duration = Duration::from_secs(10 * 60);
const LOOK_EVERY: Duration = Duration::from_millis(500);

static WAITING: AtomicUsize = AtomicUsize::new(0);

/// `base` is the address clients reach the listener at, as published in the cards.
pub(crate) fn router(state: Arc<AppState>, base: String) -> Router {
    let base: Arc<str> = base.trim_end_matches('/').into();
    let listed = base.clone();
    Router::new()
        // A Grimoire extension, not A2A: what this Core serves to the asking client.
        .route(
            "/agents",
            get(move |State(state): State<Arc<AppState>>, headers: HeaderMap| directory(state, headers, listed.clone())),
        )
        .route(
            "/agents/{name}/.well-known/agent-card.json",
            get(move |State(state): State<Arc<AppState>>, Path(name): Path<String>| card(state, name, base.clone())),
        )
        .route("/agents/{name}/message:send", post(send))
        .route("/agents/{name}/message:stream", post(stream))
        .route("/agents/{name}/tasks", get(list))
        .route("/agents/{name}/tasks/{id}", get(read).post(act))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        // What the person's secretary asks, under its grant. Not A2A.
        .merge(super::secretary::http::routes())
        .with_state(state)
}

// ---- Errors -------------------------------------------------------------------------------

struct Refusal {
    status: StatusCode,
    reason: &'static str,
    message: String,
    /// What the audit calls it, where the status does not say enough.
    audit: Option<&'static str>,
    /// One of Core's codes, told to the client beside the A2A reason.
    why: Option<&'static str>,
}

impl Refusal {
    fn audited(mut self, outcome: &'static str) -> Self {
        self.audit = Some(outcome);
        self
    }

    fn outcome(&self) -> &'static str {
        self.audit.unwrap_or(match self.status {
            StatusCode::BAD_REQUEST => "refused_invalid",
            StatusCode::NOT_FOUND => "refused_not_admitted",
            StatusCode::CONFLICT => "refused_other_content",
            StatusCode::TOO_MANY_REQUESTS => "refused_budget",
            StatusCode::SERVICE_UNAVAILABLE => "refused_not_taking",
            _ => "failed",
        })
    }
}

fn refusal(status: StatusCode, reason: &'static str, message: &str) -> Refusal {
    Refusal { status, reason, message: message.to_owned(), audit: None, why: None }
}

fn invalid(message: &str) -> Refusal {
    refusal(StatusCode::BAD_REQUEST, "INVALID_PARAMS", message)
}

fn missing() -> Refusal {
    refusal(StatusCode::NOT_FOUND, "TASK_NOT_FOUND", "There is no such task.")
}

fn broken() -> Refusal {
    refusal(StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR", "The request could not be handled.")
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = match self.status {
            StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
            StatusCode::NOT_FOUND => "NOT_FOUND",
            StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
            StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
            StatusCode::INTERNAL_SERVER_ERROR => "INTERNAL",
            _ => "FAILED_PRECONDITION",
        };
        let mut body = json!({ "error": {
            "code": self.status.as_u16(),
            "status": status,
            "message": self.message,
            "details": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": self.reason,
                "domain": "a2a-protocol.org",
            }],
        }});
        if let Some(why) = self.why {
            body["error"]["details"][0]["metadata"] = json!({ "grimoire.reason": why });
        }
        let mut response = a2a_json(&body);
        *response.status_mut() = self.status;
        if self.status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
        }
        response
    }
}

fn a2a_json(body: &Value) -> Response {
    ([(header::CONTENT_TYPE, "application/a2a+json")], body.to_string()).into_response()
}

// ---- Who is calling -------------------------------------------------------------------------

#[derive(Clone)]
struct Caller {
    client: String,
    publication: String,
    /// Of the token the request came with: a token replaced since is no longer this caller.
    token: String,
}

impl Caller {
    fn requester(&self) -> String {
        client_agent(&self.client)
    }

    fn assignee(&self) -> String {
        served_agent(&self.client, &self.publication)
    }

    /// The context Core keeps for this client's name for one. Each client and publication has names
    /// of its own, so that no answer depends on what another of them uses.
    fn context(&self, external: &str) -> String {
        context_of(&self.client, &self.publication, external)
    }
}

/// The name its client knows a task's context by.
fn external_context(tx: &Transaction<'_>, context: &str) -> rusqlite::Result<String> {
    let found: Option<String> = tx
        .query_row("SELECT external FROM served_contexts WHERE context_id = ?1", [context], |r| r.get(0))
        .optional()?;
    Ok(found.unwrap_or_else(|| context.to_owned()))
}

async fn blocking<T: Send + 'static>(
    state: &Arc<AppState>,
    work: impl FnOnce(&AppState) -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || work(&state)).await.map_err(|_| broken())?
}

fn with<T>(
    state: &AppState,
    work: impl FnOnce(&Transaction<'_>, &mut Vec<DurableEvent>) -> Result<Result<T, Refusal>, A2aError>,
) -> Result<T, Refusal> {
    state
        .runs
        .with_transaction(|tx| {
            let mut feed = Vec::new();
            let answer = work(tx, &mut feed)?;
            Ok::<_, A2aError>((answer, feed))
        })
        .map_err(|error| match error {
            A2aError::NotFound | A2aError::Denied => missing(),
            A2aError::NotCancelable => {
                refusal(StatusCode::BAD_REQUEST, "TASK_NOT_CANCELABLE", "The task has already ended.")
            }
            A2aError::Unsupported(_) => refusal(StatusCode::BAD_REQUEST, "UNSUPPORTED_OPERATION", "The task has ended."),
            A2aError::Invalid(_) => invalid("The request was not accepted."),
            _ => broken(),
        })?
}

/// Why the caller may not, as things are now, or nothing. Asked in the transaction that does what was
/// asked, so that a token replaced or revoked, or a publication withdrawn, stops it there. An agent
/// that is not published and one this client may not call look the same.
fn refused_now(tx: &Transaction<'_>, caller: &Caller) -> rusqlite::Result<Option<Refusal>> {
    let allowed: Option<String> = tx
        .query_row(
            "SELECT publications_json FROM served_clients WHERE name = ?1 AND token_hash = ?2 AND status = 'active'",
            [&caller.client, &caller.token],
            |r| r.get(0),
        )
        .optional()?;
    let Some(allowed) = allowed else { return Ok(Some(unauthenticated())) };
    let allowed: Vec<String> = serde_json::from_str(&allowed).unwrap_or_default();
    if !allowed.contains(&caller.publication) || publication(tx, &caller.publication)?.is_none() {
        return Ok(Some(refusal(StatusCode::NOT_FOUND, "UNSUPPORTED_OPERATION", "There is no such agent.")));
    }
    Ok(None)
}

/// `with`, for what a client asked: nothing is done for one that may no longer ask.
fn with_caller<T>(
    state: &AppState, caller: &Caller,
    work: impl FnOnce(&Transaction<'_>, &mut Vec<DurableEvent>) -> Result<Result<T, Refusal>, A2aError>,
) -> Result<T, Refusal> {
    with(state, |tx, feed| match refused_now(tx, caller)? {
        Some(refused) => Ok(Err(refused)),
        None => work(tx, feed),
    })
}

fn unauthenticated() -> Refusal {
    refusal(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED", "A valid bearer token is required.")
}

/// The client the request's token belongs to, and the token's hash.
async fn client_of(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(String, String), Refusal> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty() && token.len() <= 128)
        .map(|(_, token)| token_hash(token))
        .ok_or_else(unauthenticated)?;
    blocking(state, move |state| {
        with(state, |tx, _| {
            let found: Option<String> = tx
                .query_row(
                    "SELECT name FROM served_clients WHERE token_hash = ?1 AND status = 'active'",
                    [&token],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(match found {
                Some(client) => Ok((client, token)),
                None => Err(unauthenticated()),
            })
        })
    })
    .await
}

/// The client of the request's token, where it may call this agent.
async fn caller(state: &Arc<AppState>, headers: &HeaderMap, name: String) -> Result<Caller, Refusal> {
    let (client, token) = client_of(state, headers).await?;
    let version = headers.get("a2a-version").and_then(|value| value.to_str().ok()).unwrap_or("0.3");
    if !version.starts_with("1.") {
        return Err(refusal(StatusCode::BAD_REQUEST, "VERSION_NOT_SUPPORTED", "This server speaks A2A 1.0."));
    }
    let caller = Caller { client, publication: name, token };
    let asking = caller.clone();
    blocking(state, move |state| with_caller(state, &asking, |_, _| Ok(Ok(())))).await?;
    Ok(caller)
}

async fn directory(state: Arc<AppState>, headers: HeaderMap, base: Arc<str>) -> Result<Response, Refusal> {
    let (client, token) = client_of(&state, &headers).await?;
    let found = blocking(&state, move |state| {
        with(state, |tx, _| {
            // Read with the token in the same transaction: one replaced since lists nothing.
            let allowed: Option<String> = tx
                .query_row(
                    "SELECT publications_json FROM served_clients
                      WHERE name = ?1 AND token_hash = ?2 AND status = 'active'",
                    [&client, &token],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(allowed) = allowed else { return Ok(Err(unauthenticated())) };
            let allowed: Vec<String> = serde_json::from_str(&allowed).unwrap_or_default();
            let mut found = Vec::new();
            for name in &allowed {
                if let Some(published) = publication(tx, name)? {
                    found.push(json!({
                        "name": published.name,
                        "description": published.description,
                        "cardUrl": format!("{base}/agents/{}/.well-known/agent-card.json", published.name),
                    }));
                }
            }
            Ok(Ok(found))
        })
    })
    .await?;
    Ok(a2a_json(&json!({ "agents": found })))
}

// ---- What a client is shown -----------------------------------------------------------------

/// Core's own credential is never in an answer, whatever an agent wrote.
pub(super) fn scrubbed(value: Value, secret: &str) -> Value {
    match value {
        Value::String(text) if !secret.is_empty() && text.contains(secret) => {
            Value::String(text.replace(secret, "[removed]"))
        }
        Value::Array(items) => Value::Array(items.into_iter().map(|v| scrubbed(v, secret)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, scrubbed(v, secret))).collect()),
        other => other,
    }
}

fn parts_of(parts: &[crate::a2a::model::Part]) -> Vec<Value> {
    parts
        .iter()
        .map(|part| {
            let mut part = part.clone();
            part.metadata = None;
            json!(part)
        })
        .collect()
}

fn message_view(message: &Message, task: &str, context: &str, from_client: bool) -> Value {
    json!({
        "messageId": message.message_id,
        "taskId": task,
        "contextId": context,
        "role": if from_client { "ROLE_USER" } else { "ROLE_AGENT" },
        "parts": parts_of(&message.parts),
    })
}

/// The task as its client sees it, or nothing where it is not this client's task with this agent.
fn view(
    tx: &Transaction<'_>, caller: &Caller, id: &str, history: Option<i64>, artifacts: bool,
) -> Result<Option<Value>, A2aError> {
    let row = match manager::read_task(tx, id) {
        Ok(row) => row,
        Err(A2aError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let requester = caller.requester();
    if row.requester_agent.as_deref() != Some(&requester) {
        return Ok(None);
    }
    let context = external_context(tx, &row.context_id)?;
    let targeted = is_targeted(tx, caller)?;
    // A named thread's agent is not the client's own: its tasks are told apart by the context instead.
    let assignee = if targeted {
        match row.assignee_agent.clone().filter(|_| caller.context(&context) == row.context_id) {
            Some(agent) => agent,
            None => return Ok(None),
        }
    } else {
        let served = caller.assignee();
        if row.assignee_agent.as_deref() != Some(&served) {
            return Ok(None);
        }
        served
    };
    let task = manager::get_task(tx, id, Some(0), artifacts)?;
    let mut status = json!({ "state": row.state.as_str(), "timestamp": rfc3339(row.state_changed_ms) });
    // Only what the agent itself said with its latest report. Core's and the person's notes stay here.
    let said: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT source, json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind = 'status_update' ORDER BY rowid DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((source, Some(text))) = said
        && source == assignee
        && let Ok(message) = serde_json::from_str::<Message>(&text)
    {
        status["message"] = message_view(&message, id, &context, false);
    }
    let mut out = json!({ "id": id, "contextId": context, "status": status });
    if targeted {
        // When it was taken, by this Core's clock: what tells an old instruction from a new one.
        out["metadata"] = json!({ "grimoire.sentAt": rfc3339(row.created_ms) });
        // Why it failed, where that is one of Core's codes and nobody's words.
        if let Some(why) = row.failure_reason.as_deref()
            && why.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        {
            out["metadata"]["grimoire.failureReason"] = json!(why);
        }
    }
    if !task.artifacts.is_empty() {
        out["artifacts"] = task
            .artifacts
            .iter()
            .map(|artifact| {
                let mut shown = json!({ "artifactId": artifact.artifact_id, "parts": parts_of(&artifact.parts) });
                if let Some(name) = &artifact.name {
                    shown["name"] = json!(name);
                }
                if let Some(description) = &artifact.description {
                    shown["description"] = json!(description);
                }
                shown
            })
            .collect();
    }
    if history != Some(0) {
        let mut said: Vec<Value> = tx
            .prepare(
                "SELECT source, json_extract(payload_json, '$.message') FROM task_events
                  WHERE task_id = ?1 AND kind IN ('message', 'status_update') AND source IN (?2, ?3)
                    AND json_extract(payload_json, '$.message') IS NOT NULL
                  ORDER BY rowid",
            )?
            .query_map(params![id, requester, assignee], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(source, text)| {
                let message = serde_json::from_str::<Message>(&text).ok()?;
                Some(message_view(&message, id, &context, source == requester))
            })
            .collect();
        if let Some(limit) = history.and_then(|n| usize::try_from(n).ok()) {
            said.drain(..said.len().saturating_sub(limit));
        }
        out["history"] = Value::Array(said);
    }
    Ok(Some(out))
}

async fn shown(state: &Arc<AppState>, caller: &Caller, id: String, history: Option<i64>) -> Result<Value, Refusal> {
    let caller = caller.clone();
    blocking(state, move |state| {
        let found = with_caller(state, &caller, |tx, _| Ok(view(tx, &caller, &id, history, true)?.ok_or_else(missing)))?;
        Ok(scrubbed(found, &state.token))
    })
    .await
}

/// Whether the publication the caller asks names a thread.
fn is_targeted(tx: &Transaction<'_>, caller: &Caller) -> rusqlite::Result<bool> {
    Ok(publication(tx, &caller.publication)?.is_some_and(|published| published.target_thread.is_some()))
}

// ---- Taking a message -----------------------------------------------------------------------

struct Sent {
    task_id: String,
    wait: bool,
    history: Option<i64>,
}

/// An id of the client's, as Core will take it.
fn safe(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

fn read_message(body: &[u8]) -> Result<(Value, Value), Refusal> {
    let request: Value = serde_json::from_slice(body).map_err(|_| invalid("The body is not JSON."))?;
    let message = request["message"].clone();
    let parts = message["parts"].as_array().ok_or_else(|| invalid("A message needs parts."))?;
    let mut kept = Vec::new();
    let mut size = 0;
    for part in parts {
        let taken = if let Some(text) = part["text"].as_str() {
            json!({ "text": text })
        } else if !part["data"].is_null() {
            json!({ "data": part["data"] })
        } else {
            return Err(refusal(StatusCode::BAD_REQUEST, "CONTENT_TYPE_NOT_SUPPORTED", "Only text and data parts are taken."));
        };
        size += taken.to_string().len();
        kept.push(taken);
    }
    if kept.is_empty() || size > MAX_TEXT {
        return Err(invalid("A message holds 1 byte to 32 KiB."));
    }
    let id = message["messageId"].as_str().filter(|id| safe(id)).ok_or_else(|| invalid("messageId"))?;
    let mut clean = json!({ "messageId": id, "role": "ROLE_USER", "parts": kept });
    for key in ["taskId", "contextId"] {
        match message[key].as_str() {
            None | Some("") => {}
            Some(value) if safe(value) => clean[key] = json!(value),
            Some(_) => return Err(invalid(key)),
        }
    }
    let configuration = request["configuration"].clone();
    if !configuration["taskPushNotificationConfig"].is_null() {
        return Err(refusal(
            StatusCode::BAD_REQUEST, "PUSH_NOTIFICATION_NOT_SUPPORTED", "Push notifications are not supported.",
        ));
    }
    Ok((clean, configuration))
}

fn not_taking() -> Refusal {
    refusal(StatusCode::SERVICE_UNAVAILABLE, "UNSUPPORTED_OPERATION", "Tasks are not being taken.")
}

fn thread_blocked(why: &'static str) -> Refusal {
    let limited = why == limit::UNSET || why == limit::NOT_ENFORCED;
    let mut refused = refusal(
        StatusCode::SERVICE_UNAVAILABLE, "UNSUPPORTED_OPERATION", "The thread cannot take messages from outside now.",
    )
    .audited(if limited { "refused_limit" } else { "refused_thread" });
    refused.why = Some(why);
    refused
}

/// Whether `message` is not what was already taken under its `messageId` for this task. Nothing
/// taken before under that id is no conflict.
pub(super) fn other_content(tx: &Transaction<'_>, task: &str, requester: &str, message: &Message) -> Result<bool, A2aError> {
    let taken: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind = 'message' AND source = ?2
                AND json_extract(payload_json, '$.message.messageId') = ?3",
            params![task, requester, message.message_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(taken) = taken else { return Ok(false) };
    let taken: Message = serde_json::from_str(&taken).map_err(|_| A2aError::Invalid("message"))?;
    if json!(taken.parts) != json!(message.parts) {
        return Ok(true);
    }
    let context = manager::read_task(tx, task)?.context_id;
    Ok(message.context_id.as_deref().is_some_and(|said| said != context))
}

fn conflict() -> Refusal {
    refusal(StatusCode::CONFLICT, "INVALID_PARAMS", "This messageId was used for another message.")
}

/// Starts a task, or says more to one. The same `messageId` from the same client makes one task.
/// Without a `scheduler` nothing new is taken, and a message taken before is still answered with its task.
fn take(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, caller: &Caller, mut said: Value, scheduler: bool, blocked: Option<&'static str>,
) -> Result<Result<(String, &'static str), Refusal>, A2aError> {
    let requester = caller.requester();
    let message_id = said["messageId"].as_str().unwrap_or_default().to_owned();
    let existing = said["taskId"].as_str().map(str::to_owned);
    said["metadata"] = json!({ "grimoire.intent": "instruction" });
    let external = said["contextId"].as_str().map(str::to_owned);
    if let Some(external) = &external {
        said["contextId"] = json!(caller.context(external));
    }
    let message: Message = serde_json::from_value(said.clone()).map_err(|_| A2aError::Invalid("message"))?;
    let targeted = is_targeted(tx, caller)?;
    if let Some(id) = existing {
        if view(tx, caller, &id, Some(0), false)?.is_none() {
            return Ok(Err(missing().audited("refused_no_task")));
        }
        if targeted && other_content(tx, &id, &requester, &message)? {
            return Ok(Err(conflict()));
        }
        if !scheduler {
            if !manager::has_message(tx, &id, &message_id, &requester)? {
                return Ok(Err(not_taking()));
            }
            let context = manager::read_task(tx, &id)?.context_id;
            if message.context_id.is_some_and(|said| said != context) {
                return Err(A2aError::Invalid("contextId does not match"));
            }
            // It adds nothing, so neither the limit on messages nor the task's end refuses it.
            return Ok(Ok((id, "repeated")));
        }
        // Each message can cost a turn: the number a client may add to one task is part of the budget.
        let said: i64 = tx.query_row(
            "SELECT COUNT(*) FROM task_events WHERE task_id = ?1 AND kind = 'message' AND source = ?2",
            params![id, requester],
            |r| r.get(0),
        )?;
        if said >= MAX_MESSAGES {
            return Ok(Err(refusal(
                StatusCode::TOO_MANY_REQUESTS, "UNSUPPORTED_OPERATION", "The task has taken all the messages it may.",
            ).audited("refused_message_limit")));
        }
        let repeated = manager::has_message(tx, &id, &message_id, &requester)?;
        if let Some(why) = blocked.filter(|_| !repeated) {
            return Ok(Err(thread_blocked(why)));
        }
        manager::send_message(tx, ctx, &id, message, &requester, &Remote::default())?;
        return Ok(Ok((id, if repeated { "repeated" } else { "follow_up" })));
    }
    let id = stable_id("task", &["a2a-serve", &caller.client, &caller.publication, &message_id]);
    if view(tx, caller, &id, Some(0), false)?.is_some() {
        if targeted && other_content(tx, &id, &requester, &message)? {
            return Ok(Err(conflict()));
        }
        return Ok(Ok((id, "repeated")));
    }
    if !scheduler {
        return Ok(Err(not_taking()));
    }
    let Some(published) = publication(tx, &caller.publication)? else { return Ok(Err(missing())) };
    if let Some(why) = blocked {
        return Ok(Err(thread_blocked(why)));
    }
    if let Some(refused) = over_budget(tx, caller, &published, ctx.now)? {
        return Ok(Err(refused));
    }
    // Without a name from the client, one is made for it, and can be used again like its own.
    let external = external.unwrap_or_else(|| stable_id("ctx", &["a2a-serve-new", &id]));
    let context = caller.context(&external);
    tx.execute("INSERT OR IGNORE INTO served_contexts (context_id, external) VALUES (?1, ?2)", [&context, &external])?;
    let mut new = NewTask::new(Mechanism::Managed);
    let assignee = match &published.target_thread {
        Some(thread) => {
            // The thread may have been closed or given to nobody since it was named.
            let Some(agent) = thread_agent(tx, thread)? else { return Ok(Err(thread_blocked(super::THREAD_RETIRED))) };
            new.serving_thread = Some(thread.clone());
            agent
        }
        None => agent_for(tx, &caller.client, &published, ctx.now)?,
    };
    new.task_id = Some(id.clone());
    new.context_id = Some(context);
    new.requester_agent = Some(requester);
    new.assignee_agent = Some(assignee);
    new.deadline_at_ms = Some(ctx.now + published.deadline_ms);
    new.message = Some(message);
    manager::create_task(tx, ctx, new)?;
    if published.target_thread.is_some() {
        let Some(limit) = &published.limit else { return Err(A2aError::Invalid("limit")) };
        limit::keep(tx, &id, &published.name, limit)?;
    }
    Ok(Ok((id, "accepted")))
}

fn over_budget(tx: &Transaction<'_>, caller: &Caller, published: &Publication, now: i64) -> rusqlite::Result<Option<Refusal>> {
    let (open, today): (i64, i64) = if published.target_thread.is_some() {
        // The thread's agent does other work too: only what this client sent here is counted.
        let own = directed(tx, &caller.client, &caller.publication)?;
        let open = own.iter().filter(|task| !task.ended).count();
        let today = own.iter().filter(|task| task.created_ms > now - 86_400_000).count();
        (i64::try_from(open).unwrap_or(i64::MAX), i64::try_from(today).unwrap_or(i64::MAX))
    } else { tx.query_row(
        "SELECT COALESCE(SUM(state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED',
                                            'TASK_STATE_REJECTED')), 0),
                COALESCE(SUM(created_ms > ?2), 0)
           FROM tasks WHERE assignee_agent = ?1",
        params![caller.assignee(), now - 86_400_000],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )? };
    let message = if open >= published.max_open {
        "Too many tasks are open. Wait for one to end."
    } else if today >= published.max_per_day {
        "The day's budget of tasks is used up."
    } else {
        return Ok(None);
    };
    Ok(Some(refusal(StatusCode::TOO_MANY_REQUESTS, "UNSUPPORTED_OPERATION", message)))
}

async fn accept(state: &Arc<AppState>, caller: &Caller, body: Bytes) -> Result<Sent, Refusal> {
    let (message, configuration) = read_message(&body)?;
    let caller = caller.clone();
    let history = configuration["historyLength"].as_i64();
    let wait = !configuration["returnImmediately"].as_bool().unwrap_or(false);
    blocking(state, move |state| {
        if message.to_string().contains(&state.token) {
            return Err(invalid("The message was not accepted."));
        }
        if !crate::a2a_service::managed(&state.runs).map_err(|_| broken())?.enabled {
            return Err(not_taking());
        }
        let target = with_caller(state, &caller, |tx, _| {
            Ok(Ok(publication(tx, &caller.publication)?
                .and_then(|published| Some((published.target_thread?, published.limit.is_some())))))
        })?;
        let blocked = match target {
            Some((_, false)) => Some(limit::UNSET),
            Some((thread, true)) => crate::a2a_service::outside_blocked(state, &thread).map_err(|_| broken())?,
            None => None,
        };
        let task_id = with_caller(state, &caller, |tx, feed| {
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            let taken = take(tx, &mut ctx, &caller, message, state.scheduler, blocked)?;
            // In the same transaction: nothing is taken that is not written down.
            if let Ok((id, outcome)) = &taken {
                audit::record(tx, ctx.now, &caller.publication, &caller.client, Some(id), outcome)?;
            }
            // A refusal made nothing: the budget and the context are asked before anything is written.
            feed.append(&mut ctx.feed);
            Ok(taken.map(|(id, _)| id))
        })?;
        Ok(Sent { task_id, wait, history })
    })
    .await
}

/// Writes down a refusal. The request stays refused if that cannot be done.
async fn note_refused(
    state: &Arc<AppState>, client: String, publication: String, task: Option<String>, outcome: &'static str,
) {
    let noted = blocking(state, move |state| {
        with(state, |tx, _| {
            audit::record(tx, crate::a2a::endpoint::now_ms(), &publication, &client, task.as_deref(), outcome)?;
            Ok(Ok(()))
        })
    })
    .await;
    if noted.is_err() {
        eprintln!("Could not record a refused request of an external client.");
    }
}

/// The task a message is about: the one it names, or the one its `messageId` would make.
fn task_asked(client: &str, publication: &str, body: &[u8]) -> Option<String> {
    let request: Value = serde_json::from_slice(body).ok()?;
    let message = &request["message"];
    match message["taskId"].as_str() {
        Some(id) => Some(id.to_owned()),
        None => Some(stable_id("task", &["a2a-serve", client, publication, message["messageId"].as_str()?])),
    }
}

/// `caller` for a request that asks for something to be done: a client refused here is written down.
async fn asking(
    state: &Arc<AppState>, headers: &HeaderMap, name: String, task: impl FnOnce(&str) -> Option<String>,
) -> Result<Caller, Refusal> {
    match caller(state, headers, name.clone()).await {
        Ok(caller) => Ok(caller),
        Err(refused) => {
            // A token that names no client leaves nobody to write down.
            if let Ok((client, _)) = client_of(state, headers).await {
                let task = task(&client);
                note_refused(state, client, name, task, refused.outcome()).await;
            }
            Err(refused)
        }
    }
}

/// `accept`, with what it refuses written down.
async fn admit(state: &Arc<AppState>, caller: &Caller, body: Bytes) -> Result<Sent, Refusal> {
    let task = task_asked(&caller.client, &caller.publication, &body);
    match accept(state, caller, body).await {
        Ok(sent) => Ok(sent),
        Err(refused) => {
            note_refused(state, caller.client.clone(), caller.publication.clone(), task, refused.outcome()).await;
            Err(refused)
        }
    }
}

/// A place among the requests that stay open, given back when dropped.
struct Waiting;

impl Waiting {
    fn take() -> Result<Self, Refusal> {
        if WAITING.fetch_add(1, Ordering::SeqCst) >= MAX_WAITING {
            WAITING.fetch_sub(1, Ordering::SeqCst);
            return Err(refusal(StatusCode::TOO_MANY_REQUESTS, "UNSUPPORTED_OPERATION", "Too many requests are waiting."));
        }
        Ok(Self)
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        WAITING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Ended, or waiting for the client: nothing more happens without one of them.
fn settled(task: &Value) -> bool {
    matches!(
        task["status"]["state"].as_str(),
        Some(
            "TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED"
                | "TASK_STATE_INPUT_REQUIRED" | "TASK_STATE_AUTH_REQUIRED"
        )
    )
}

async fn send(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, headers: HeaderMap, body: Bytes,
) -> Result<Response, Refusal> {
    let caller = asking(&state, &headers, name.clone(), |client| task_asked(client, &name, &body)).await?;
    let sent = admit(&state, &caller, body).await?;
    let mut task = shown(&state, &caller, sent.task_id.clone(), sent.history).await?;
    if sent.wait {
        let _place = Waiting::take()?;
        let mut stopping = state.shutdown.subscribe();
        let until = Instant::now() + LONGEST_WAIT;
        while !settled(&task) && Instant::now() < until {
            tokio::select! {
                _ = stopping.wait_for(|stopping| *stopping) => break,
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
            task = shown(&state, &caller, sent.task_id.clone(), sent.history).await?;
        }
    }
    Ok(a2a_json(&json!({ "task": task })))
}

// ---- Streaming -----------------------------------------------------------------------------

/// What changed from `before` to `now`, as the stream's events.
fn changes(before: &Value, now: &Value) -> Vec<Value> {
    let mut events = Vec::new();
    let (task, context) = (&now["id"], &now["contextId"]);
    let empty = Vec::new();
    let old = before["artifacts"].as_array().unwrap_or(&empty);
    for artifact in now["artifacts"].as_array().unwrap_or(&empty) {
        if !old.contains(artifact) {
            // The whole artifact each time it changes: it replaces what was sent before.
            events.push(json!({ "artifactUpdate": {
                "taskId": task, "contextId": context, "artifact": artifact, "lastChunk": true,
            }}));
        }
    }
    if now["status"] != before["status"] {
        events.push(json!({ "statusUpdate": { "taskId": task, "contextId": context, "status": now["status"] } }));
    }
    events
}

struct Following {
    state: Arc<AppState>,
    caller: Caller,
    task: Value,
    pending: std::collections::VecDeque<Value>,
    until: Instant,
    _place: Waiting,
}

fn follow(following: Following) -> Response {
    let events = futures_util::stream::unfold(following, |mut following| async move {
        let mut stopping = following.state.shutdown.subscribe();
        loop {
            if let Some(event) = following.pending.pop_front() {
                // Asked at each delivery: a caller that may no longer read hears nothing more.
                if !still_admitted(&following.state, &following.caller).await {
                    return None;
                }
                let frame = Event::default().data(event.to_string());
                return Some((Ok::<_, std::convert::Infallible>(frame), following));
            }
            if settled(&following.task) || Instant::now() >= following.until {
                return None;
            }
            tokio::select! {
                _ = stopping.wait_for(|stopping| *stopping) => return None,
                () = tokio::time::sleep(LOOK_EVERY) => {}
            }
            let id = following.task["id"].as_str()?.to_owned();
            let now = shown(&following.state, &following.caller, id, Some(0)).await.ok()?;
            following.pending.extend(changes(&following.task, &now));
            following.task = now;
        }
    });
    Sse::new(events).keep_alive(KeepAlive::default()).into_response()
}

async fn still_admitted(state: &Arc<AppState>, caller: &Caller) -> bool {
    let caller = caller.clone();
    blocking(state, move |state| with_caller(state, &caller, |_, _| Ok(Ok(())))).await.is_ok()
}

fn following(state: Arc<AppState>, caller: Caller, task: Value, place: Waiting) -> Response {
    follow(Following {
        state,
        caller,
        pending: [json!({ "task": task.clone() })].into(),
        task,
        until: Instant::now() + LONGEST_WAIT,
        _place: place,
    })
}

async fn stream(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, headers: HeaderMap, body: Bytes,
) -> Result<Response, Refusal> {
    let caller = asking(&state, &headers, name.clone(), |client| task_asked(client, &name, &body)).await?;
    let place = match Waiting::take() {
        Ok(place) => place,
        Err(refused) => {
            note_refused(&state, caller.client.clone(), caller.publication.clone(), None, "refused_waiting").await;
            return Err(refused);
        }
    };
    let sent = admit(&state, &caller, body).await?;
    let task = shown(&state, &caller, sent.task_id, sent.history).await?;
    Ok(following(state, caller, task, place))
}

// ---- Reading and cancelling ------------------------------------------------------------------

fn query_value<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').filter_map(|pair| pair.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v)
}

/// `tasks/{id}` and `tasks/{id}:subscribe`.
async fn read(
    State(state): State<Arc<AppState>>, Path((name, id)): Path<(String, String)>, RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let caller = caller(&state, &headers, name).await?;
    if let Some(id) = id.strip_suffix(":subscribe") {
        return subscribe(state, caller, id.to_owned()).await;
    }
    let history = query.as_deref().and_then(|q| query_value(q, "historyLength")).and_then(|v| v.parse().ok());
    Ok(a2a_json(&shown(&state, &caller, id, history).await?))
}

async fn subscribe(state: Arc<AppState>, caller: Caller, id: String) -> Result<Response, Refusal> {
    let place = Waiting::take()?;
    let task = shown(&state, &caller, id, Some(0)).await?;
    if matches!(
        task["status"]["state"].as_str(),
        Some("TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED")
    ) {
        return Err(refusal(StatusCode::BAD_REQUEST, "UNSUPPORTED_OPERATION", "The task has ended."));
    }
    Ok(following(state, caller, task, place))
}

/// `tasks/{id}:cancel` and `tasks/{id}:subscribe`.
async fn act(
    State(state): State<Arc<AppState>>, Path((name, id)): Path<(String, String)>, headers: HeaderMap,
) -> Result<Response, Refusal> {
    let caller = caller(&state, &headers, name).await?;
    if let Some(id) = id.strip_suffix(":subscribe") {
        return subscribe(state, caller, id.to_owned()).await;
    }
    let Some(id) = id.strip_suffix(":cancel").map(str::to_owned) else {
        return Err(refusal(StatusCode::NOT_FOUND, "UNSUPPORTED_OPERATION", "There is no such operation."));
    };
    let cancelling = caller.clone();
    let task_id = id.clone();
    let stopped = blocking(&state, move |state| {
        with_caller(state, &cancelling, |tx, feed| {
            if view(tx, &cancelling, &task_id, Some(0), false)?.is_none() {
                return Ok(Err(missing()));
            }
            // It would stop a turn of the person's own thread: theirs to do.
            if is_targeted(tx, &cancelling)? {
                return Ok(Err(refusal(
                    StatusCode::BAD_REQUEST, "TASK_NOT_CANCELABLE", "Tasks sent to a thread are not canceled from outside.",
                )));
            }
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            manager::cancel_task(tx, &mut ctx, &task_id, &cancelling.requester())?;
            feed.append(&mut ctx.feed);
            Ok(Ok(()))
        })
    })
    .await;
    if let Err(refused) = stopped {
        note_refused(&state, caller.client.clone(), caller.publication.clone(), Some(id), "refused_cancel").await;
        return Err(refused);
    }
    Ok(a2a_json(&shown(&state, &caller, id, Some(0)).await?))
}

async fn list(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap,
) -> Result<Response, Refusal> {
    let caller = caller(&state, &headers, name).await?;
    let query = query.unwrap_or_default();
    let filter = TaskFilter {
        context_id: query_value(&query, "contextId").map(|external| caller.context(external)),
        requester_agent: Some(caller.requester()),
        assignee_agent: Some(caller.assignee()),
        page_size: query_value(&query, "pageSize").and_then(|v| v.parse().ok()),
        page_token: query_value(&query, "pageToken").map(|v| v.replace("%3A", ":").replace("%3a", ":")),
        ..Default::default()
    };
    let history = query_value(&query, "historyLength").and_then(|v| v.parse().ok()).unwrap_or(0);
    let artifacts = query_value(&query, "includeArtifacts") == Some("true");
    let answer = blocking(&state, move |state| {
        let answer = with_caller(state, &caller, |tx, _| {
            if is_targeted(tx, &caller)? {
                return Ok(Ok(list_directed(tx, &caller, &filter, history, artifacts)?));
            }
            let page = manager::list_tasks(tx, &filter, false)?;
            let mut tasks = Vec::new();
            for task in &page.tasks {
                tasks.extend(view(tx, &caller, &task.id, Some(history), artifacts)?);
            }
            let total: i64 = tx.query_row(
                "SELECT COUNT(*) FROM tasks WHERE requester_agent = ?1 AND assignee_agent = ?2
                    AND (?3 IS NULL OR context_id = ?3)",
                params![caller.requester(), caller.assignee(), filter.context_id],
                |r| r.get(0),
            )?;
            Ok(Ok(json!({
                "tasks": tasks,
                "nextPageToken": page.next_page_token,
                "pageSize": filter.page_size.unwrap_or(50).clamp(1, 100),
                "totalSize": total,
            })))
        })?;
        Ok(scrubbed(answer, &state.token))
    })
    .await?;
    Ok(a2a_json(&answer))
}

/// `list` for a publication that names a thread: the newest sent first.
fn list_directed(
    tx: &Transaction<'_>, caller: &Caller, filter: &TaskFilter, history: i64, artifacts: bool,
) -> Result<Value, A2aError> {
    let size = usize::try_from(filter.page_size.unwrap_or(50).clamp(1, 100)).unwrap_or(50);
    let own: Vec<_> = directed(tx, &caller.client, &caller.publication)?
        .into_iter()
        .filter(|task| filter.context_id.as_ref().is_none_or(|context| *context == task.context_id))
        .collect();
    let total = own.len();
    let after = match filter.page_token.as_deref() {
        None | Some("") => None,
        Some(token) => {
            let (ms, id) = token.split_once(':').ok_or(A2aError::Invalid("pageToken"))?;
            Some((ms.parse::<i64>().map_err(|_| A2aError::Invalid("pageToken"))?, id.to_owned()))
        }
    };
    let rest: Vec<_> = own
        .into_iter()
        .filter(|task| after.as_ref().is_none_or(|(ms, id)| (task.created_ms, &task.task_id) < (*ms, id)))
        .collect();
    let next = match rest.get(size.saturating_sub(1)) {
        Some(last) if rest.len() > size => format!("{}:{}", last.created_ms, last.task_id),
        _ => String::new(),
    };
    let mut tasks = Vec::new();
    for task in rest.iter().take(size) {
        tasks.extend(view(tx, caller, &task.task_id, Some(history), artifacts)?);
    }
    Ok(json!({ "tasks": tasks, "nextPageToken": next, "pageSize": size, "totalSize": total }))
}

// ---- The card -------------------------------------------------------------------------------

async fn card(state: Arc<AppState>, name: String, base: Arc<str>) -> Result<Response, Refusal> {
    let published = blocking(&state, move |state| {
        with(state, |tx, _| Ok(publication(tx, &name)?.ok_or_else(missing)))
    })
    .await?;
    let text = json!(["text/plain", "application/json"]);
    Ok(a2a_json(&json!({
        "name": published.name,
        "description": published.description,
        "version": "1.0.0",
        "supportedInterfaces": [{
            "url": format!("{base}/agents/{}", published.name),
            "protocolBinding": "HTTP+JSON",
            "protocolVersion": "1.0",
        }],
        "capabilities": { "streaming": true, "pushNotifications": false },
        "securitySchemes": { "bearer": { "httpAuthSecurityScheme": { "scheme": "Bearer" } } },
        "securityRequirements": [{ "schemes": { "bearer": { "list": [] } } }],
        "defaultInputModes": text,
        "defaultOutputModes": text,
        "skills": [{
            "id": published.name,
            "name": published.name,
            "description": published.description,
            "tags": ["grimoire"],
        }],
    })))
}
