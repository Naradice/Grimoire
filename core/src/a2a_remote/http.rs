//! Registering external agents. Behind Core's token only: a thread's key, which is all an agent
//! holds through its tools, cannot add, change or call one directly.

use super::client::{self, CallError, HttpRemote};
use super::{Auth, PROJECT, RemoteAgent, agent_id, list, read, role_id};
use crate::AppState;
use crate::events::DurableEvent;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/remote-agents", get(all).post(register))
        .route("/a2a/remote-agents/discover", post(discover))
        .route("/a2a/remote-agents/{id}", axum::routing::delete(remove))
        .route("/a2a/remote-agents/{id}/refresh", post(refresh))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Register {
    pub(super) name: String,
    pub(super) card_url: String,
    pub(super) auth: Option<Auth>,
    /// Plain `http` to a machine other than this one, for a network the person trusts.
    #[serde(default)]
    pub(super) allow_http: bool,
}

fn refused(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

fn bad(code: &str) -> Response {
    refused(StatusCode::BAD_REQUEST, code)
}

/// What a surface may show: never the secret reference's value, which Core does not hold anyway.
fn shown(agent: &RemoteAgent) -> Value {
    let card: Value = serde_json::from_str(&agent.card_json).unwrap_or(Value::Null);
    json!({
        "name": agent.name,
        "agentId": agent.agent_id,
        "roleId": agent.role_id,
        "cardUrl": agent.card_url,
        "endpointUrl": agent.endpoint_url,
        "streaming": agent.streaming,
        "auth": agent.auth,
        "allowHttp": agent.allow_http,
        "description": card["description"],
        "skills": card["skills"].as_array().map(|skills| skills.iter()
            .map(|s| json!({ "id": s["id"], "name": s["name"], "description": s["description"] }))
            .collect::<Vec<_>>()),
    })
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

/// Fetches and checks a card. The credential goes only to the origin the person named.
fn fetch(card_url: &str, auth: Option<&Auth>, allow_http: bool) -> Result<(String, Value, client::Card), Response> {
    let url = client::card_location(card_url, allow_http).map_err(bad)?;
    let remote = HttpRemote::new().map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "http_client"))?;
    let value = remote.card(url.clone(), auth).map_err(|error| match error {
        CallError::Refused { status: 401 | 403, .. } => refused(StatusCode::BAD_GATEWAY, "card_unauthorized"),
        CallError::NotSent(_) if auth.is_some_and(|a| client::secret(reference(a)).is_err()) => bad("secret_unavailable"),
        _ => refused(StatusCode::BAD_GATEWAY, "card_unavailable"),
    })?;
    let card = client::read_card(&value, allow_http).map_err(bad)?;
    let endpoint = client::checked_url(&card.endpoint, allow_http).map_err(bad)?;
    if auth.is_some() && endpoint.origin() != url.origin() {
        return Err(bad("credential_would_leave_origin"));
    }
    Ok((url.to_string(), value, card))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Discover {
    /// The address another Core serves external clients at.
    url: String,
    auth: Option<Auth>,
    #[serde(default)]
    allow_http: bool,
}

/// Asks another Core what it serves to this credential. A Grimoire extension: A2A has no listing.
/// Nothing is registered; only cards of the origin the person named are offered.
async fn discover(Json(req): Json<Discover>) -> Result<Json<Value>, Response> {
    tokio::task::spawn_blocking(move || {
        let mut url = client::checked_url(&req.url, req.allow_http).map_err(bad)?;
        url.set_path(&format!("{}/agents", url.path().trim_end_matches('/')));
        let remote = HttpRemote::new().map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "http_client"))?;
        let listed = remote.card(url.clone(), req.auth.as_ref()).map_err(|error| match error {
            CallError::Refused { status: 401 | 403, .. } => refused(StatusCode::BAD_GATEWAY, "directory_unauthorized"),
            _ => refused(StatusCode::BAD_GATEWAY, "directory_unavailable"),
        })?;
        let agents = offered(&listed, &url, req.allow_http);
        Ok(Json(json!({ "agents": agents })))
    })
    .await
    .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "failed"))?
}

/// What a directory lists that is at the directory's own origin: the credential goes nowhere else.
pub(super) fn offered(listed: &Value, directory: &reqwest::Url, allow_http: bool) -> Vec<Value> {
    listed["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|agent| {
            let card = client::checked_url(agent["cardUrl"].as_str()?, allow_http).ok()?;
            (card.origin() == directory.origin()).then(|| json!({
                "name": agent["name"], "description": agent["description"], "cardUrl": card.as_str(),
            }))
        })
        .take(64)
        .collect()
}

fn reference(auth: &Auth) -> &str {
    match auth {
        Auth::Bearer { secret } | Auth::Header { secret, .. } => secret,
    }
}

/// The rows that make a remote agent an assignee like any other.
pub(super) fn keep(
    tx: &Transaction<'_>, name: &str, req: &Register, card_url: &str, value: &Value, card: &client::Card,
) -> rusqlite::Result<()> {
    // Registered again as somebody else: what was given to the one before is not the new one's.
    let next = super::Peer {
        endpoint_url: card.endpoint.clone(),
        tenant: card.tenant.clone(),
        auth: req.auth.clone(),
        allow_http: req.allow_http,
    };
    if read(tx, &agent_id(name))?.is_some_and(|before| before.peer() != next) {
        super::detach(tx, &agent_id(name), "remote_replaced")?;
    }
    let now = crate::a2a::endpoint::now_ms();
    let (agent, role) = (agent_id(name), role_id(name));
    tx.execute(
        "INSERT OR IGNORE INTO projects (id, name, isolation_mode, updated_at_ms) VALUES (?1, 'External agents', 'logical_only', ?2)",
        params![PROJECT, now],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO roles (id, name, updated_at_ms) VALUES (?1, ?2, ?3)",
        params![role, name, now],
    )?;
    tx.execute(
        "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES (?1, ?2, ?3, ?4, 'active', ?5)
         ON CONFLICT (id) DO UPDATE SET status = 'active', role_id = ?4, version = version + 1, updated_at_ms = ?5",
        params![agent, name, PROJECT, role, now],
    )?;
    tx.execute(
        "INSERT INTO remote_agents
           (agent_id, name, role_id, card_url, card_json, endpoint_url, tenant, streaming, auth_json, allow_http,
            status, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'active', ?11, ?11)
         ON CONFLICT (agent_id) DO UPDATE SET card_url = ?4, card_json = ?5, endpoint_url = ?6, tenant = ?7,
           streaming = ?8, auth_json = ?9, allow_http = ?10, status = 'active', updated_ms = ?11",
        params![
            agent,
            name,
            role,
            card_url,
            value.to_string(),
            card.endpoint,
            card.tenant,
            card.streaming,
            req.auth.as_ref().map(|a| json!(a).to_string()),
            req.allow_http,
            now,
        ],
    )?;
    Ok(())
}

/// Whether the registration is still the one a refresh read before it went to fetch the card.
pub(super) fn unchanged(tx: &Transaction<'_>, was: &RemoteAgent) -> rusqlite::Result<bool> {
    Ok(read(tx, &was.agent_id)?.is_some_and(|now| {
        now.status == "active" && now.card_url == was.card_url && now.card_json == was.card_json && now.peer() == was.peer()
    }))
}

fn store(
    state: &AppState, req: &Register, card_url: &str, value: &Value, card: &client::Card, was: Option<&RemoteAgent>,
) -> Result<Value, Response> {
    state
        .runs
        .with_transaction(|tx| {
            // Removed or registered again meanwhile: a refresh does not bring the old one back.
            if let Some(was) = was
                && !unchanged(tx, was)?
            {
                return Ok((None, Vec::<DurableEvent>::new()));
            }
            keep(tx, &req.name, req, card_url, value, card)?;
            let found = read(tx, &agent_id(&req.name))?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
            Ok::<_, rusqlite::Error>((Some(shown(&found)), Vec::new()))
        })
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))?
        .ok_or_else(|| refused(StatusCode::CONFLICT, "registration_changed"))
}

async fn blocking(call: impl FnOnce() -> Result<Value, Response> + std::marker::Send + 'static) -> Result<Json<Value>, Response> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map(Json)
}

async fn register(State(state): State<Arc<AppState>>, Json(req): Json<Register>) -> Result<Json<Value>, Response> {
    blocking(move || {
        if !valid_name(&req.name) {
            return Err(bad("invalid_name"));
        }
        if let Some(auth) = &req.auth {
            let secret = reference(auth);
            if secret.contains(&state.token) || !(secret.starts_with("env:") || secret.starts_with("file:")) {
                return Err(bad("secret_reference"));
            }
            client::secret(secret).map_err(bad)?;
        }
        let (card_url, value, card) = fetch(&req.card_url, req.auth.as_ref(), req.allow_http)?;
        store(&state, &req, &card_url, &value, &card, None)
    })
    .await
}

async fn all(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || {
        state
            .runs
            .with_transaction(|tx| {
                let agents: Vec<Value> = list(tx)?.iter().map(shown).collect();
                Ok::<_, rusqlite::Error>((json!({ "agents": agents }), Vec::<DurableEvent>::new()))
            })
            .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))
    })
    .await
}

fn existing(state: &AppState, id: &str) -> Result<RemoteAgent, Response> {
    state
        .runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((read(tx, id)?, Vec::<DurableEvent>::new())))
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "not_found"))
}

async fn refresh(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || {
        let found = existing(&state, &id)?;
        let (card_url, value, card) = fetch(&found.card_url, found.auth.as_ref(), found.allow_http)?;
        // Where the credential goes was agreed to when the agent was registered.
        let origin = |text: &str| client::checked_url(text, found.allow_http).map(|u| u.origin()).ok();
        if found.auth.is_some() && origin(&card.endpoint) != origin(&found.endpoint_url) {
            return Err(bad("endpoint_moved_register_again"));
        }
        let was = found.clone();
        let req = Register { name: found.name, card_url: card_url.clone(), auth: found.auth, allow_http: found.allow_http };
        store(&state, &req, &card_url, &value, &card, Some(&was))
    })
    .await
}

/// Removes an agent: no more work is given to it, what is open fails here, and it is asked to stop
/// that work with the credential it was given it under.
async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<StatusCode, Response> {
    tokio::task::spawn_blocking(move || {
        existing(&state, &id)?;
        state
            .runs
            .with_transaction(|tx| {
                let now = crate::a2a::endpoint::now_ms();
                tx.execute("UPDATE remote_agents SET status = 'removed', updated_ms = ?2 WHERE agent_id = ?1", params![id, now])?;
                tx.execute(
                    "UPDATE agents SET status = 'archived', version = version + 1, updated_at_ms = ?2 WHERE id = ?1",
                    params![id, now],
                )?;
                super::detach(tx, &id, "remote_removed")?;
                Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
            })
            .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}
