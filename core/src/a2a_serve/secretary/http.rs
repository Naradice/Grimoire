//! The two doors of a secretary. The person's, behind Core's token, registers and removes one. The
//! secretary's, behind its own token, asks for work, for how it stands and for nothing that is the
//! person's: it registers nobody, changes no access and no setting, and answers no question or
//! permission request.

use super::look::{self, Which};
use super::{Access, Operation, Refusal, Secretary, To, Wanted};
use crate::a2a_choice::Asked;
use crate::a2a_serve::operator::token_hash;
use crate::{AppState, inbox_tools};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Transaction};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

fn refused((status, code): Refusal) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(json!({ "error": code }))).into_response()
}

async fn blocking<T: Send + 'static>(
    state: Arc<AppState>, work: impl FnOnce(&AppState) -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(move || work(&state))
        .await
        .map_err(|_| refused((500, "failed")))?
        .map_err(refused)
}

fn with<T>(state: &AppState, work: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<Result<T, Refusal>>) -> Result<T, Refusal> {
    super::reading(state, work).map_err(|_| (500, "database"))?
}

fn asked_for(query: Option<&str>, name: &str) -> Option<String> {
    query?.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('=')).map(str::to_owned)
}

// ---- The person's door ---------------------------------------------------------------------

pub(crate) fn operator_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/secretaries", get(listed).post(register))
        .route("/a2a/secretaries/{name}", put(change).delete(remove))
        .route("/a2a/secretaries/{name}/token", post(renew_token))
        .route("/a2a/secretaries/{name}/audit", get(audit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    name: String,
    #[serde(default)]
    access: Access,
}

fn new_token() -> Result<String, Refusal> {
    inbox_tools::random_hex(32).map_err(|_| (500, "random"))
}

async fn register(State(state): State<Arc<AppState>>, Json(req): Json<Register>) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        if !super::name_ok(&req.name) {
            return Err((400, "name"));
        }
        let token = new_token()?;
        with(state, |tx| {
            if let Some(why) = super::check(tx, &req.access)? {
                return Ok(Err((400, why)));
            }
            // A name in use, by a secretary or by another kind of client, is not taken over.
            let taken: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM served_clients WHERE name = ?1 AND status = 'active')",
                [&req.name],
                |r| r.get(0),
            )?;
            if taken {
                return Ok(Err((409, "name_in_use")));
            }
            let id = super::register(tx, &req.name, &token_hash(&token), &req.access)?;
            Ok(Ok(Json(json!({ "name": req.name, "registrationId": id, "token": token }))))
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    access: Access,
}

async fn change(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, Json(req): Json<Change>,
) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        with(state, |tx| {
            if let Some(why) = super::check(tx, &req.access)? {
                return Ok(Err((400, why)));
            }
            Ok(if super::change(tx, &name, &req.access)? { Ok(Json(json!({ "name": name }))) } else { Err((404, "not_found")) })
        })
    })
    .await
}

async fn renew_token(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        let token = new_token()?;
        with(state, |tx| {
            Ok(if super::renew_token(tx, &name, &token_hash(&token))? {
                Ok(Json(json!({ "name": name, "token": token })))
            } else {
                Err((404, "not_found"))
            })
        })
    })
    .await
}

async fn remove(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        with(state, |tx| {
            if !super::remove(tx, &name)? {
                return Ok(Err((404, "not_found")));
            }
            // What goes on is shown, so that the person can stop what should not.
            Ok(Ok(Json(json!({ "removed": name, "stillOpen": super::still_open(tx, &name)? }))))
        })
    })
    .await
}

async fn listed(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(state, |state| with(state, |tx| Ok(Ok(Json(json!({ "secretaries": super::listed(tx)? })))))).await
}

async fn audit(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, RawQuery(query): RawQuery,
) -> Result<Json<Value>, Response> {
    let after = asked_for(query.as_deref(), "after").and_then(|text| text.parse().ok()).unwrap_or(0);
    blocking(state, move |state| with(state, |tx| Ok(Ok(Json(super::entries(tx, &name, after)?))))).await
}

// ---- The secretary's door ------------------------------------------------------------------

/// On Core's own listener and on the one for clients elsewhere: what may be asked is the same at both.
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/secretary", get(mine))
        .route("/secretary/projects", get(projects))
        .route("/secretary/roles", get(roles))
        .route("/secretary/agents", get(agents).post(start))
        .route("/secretary/threads/{id}", get(history))
        .route("/secretary/messages", post(send))
        .route("/secretary/tasks", get(tasks).post(give))
        .route("/secretary/tasks/{id}", get(read))
        .route("/secretary/tasks/{id}/messages", post(say))
        .route("/secretary/tasks/{id}/cancel", post(cancel))
        .route("/secretary/waiting", get(waiting))
        .layer(DefaultBodyLimit::max(128 * 1024))
}

/// Whose request this is, if it may do `operation`. Anyone else is refused, and written down where it
/// is a client the person knows.
fn caller(state: &AppState, headers: &HeaderMap, operation: Option<Operation>) -> Result<Secretary, Refusal> {
    let action = operation.map_or("describe", super::action_of);
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let hash = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty() && token.len() <= 128)
        .filter(|_| values.next().is_none())
        .map(|(_, token)| token_hash(token))
        .ok_or((401, "unauthenticated"))?;
    with(state, |tx| {
        let Some((name, standing)) = super::of_token(tx, &hash)? else {
            let client: Option<String> = tx
                .query_row("SELECT name FROM served_clients WHERE token_hash = ?1 AND status = 'active'", [&hash], |r| r.get(0))
                .optional()?;
            return Ok(Err(match client {
                Some(client) => {
                    super::record(tx, &client, None, action, "refused_not_a_secretary", None, None)?;
                    (403, "not_a_secretary")
                }
                None => (401, "unauthenticated"),
            }));
        };
        let answer = standing.and_then(|who| match operation {
            Some(operation) if !who.access.allows(operation) => Err((403, super::NOT_ALLOWED)),
            _ => Ok(who),
        });
        if let Err((_, why)) = &answer {
            super::record(tx, &name, None, action, &format!("refused_{why}"), None, None)?;
        }
        Ok(answer)
    })
}

fn body<T: DeserializeOwned>(body: &Bytes) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|_| (400, "invalid"))
}

/// Writes down a refusal of a secretary's request.
fn noted<T>(state: &AppState, who: &Secretary, action: &str, answer: Result<T, Refusal>) -> Result<T, Refusal> {
    if let Err((_, why)) = &answer {
        let written = with(state, |tx| {
            super::record(tx, &who.name, Some(&who.id), action, &format!("refused_{why}"), None, None)?;
            Ok(Ok(()))
        });
        if written.is_err() {
            eprintln!("Could not record a refused request of the secretary.");
        }
    }
    answer
}

/// Core's own credential is never in an answer, whatever an agent wrote.
fn answer(state: &AppState, value: Value) -> Response {
    Json(crate::a2a_serve::protocol::scrubbed(value, &state.token)).into_response()
}

/// A request that only reads.
async fn looking(
    state: Arc<AppState>, headers: HeaderMap, operation: Option<Operation>,
    work: impl FnOnce(&AppState, &Secretary) -> Result<Value, Refusal> + Send + 'static,
) -> Result<Response, Response> {
    blocking(state, move |state| {
        let who = caller(state, &headers, operation)?;
        let action = operation.map_or("describe", super::action_of);
        let seen = work(state, &who);
        Ok(answer(state, noted(state, &who, action, seen)?))
    })
    .await
}

async fn mine(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    looking(state, headers, None, |state, who| with(state, |tx| look::described(state, tx, who).map(Ok))).await
}

async fn projects(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    looking(state, headers, Some(Operation::Read), |state, who| {
        with(state, |tx| Ok(Ok(json!({ "projects": look::projects(tx, &who.access)? }))))
    })
    .await
}

async fn roles(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    looking(state, headers, Some(Operation::Read), |state, _| {
        Ok(json!({ "roles": look::roles(state).map_err(|_| (500, "database"))? }))
    })
    .await
}

async fn agents(
    State(state): State<Arc<AppState>>, RawQuery(query): RawQuery, headers: HeaderMap,
) -> Result<Response, Response> {
    let project = asked_for(query.as_deref(), "projectId");
    looking(state, headers, Some(Operation::Read), move |state, who| {
        with(state, |tx| Ok(Ok(json!({ "agents": look::agents(tx, &who.access, project.as_deref())? }))))
    })
    .await
}

async fn history(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, RawQuery(query): RawQuery, headers: HeaderMap,
) -> Result<Response, Response> {
    let number = |name: &str| asked_for(query.as_deref(), name).and_then(|text| text.parse::<i64>().ok());
    let (before, limit) = (number("before"), number("limit"));
    looking(state, headers, Some(Operation::History), move |state, who| {
        with(state, |tx| look::history(tx, &who.access, &id, before, limit))
    })
    .await
}

async fn tasks(
    State(state): State<Arc<AppState>>, RawQuery(query): RawQuery, headers: HeaderMap,
) -> Result<Response, Response> {
    let is = |name: &str| asked_for(query.as_deref(), name).as_deref() == Some("true");
    let which = Which {
        project: asked_for(query.as_deref(), "projectId"),
        open: is("open"),
        mine: is("mine"),
        before: asked_for(query.as_deref(), "before").and_then(|text| text.parse().ok()),
    };
    looking(state, headers, Some(Operation::Read), move |state, who| with(state, |tx| look::tasks(tx, who, &which).map(Ok))).await
}

async fn read(State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Response, Response> {
    looking(state, headers, Some(Operation::Read), move |state, who| with(state, |tx| look::task(tx, who, &id))).await
}

async fn waiting(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    looking(state, headers, Some(Operation::Waiting), |state, who| look::waiting(state, who).map_err(|_| (500, "database"))).await
}

/// Takes the work and answers with its task, which the secretary may see whether or not it may look at
/// others'.
async fn taken(
    state: Arc<AppState>, headers: HeaderMap, operation: Operation,
    wanted: impl FnOnce() -> Result<Wanted, Refusal> + Send + 'static,
) -> Result<Response, Response> {
    blocking(state, move |state| {
        let who = caller(state, &headers, Some(operation))?;
        let action = super::action_of(operation);
        let wanted = noted(state, &who, action, wanted())?;
        let (task, warning) = noted(state, &who, action, super::take(state, &who, &wanted))?;
        let mut shown = with(state, |tx| look::task(tx, &who, &task))?;
        if let Some(warning) = warning {
            shown["warning"] = json!(warning);
        }
        Ok(answer(state, shown))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendRequest {
    thread_id: Option<String>,
    agent_id: Option<String>,
    text: String,
    idempotency_key: String,
}

async fn send(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Result<Response, Response> {
    taken(state, headers, Operation::Message, move || {
        let req: SendRequest = body(&bytes)?;
        let to = match (req.thread_id, req.agent_id) {
            (Some(thread), None) => To::Thread(thread),
            (None, Some(agent)) => To::AgentsThread(agent),
            _ => return Err((400, "thread_or_agent")),
        };
        Ok(Wanted { to, asked: Asked::default(), text: req.text, key: req.idempotency_key })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartRequest {
    project_id: String,
    role_id: String,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    text: String,
    idempotency_key: String,
}

async fn start(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Result<Response, Response> {
    taken(state, headers, Operation::Start, move || {
        let req: StartRequest = body(&bytes)?;
        Ok(Wanted {
            to: To::New { project: req.project_id, role: req.role_id },
            asked: Asked { provider: req.provider, model: req.model, reasoning: req.reasoning },
            text: req.text,
            key: req.idempotency_key,
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskRequest {
    agent_id: String,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    text: String,
    idempotency_key: String,
}

async fn give(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Result<Response, Response> {
    taken(state, headers, Operation::Task, move || {
        let req: TaskRequest = body(&bytes)?;
        Ok(Wanted {
            to: To::Agent(req.agent_id),
            asked: Asked { provider: req.provider, model: req.model, reasoning: req.reasoning },
            text: req.text,
            key: req.idempotency_key,
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Say {
    text: String,
    idempotency_key: String,
}

async fn say(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap, bytes: Bytes,
) -> Result<Response, Response> {
    blocking(state, move |state| {
        let who = caller(state, &headers, Some(Operation::Message))?;
        let said = body::<Say>(&bytes).and_then(|req| super::say(state, &who, &id, &req.text, &req.idempotency_key));
        noted(state, &who, "say", said)?;
        Ok(answer(state, with(state, |tx| look::task(tx, &who, &id))?))
    })
    .await
}

async fn cancel(State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Response, Response> {
    blocking(state, move |state| {
        let who = caller(state, &headers, Some(Operation::Cancel))?;
        noted(state, &who, "cancel", super::cancel(state, &who, &id))?;
        Ok(answer(state, with(state, |tx| look::task(tx, &who, &id))?))
    })
    .await
}
