//! What a person publishes and to whom. Behind Core's token only.

use super::{NO_PROVIDER, PROJECT, client_agent, directed, thread_agent};
use crate::a2a::manager::{self, Ctx};
use crate::events::DurableEvent;
use crate::provider::PermissionMode;
use crate::{AppState, ceiling};
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/publications", get(publications).post(publish))
        .route("/a2a/publications/{name}", delete(unpublish))
        .route("/a2a/publications/{name}/audit", get(audit_of))
        .route("/a2a/clients", get(clients).post(admit))
        .route("/a2a/clients/{name}", delete(revoke))
}

fn refused(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

fn bad(code: &str) -> Response {
    refused(StatusCode::BAD_REQUEST, code)
}

fn name_of(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn token_hash(token: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    name: String,
    description: String,
    role_id: Option<String>,
    provider_id: Option<String>,
    permission_mode: Option<String>,
    /// What is sent goes to this thread, which runs as it does anyway: none of the settings above and
    /// below go with it.
    target_thread_id: Option<String>,
    /// With a target thread, and required then: the most a turn for its messages may have.
    max_permission_mode: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    working_folder: Option<String>,
    max_open_tasks: Option<i64>,
    max_tasks_per_day: Option<i64>,
    deadline_seconds: Option<i64>,
}

/// The modes work from outside may have. `full_access` is not one of them.
fn mode_of(text: &str) -> Option<PermissionMode> {
    match text {
        "read_only" => Some(PermissionMode::ReadOnly),
        "workspace_write" => Some(PermissionMode::WorkspaceWrite),
        "approval_required" => Some(PermissionMode::ApprovalRequired),
        _ => None,
    }
}

async fn run<T: Send + 'static>(
    state: Arc<AppState>,
    work: impl FnOnce(&Transaction<'_>, &mut Vec<DurableEvent>) -> Result<Result<T, Response>, rusqlite::Error> + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(move || {
        state.runs.with_transaction(|tx| {
            let mut feed = Vec::new();
            let answer = work(tx, &mut feed)?;
            Ok::<_, rusqlite::Error>((answer, feed))
        })
    })
    .await
    .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "failed"))?
    .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))?
}

async fn publish(State(state): State<Arc<AppState>>, Json(req): Json<Publish>) -> Result<Json<Value>, Response> {
    if !name_of(&req.name) {
        return Err(bad("name"));
    }
    if req.description.trim().is_empty() || req.description.len() > 1024 || req.description.contains(&state.token) {
        return Err(bad("description"));
    }
    let (role_id, provider_id, permission_mode) = if req.target_thread_id.is_some() {
        let given = [&req.role_id, &req.provider_id, &req.permission_mode, &req.model, &req.reasoning, &req.working_folder];
        if given.iter().any(|value| value.is_some()) {
            return Err(bad("target_takes_no_execution"));
        }
        let Some(limit) = &req.max_permission_mode else { return Err(bad("missing_permission_limit")) };
        if super::limit::parse(limit).is_none() {
            return Err(bad("permission_limit"));
        }
        (String::new(), NO_PROVIDER.to_owned(), "read_only".to_owned())
    } else {
        let (Some(role_id), Some(provider_id), Some(permission_mode)) =
            (req.role_id.clone(), req.provider_id.clone(), req.permission_mode.clone())
        else {
            return Err(refused(StatusCode::UNPROCESSABLE_ENTITY, "missing_execution"));
        };
        let mode = mode_of(&permission_mode).ok_or_else(|| bad("permission_mode"))?;
        let Some(adapter) = state.providers.get_adapter(&provider_id) else { return Err(bad("unknown_provider")) };
        let capabilities = adapter.capabilities();
        // Work from outside runs only where the ceiling is enforced, not merely asked for.
        if !ceiling::holds(&provider_id, capabilities.protocol)
            || !capabilities.allowed_permission_modes.contains(&ceiling::lower(mode))
        {
            return Err(bad("provider_cannot_be_held"));
        }
        if let Some(folder) = &req.working_folder
            && (crate::work_places::is_place_folder(folder) || folder.is_empty())
        {
            return Err(bad("working_folder"));
        }
        if req.max_permission_mode.is_some() {
            return Err(bad("limit_needs_target"));
        }
        (role_id, provider_id, permission_mode)
    };
    let max_open = req.max_open_tasks.unwrap_or(2);
    let per_day = req.max_tasks_per_day.unwrap_or(50);
    // A thread that is busy is waited for: half an hour is too little for one a person also works in.
    let deadline = req.deadline_seconds.unwrap_or(if req.target_thread_id.is_some() { 86_400 } else { 30 * 60 });
    if !(1..=16).contains(&max_open) || !(1..=10_000).contains(&per_day) || !(10..=86_400).contains(&deadline) {
        return Err(bad("budget"));
    }
    // A retired thread is told apart below, as one that is not there.
    if let Some(thread) = &req.target_thread_id
        && let Some(why) = blocked(&state, thread.clone()).await?
        && why != super::THREAD_RETIRED
    {
        return Err(bad(why));
    }
    run(state, move |tx, feed| {
        match &req.target_thread_id {
            Some(thread) => {
                if thread_agent(tx, thread)?.is_none() {
                    return Ok(Err(bad("unknown_thread")));
                }
            }
            None => {
                let role: bool =
                    tx.query_row("SELECT EXISTS (SELECT 1 FROM roles WHERE id = ?1)", [&role_id], |r| r.get(0))?;
                if !role {
                    return Ok(Err(bad("unknown_role")));
                }
            }
        }
        // Open tasks of the one kind could not be run or shown as the other.
        if super::publication(tx, &req.name)?.is_some_and(|old| old.target_thread.is_some() != req.target_thread_id.is_some())
        {
            return Ok(Err(refused(StatusCode::CONFLICT, "unpublish_first")));
        }
        // Leave given for what the name was before does not carry to a thread: a client is admitted again.
        if let Some(thread) = &req.target_thread_id
            && super::target_of(tx, &req.name)?.as_ref() != Some(thread)
        {
            cancel_open(tx, feed, "publication", &req.name)?;
            withdraw(tx, &req.name)?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO served_publications
               (name, description, role_id, provider_id, permission_mode, model, reasoning, working_folder,
                max_open, max_per_day, deadline_ms, status, updated_ms, target_thread_id, permission_limit)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'active', ?12, ?13, ?14)",
            params![
                req.name, req.description, role_id, provider_id, permission_mode, req.model,
                req.reasoning, req.working_folder, max_open, per_day, deadline * 1000,
                crate::a2a::endpoint::now_ms(), req.target_thread_id, req.max_permission_mode,
            ],
        )?;
        if let Some(limit) = &req.max_permission_mode {
            super::limit::lower(tx, &req.name, limit)?;
        }
        Ok(Ok(Json(json!({ "name": req.name }))))
    })
    .await
}

async fn publications(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    let Json(mut listed) = run(state.clone(), |tx, _| {
        let found: Vec<Value> = tx
            .prepare(
                "SELECT name, description, role_id, provider_id, permission_mode, max_open, max_per_day, deadline_ms,
                        target_thread_id, permission_limit
                   FROM served_publications WHERE status = 'active' ORDER BY name",
            )?
            .query_map([], |r| {
                if let Some(thread) = r.get::<_, Option<String>>(8)? {
                    return Ok(json!({
                        "name": r.get::<_, String>(0)?,
                        "description": r.get::<_, String>(1)?,
                        "targetThreadId": thread,
                        "maxPermissionMode": r.get::<_, Option<String>>(9)?,
                        "maxOpenTasks": r.get::<_, i64>(5)?,
                        "maxTasksPerDay": r.get::<_, i64>(6)?,
                        "deadlineSeconds": r.get::<_, i64>(7)? / 1000,
                    }));
                }
                Ok(json!({
                    "name": r.get::<_, String>(0)?,
                    "description": r.get::<_, String>(1)?,
                    "roleId": r.get::<_, String>(2)?,
                    "providerId": r.get::<_, String>(3)?,
                    "permissionMode": r.get::<_, String>(4)?,
                    "maxOpenTasks": r.get::<_, i64>(5)?,
                    "maxTasksPerDay": r.get::<_, i64>(6)?,
                    "deadlineSeconds": r.get::<_, i64>(7)? / 1000,
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Ok(Json(json!({ "publications": found }))))
    })
    .await?;
    // So that the person sees a thread that has stopped taking what is sent to it.
    for publication in listed["publications"].as_array_mut().into_iter().flatten() {
        if let Some(thread) = publication["targetThreadId"].as_str().map(str::to_owned)
            && let Some(why) = match publication["maxPermissionMode"].is_null() {
                true => Some(super::limit::UNSET),
                false => blocked(&state, thread).await?,
            }
        {
            publication["unavailable"] = json!(why);
        }
    }
    // What is held up or held down because of each, for the person to act on.
    let names: Vec<(String, String)> = listed["publications"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["targetThreadId"].as_str()?.to_owned())))
        .collect();
    let Json(found) = run(state, move |tx, _| {
        let mut found = Vec::new();
        for (name, thread) in &names {
            found.push(json!({ "name": name, "waiting": waiting(tx, thread)?, "heldWork": held_work(tx, name)? }));
        }
        Ok(Ok(Json(Value::Array(found))))
    })
    .await?;
    for publication in listed["publications"].as_array_mut().into_iter().flatten() {
        for entry in found.as_array().into_iter().flatten() {
            for field in ["waiting", "heldWork"] {
                if entry["name"] == publication["name"] && entry[field].as_array().is_some_and(|list| !list.is_empty()) {
                    publication[field] = entry[field].clone();
                }
            }
        }
    }
    Ok(Json(listed))
}

/// The wakes and task dispatches of a named thread that background work keeps back.
fn waiting(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Vec<Value>> {
    let mut found: Vec<Value> = tx
        .prepare(
            "SELECT key, reason, strftime('%Y-%m-%dT%H:%M:%fZ', blocked_ms / 1000.0, 'unixepoch') FROM thread_wakes
              WHERE thread_id = ?1 AND state = 'registered' AND reason = ?2 ORDER BY rowid",
        )?
        .query_map([thread, crate::task_waits::WAITING_FOR_BACKGROUND], |r| {
            Ok(json!({ "wakeKey": r.get::<_, String>(0)?, "reason": r.get::<_, String>(1)?,
                "since": r.get::<_, Option<String>>(2)? }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let kept: Vec<String> = tx
        .prepare(
            "SELECT d.task_id FROM wake_dispatches d JOIN tasks t ON t.task_id = d.task_id
              WHERE t.serving_thread = ?1 AND d.status = 'created' AND d.last_error LIKE 'session_settings_changed%'",
        )?
        .query_map([thread], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for task in kept {
        // Of a client's work only, as on the task itself.
        if super::limit::waiting_reason(tx, &task)?.is_some() {
            found.push(json!({ "taskId": task, "reason": crate::task_waits::WAITING_FOR_BACKGROUND }));
        }
    }
    Ok(found)
}

/// The open work delegated from turns held to the publication's limit, which keeps that limit.
fn held_work(tx: &Transaction<'_>, publication: &str) -> rusqlite::Result<Vec<Value>> {
    let open: Vec<(String, String, Option<String>, String)> = tx
        .prepare(
            "SELECT t.task_id, t.state, t.assignee_agent, l.max_mode FROM served_limits l
               JOIN tasks t ON t.task_id = l.task_id
              WHERE l.publication = ?1 AND t.state NOT IN
                ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
              ORDER BY t.created_ms, t.rowid",
        )?
        .query_map([publication], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut found = Vec::new();
    for (task, state, assignee, mode) in open {
        // The client's own request is not delegated work.
        if super::sent_to_thread(tx, &task)?.is_none() {
            found.push(json!({ "taskId": task, "state": state, "assigneeAgent": assignee, "maxPermissionMode": mode }));
        }
    }
    Ok(found)
}

/// Takes a publication from every client that was admitted to it.
fn withdraw(tx: &Transaction<'_>, publication: &str) -> rusqlite::Result<()> {
    let clients: Vec<(String, String)> = tx
        .prepare("SELECT name, publications_json FROM served_clients")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (client, allowed) in clients {
        let mut allowed = serde_json::from_str::<Vec<String>>(&allowed).unwrap_or_default();
        let before = allowed.len();
        allowed.retain(|name| name != publication);
        if allowed.len() != before {
            tx.execute(
                "UPDATE served_clients SET publications_json = ?2 WHERE name = ?1",
                params![client, json!(allowed).to_string()],
            )?;
        }
    }
    Ok(())
}

async fn blocked(state: &Arc<AppState>, thread: String) -> Result<Option<&'static str>, Response> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || crate::a2a_service::outside_blocked(&state, &thread))
        .await
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "failed"))?
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "database"))
}

/// Cancels what is still open among the served agents the condition picks.
fn cancel_open(tx: &Transaction<'_>, feed: &mut Vec<DurableEvent>, column: &str, value: &str) -> rusqlite::Result<()> {
    let agents: Vec<String> = tx
        .prepare(&format!("SELECT agent_id FROM served_agents WHERE {column} = ?1"))?
        .query_map([value], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
    for agent in agents {
        // Every open one, however long the history before it: a page of the list is not all of them.
        let open: Vec<String> = tx
            .prepare(
                "SELECT task_id FROM tasks WHERE assignee_agent = ?1 AND state NOT IN
                   ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
            )?
            .query_map([&agent], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for task in open {
            manager::cancel_task(tx, &mut ctx, &task, "human").map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
    }
    // What went to a named thread has no agent of its own: it is found by who asked.
    let asked: Vec<(String, String)> = tx
        .prepare("SELECT name, publications_json FROM served_clients WHERE ?1 = 'publication' OR name = ?2")?
        .query_map([column, value], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (client, allowed) in asked {
        let names = match column {
            "publication" => vec![value.to_owned()],
            _ => serde_json::from_str::<Vec<String>>(&allowed).unwrap_or_default(),
        };
        for name in names {
            let targeted: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM served_publications WHERE name = ?1 AND target_thread_id IS NOT NULL)",
                [&name],
                |r| r.get(0),
            )?;
            if !targeted {
                continue;
            }
            for task in directed(tx, &client, &name)?.into_iter().filter(|task| !task.ended) {
                manager::cancel_task(tx, &mut ctx, &task.task_id, "human").map_err(|_| rusqlite::Error::InvalidQuery)?;
            }
        }
    }
    feed.append(&mut ctx.feed);
    Ok(())
}

async fn unpublish(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Result<Json<Value>, Response> {
    run(state, move |tx, feed| {
        let changed = tx.execute(
            "UPDATE served_publications SET status = 'removed' WHERE name = ?1 AND status = 'active'",
            [&name],
        )?;
        if changed == 0 {
            return Ok(Err(refused(StatusCode::NOT_FOUND, "not_found")));
        }
        cancel_open(tx, feed, "publication", &name)?;
        if super::target_of(tx, &name)?.is_some() {
            withdraw(tx, &name)?;
        }
        Ok(Ok(Json(json!({ "removed": name }))))
    })
    .await
}

/// What was asked of a publication that names a thread; a removed one keeps its entries.
async fn audit_of(
    State(state): State<Arc<AppState>>, Path(name): Path<String>, RawQuery(query): RawQuery,
) -> Result<Json<Value>, Response> {
    let after = match query.as_deref().and_then(|query| query.strip_prefix("after=")) {
        Some(text) => text.parse().map_err(|_| bad("after"))?,
        None => 0,
    };
    run(state, move |tx, _| Ok(Ok(Json(super::audit::entries(tx, &name, after)?)))).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Admit {
    name: String,
    /// The publications this client may call.
    publications: Vec<String>,
}

/// Gives a client a token. It is answered once and only its hash is kept; asking again for the same
/// name replaces it.
async fn admit(State(state): State<Arc<AppState>>, Json(req): Json<Admit>) -> Result<Json<Value>, Response> {
    if !name_of(&req.name) {
        return Err(bad("name"));
    }
    let token = crate::inbox_tools::random_hex(32).map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "random"))?;
    run(state, move |tx, _| {
        for wanted in &req.publications {
            if super::publication(tx, wanted)?.is_none() {
                return Ok(Err(bad("unknown_publication")));
            }
        }
        let now = crate::a2a::endpoint::now_ms();
        // A secretary's name is not reissued as an ordinary client: its grant is removed first.
        let secretary: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM secretary_grants WHERE client = ?1 AND status = 'active')",
            [&req.name],
            |r| r.get(0),
        )?;
        if secretary {
            return Ok(Err(refused(StatusCode::CONFLICT, "name_is_a_secretary")));
        }
        let agent = client_agent(&req.name);
        tx.execute(
            "INSERT OR IGNORE INTO projects (id, name, isolation_mode, updated_at_ms)
             VALUES (?1, 'External clients', 'logical_only', ?2)",
            params![PROJECT, now],
        )?;
        tx.execute(
            "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES (?1, ?2, ?3, NULL, 'active', ?4)
             ON CONFLICT (id) DO UPDATE SET status = 'active', updated_at_ms = ?4",
            params![agent, format!("External client {}", req.name), PROJECT, now],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO served_clients (name, agent_id, token_hash, publications_json, status, updated_ms)
             VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
            params![req.name, agent, token_hash(&token), json!(req.publications).to_string(), now],
        )?;
        Ok(Ok(Json(json!({ "name": req.name, "token": token }))))
    })
    .await
}

async fn clients(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    run(state, |tx, _| {
        let found: Vec<Value> = tx
            .prepare("SELECT name, publications_json FROM served_clients WHERE status = 'active' ORDER BY name")?
            .query_map([], |r| {
                let publications: String = r.get(1)?;
                Ok(json!({
                    "name": r.get::<_, String>(0)?,
                    "publications": serde_json::from_str::<Value>(&publications).unwrap_or_default(),
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Ok(Json(json!({ "clients": found }))))
    })
    .await
}

async fn revoke(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Result<Json<Value>, Response> {
    run(state, move |tx, feed| {
        let found: Option<String> = tx
            .query_row("SELECT agent_id FROM served_clients WHERE name = ?1 AND status = 'active'", [&name], |r| r.get(0))
            .optional()?;
        if found.is_none() {
            return Ok(Err(refused(StatusCode::NOT_FOUND, "not_found")));
        }
        let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
        super::secretary::revoke(tx, &mut ctx, &name)?;
        feed.append(&mut ctx.feed);
        tx.execute("UPDATE served_clients SET status = 'removed', token_hash = '' WHERE name = ?1", [&name])?;
        cancel_open(tx, feed, "client", &name)?;
        Ok(Ok(Json(json!({ "removed": name }))))
    })
    .await
}
