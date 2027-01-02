//! The two doors of the secretary's grant. The person's, behind Core's token on the main listener,
//! makes and removes grants. The secretary's, on the listener for external clients behind the
//! client's own token, asks for what a grant covers and can change no grant.

use super::{Grant, Refusal, Spec, Start};
use crate::a2a::manager::Ctx;
use crate::a2a_serve::operator::token_hash;
use crate::events::DurableEvent;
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

fn with<T>(
    state: &AppState, work: impl FnOnce(&Transaction<'_>, &mut Vec<DurableEvent>) -> rusqlite::Result<Result<T, Refusal>>,
) -> Result<T, Refusal> {
    state
        .runs
        .with_transaction(|tx| {
            let mut feed = Vec::new();
            let answer = work(tx, &mut feed)?;
            Ok::<_, rusqlite::Error>((answer, feed))
        })
        .map_err(|_| (500, "database"))?
}

// ---- The person's door ---------------------------------------------------------------------

pub(crate) fn operator_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/secretaries", get(listed).post(create))
        .route("/a2a/secretaries/{name}", put(change).delete(remove))
        .route("/a2a/secretaries/{name}/audit", get(audit))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    name: String,
    grant: Spec,
}

async fn create(State(state): State<Arc<AppState>>, Json(req): Json<Create>) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        if !super::name_ok(&req.name) {
            return Err((400, "name"));
        }
        let token = inbox_tools::random_hex(32).map_err(|_| (500, "random"))?;
        with(state, |tx, _| {
            if let Some(why) = super::check(state, tx, &req.grant)? {
                return Ok(Err((400, why)));
            }
            // A name that is or was another kind of client is not taken over.
            let taken: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM served_clients WHERE name = ?1 AND status = 'active')",
                [&req.name],
                |r| r.get(0),
            )?;
            if taken {
                return Ok(Err((409, "name_in_use")));
            }
            let Some((grant, expires)) = super::keep(tx, &req.name, Some(&token_hash(&token)), &req.grant)? else {
                return Ok(Err((500, "failed")));
            };
            Ok(Ok(Json(json!({
                "name": req.name, "grantId": grant, "token": token,
                "expiresAt": crate::a2a::model::rfc3339(expires),
            }))))
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    grant: Spec,
}

async fn change(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, Json(req): Json<Change>,
) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        with(state, |tx, feed| {
            if let Some(why) = super::check(state, tx, &req.grant)? {
                return Ok(Err((400, why)));
            }
            let Some((grant, expires)) = super::keep(tx, &name, None, &req.grant)? else {
                return Ok(Err((404, "not_found")));
            };
            // What the new terms no longer cover stops with the change.
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            super::stop_uncovered(tx, &mut ctx)?;
            feed.append(&mut ctx.feed);
            Ok(Ok(Json(json!({ "name": name, "grantId": grant, "expiresAt": crate::a2a::model::rfc3339(expires) }))))
        })
    })
    .await
}

async fn remove(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Result<Json<Value>, Response> {
    blocking(state, move |state| {
        with(state, |tx, feed| {
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            if !super::revoke(tx, &mut ctx, &name)? {
                return Ok(Err((404, "not_found")));
            }
            feed.append(&mut ctx.feed);
            // What a thread started itself while it served a message goes on: the person is shown it.
            let left: Vec<String> = tx
                .prepare(
                    "SELECT t.task_id FROM tasks t JOIN secretary_tasks s ON s.task_id = t.root_task_id
                       JOIN secretary_grants g ON g.grant_id = s.grant_id
                      WHERE g.client = ?1 AND s.kind = 'message' AND t.task_id != s.task_id AND t.state NOT IN
                        ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
                )?
                .query_map([&name], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(Ok(Json(json!({ "removed": name, "stillRunning": left }))))
        })
    })
    .await
}

async fn listed(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(state, |state| with(state, |tx, _| Ok(Ok(Json(json!({ "secretaries": super::listed(tx)? }))))))
        .await
}

async fn audit(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, RawQuery(query): RawQuery,
) -> Result<Json<Value>, Response> {
    let after = query
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("after=")?.parse::<i64>().ok()))
        .unwrap_or(0);
    blocking(state, move |state| with(state, |tx, _| Ok(Ok(Json(super::entries(tx, &name, after)?))))).await
}

// ---- The secretary's door ------------------------------------------------------------------

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/secretary", get(mine))
        .route("/secretary/messages", post(send))
        .route("/secretary/developers", post(start))
        .route("/secretary/tasks", get(tasks))
        .route("/secretary/tasks/{id}", get(read))
        .route("/secretary/tasks/{id}/messages", post(say))
        .route("/secretary/tasks/{id}/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(64 * 1024))
}

/// The grant of the request's token. Anyone else is refused, and written down where it is a client.
fn caller(state: &AppState, headers: &HeaderMap, action: &str) -> Result<Grant, Refusal> {
    let hash = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty() && token.len() <= 128)
        .map(|(_, token)| token_hash(token))
        .ok_or((401, "unauthenticated"))?;
    with(state, |tx, _| {
        Ok(match super::grant_of_token(tx, &hash)? {
            Ok(grant) => Ok(grant),
            Err(Some(why)) => {
                let client: Option<String> = tx
                    .query_row(
                        "SELECT client FROM secretary_grants WHERE token_hash = ?1 LIMIT 1",
                        [&hash],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(client) = client {
                    super::record(tx, &client, None, action, &format!("refused_{why}"), None, None)?;
                }
                Err((401, why))
            }
            Err(None) => {
                let client: Option<String> = tx
                    .query_row(
                        "SELECT name FROM served_clients WHERE token_hash = ?1 AND status = 'active'",
                        [&hash],
                        |r| r.get(0),
                    )
                    .optional()?;
                match client {
                    Some(client) => {
                        super::record(tx, &client, None, action, "refused_not_a_secretary", None, None)?;
                        Err((403, "not_a_secretary"))
                    }
                    None => Err((401, "unauthenticated")),
                }
            }
        })
    })
}

fn body<T: DeserializeOwned>(body: &Bytes) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|_| (400, "invalid"))
}

/// Writes down a refusal of a secretary's request.
fn noted<T>(state: &AppState, grant: &Grant, action: &str, target: Option<&str>, answer: Result<T, Refusal>) -> Result<T, Refusal> {
    if let Err((_, why)) = &answer {
        let written = with(state, |tx, _| {
            super::record(tx, &grant.client, Some(&grant.id), action, &format!("refused_{why}"), target, None)?;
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
    let value = crate::a2a_serve::protocol::scrubbed(value, &state.token);
    Json(value).into_response()
}

fn shown(state: &AppState, grant: &Grant, task: &str) -> Result<Value, Refusal> {
    with(state, |tx, _| Ok(super::view(tx, &grant.id, task, true)?.ok_or((404, "not_found"))))
}

async fn mine(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "describe")?;
        let described = with(state, |tx, _| Ok(Ok(super::described(tx, &grant)?)))?;
        Ok(answer(state, described))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SendRequest {
    to: String,
    text: String,
    idempotency_key: String,
}

async fn send(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "send")?;
        let req: SendRequest = body(&bytes)?;
        let task = noted(state, &grant, "send", Some(&req.to).filter(|to| super::name_ok(to)).map(String::as_str),
            super::send(state, &grant, &req.to, &req.text, &req.idempotency_key))?;
        Ok(answer(state, shown(state, &grant, &task)?))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Developer {
    project: String,
    role: String,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    text: String,
    idempotency_key: String,
}

async fn start(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "start")?;
        let req: Developer = body(&bytes)?;
        let started = super::start(state, &grant, Start {
            project: &req.project,
            role: &req.role,
            provider: req.provider.as_deref(),
            model: req.model.as_deref(),
            reasoning: req.reasoning.as_deref(),
            text: &req.text,
            key: &req.idempotency_key,
        });
        let (task, warning) = noted(state, &grant, "start",
            Some(&req.project).filter(|name| super::name_ok(name)).map(String::as_str), started)?;
        let mut shown = shown(state, &grant, &task)?;
        if let Some(warning) = warning {
            shown["warning"] = json!(warning);
        }
        Ok(answer(state, shown))
    })
    .await
}

async fn tasks(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "list")?;
        let found = with(state, |tx, _| Ok(Ok(super::tasks(tx, &grant.id)?)))?;
        Ok(answer(state, json!({ "tasks": found })))
    })
    .await
}

async fn read(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap,
) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "read")?;
        Ok(answer(state, shown(state, &grant, &id)?))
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
        let grant = caller(state, &headers, "say")?;
        let req: Say = body(&bytes)?;
        noted(state, &grant, "say", None, super::say(state, &grant, &id, &req.text, &req.idempotency_key))?;
        Ok(answer(state, shown(state, &grant, &id)?))
    })
    .await
}

async fn cancel(
    State(state): State<Arc<AppState>>, Path(id): Path<String>, headers: HeaderMap,
) -> Result<Response, Response> {
    blocking(state, move |state| {
        let grant = caller(state, &headers, "cancel")?;
        noted(state, &grant, "cancel", None, super::cancel(state, &grant, &id))?;
        Ok(answer(state, shown(state, &grant, &id)?))
    })
    .await
}
