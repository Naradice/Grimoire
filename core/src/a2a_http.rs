//! HTTP surface of the internal task shape (Phase 2). Two boundaries, one `Caller` each:
//! * `/a2a/...` behind Core's token: the person's surface (`Caller::Human`);
//! * `/tools/tasks/...` behind a thread's key: that thread's agent (`Caller::Agent`), taken from the
//!   thread's binding and never from anything in the request.
//!
//! Requests carry no relationships: identity, ancestry, ownership and mechanism are Core's to say.

use crate::a2a_choice::{self, Asked};
use crate::a2a_follow;
use crate::a2a::authz::{self, Caller};
use crate::a2a::groups;
use crate::a2a::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest, StatusReport};
use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, A2aError, Mechanism, NewTask, Remote, TaskFilter};
use crate::a2a::model::{Message, Part, Role, TaskState};
use crate::a2a::policy::{self, PublishError};
use crate::events::DurableEvent;
use crate::{AppState, a2a_handoff, a2a_service, a2a_spawn, inbox_tools, thread_execution};
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

const MAX_TEXT: usize = 16_000;
/// A role note is a document a person keeps adding to, not a message: a refused one costs its thread
/// every task tool.
const MAX_ROLE_NOTE: usize = 256 * 1024;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/tasks", post(create).get(list))
        .route("/a2a/tasks/query", post(query))
        .route("/a2a/tasks/{id}", get(read))
        .route("/a2a/tasks/{id}/messages", post(say))
        .route("/a2a/tasks/{id}/cancel", post(cancel))
        .route("/a2a/tasks/{id}/reassign", post(reassign))
        .route("/a2a/roles/{id}/policy", put(publish_policy))
        .route("/a2a/threads/{id}/agent", put(bind_agent))
        .route("/a2a/roles/{id}/instructions", put(write_instructions))
        .route("/a2a/handoff", post(handoff))
        .route("/a2a/spawn", post(spawn))
        .route("/a2a/pause", put(pause))
        .route("/a2a/status", get(status))
        .route("/a2a/shadow", get(shadow_report).post(shadow_event))
        .route("/a2a/threads/{id}/person", post(person_wrote))
        .route("/a2a/roles/{id}/execution", put(role_execution))
        .route("/a2a/roles/{id}/choices", put(role_choices))
        .route("/a2a/notices", get(all_notices))
        .route("/a2a/threads/{id}/notices", get(thread_notices))
        .route("/a2a/notices/{id}/delivered", post(notice_delivered))
        .route("/a2a/settings", get(read_settings).put(write_settings))
        .route("/a2a/settings/human-wait", axum::routing::put(write_human_wait))
        .route("/a2a/settings/root-budget", get(read_root_budget).put(write_root_budget))
        .route("/a2a/threads/{id}/key", axum::routing::delete(revoke_key))
        .route("/a2a/threads/{id}/managed", get(managed))
        .route("/a2a/threads/{id}/retired", put(crate::task_waits::retire_thread))
}

pub(crate) fn tool_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tools/tasks/delegate", post(tool_delegate))
        .route("/tools/tasks/delegate-many", post(tool_delegate_many))
        .route("/tools/tasks/seal-group", post(tool_seal_group))
        .route("/tools/tasks/report", post(tool_report))
        .route("/tools/tasks/get", post(tool_get))
        .route("/tools/tasks/list", post(tool_list))
        .route("/tools/tasks/message", post(tool_message))
        .route("/tools/tasks/cancel", post(tool_cancel))
}

fn refuse(error: A2aError) -> Response {
    let (status, code) = match error {
        A2aError::Denied => (StatusCode::FORBIDDEN, "denied"),
        A2aError::NotFound => (StatusCode::NOT_FOUND, "not_found"),
        A2aError::Invalid(why) => (StatusCode::BAD_REQUEST, why),
        A2aError::Unsupported(why) => (StatusCode::CONFLICT, why),
        A2aError::NotCancelable => (StatusCode::CONFLICT, "not_cancelable"),
        A2aError::ThreadBusy => (StatusCode::CONFLICT, "thread_busy"),
        A2aError::Database(_) => (StatusCode::INTERNAL_SERVER_ERROR, "database"),
        _ => (StatusCode::CONFLICT, "refused"),
    };
    (status, Json(json!({ "error": code }))).into_response()
}

async fn blocking<T: Send + 'static>(call: impl FnOnce() -> Result<T, A2aError> + Send + 'static) -> Result<T, Response> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(refuse)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Said {
    text: String,
    message_id: String,
    intent: Option<String>,
}

fn message_of(state: &AppState, said: &Said) -> Result<Message, A2aError> {
    let safe = |id: &str| !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b));
    if said.text.is_empty() || said.text.len() > MAX_TEXT || said.text.contains(&state.token) || !safe(&said.message_id) {
        return Err(A2aError::Invalid("message"));
    }
    Ok(Message {
        message_id: said.message_id.clone(),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts: vec![Part::text(&said.text)],
        metadata: said.intent.as_ref().map(|intent| json!({ "grimoire.intent": intent })),
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    requester_agent: Option<String>,
    assignee_agent: String,
    serving_thread: Option<String>,
    message: Said,
}

async fn create(State(state): State<Arc<AppState>>, Json(req): Json<Create>) -> Result<Json<Value>, Response> {
    blocking(move || {
        // Off changes what new work uses; tasks already managed carry on.
        if !a2a_service::managed(&state.runs)?.enabled {
            return Err(A2aError::Invalid("managed_tasks_are_off"));
        }
        if !state.scheduler {
            return Err(A2aError::Unsupported("scheduler_off"));
        }
        let mut new = NewTask::new(Mechanism::Managed);
        new.requester_agent = req.requester_agent.clone();
        new.assignee_agent = Some(req.assignee_agent.clone());
        new.serving_thread = req.serving_thread.clone();
        let task = LocalEndpoint::new(&state.runs).send_message(
            &Caller::Human,
            SendRequest {
                task_id: None,
                parent_task_id: None,
                new_task: Some(new),
                message: message_of(&state, &req.message)?,
                remote: Remote::default(),
            },
        )?;
        Ok(Json(json!({ "task": task })))
    })
    .await
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    state: Option<String>,
    assignee_agent: Option<String>,
    requester_agent: Option<String>,
    page_token: Option<String>,
}

fn list_for(state: &AppState, caller: &Caller, filter: Filter) -> Result<Value, A2aError> {
    let wanted = match filter.state {
        Some(text) => Some(serde_json::from_value::<TaskState>(Value::String(text)).map_err(|_| A2aError::Invalid("state"))?),
        None => None,
    };
    let page = LocalEndpoint::new(&state.runs).list_tasks(
        caller,
        TaskFilter {
            state: wanted,
            assignee_agent: filter.assignee_agent,
            requester_agent: filter.requester_agent,
            page_token: filter.page_token,
            ..TaskFilter::default()
        },
    )?;
    Ok(json!({ "tasks": page.tasks, "nextPageToken": page.next_page_token }))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || list_for(&state, &Caller::Human, Filter::default()).map(Json)).await
}

async fn query(State(state): State<Arc<AppState>>, Json(filter): Json<Filter>) -> Result<Json<Value>, Response> {
    blocking(move || list_for(&state, &Caller::Human, filter).map(Json)).await
}

async fn read(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!({ "task": LocalEndpoint::new(&state.runs).get_task(&Caller::Human, &id, None)? })))).await
}

fn send_to(state: &AppState, caller: &Caller, task_id: String, said: &Said) -> Result<Value, A2aError> {
    let task = LocalEndpoint::new(&state.runs).send_message(
        caller,
        SendRequest {
            task_id: Some(task_id),
            parent_task_id: None,
            new_task: None,
            message: message_of(state, said)?,
            remote: Remote::default(),
        },
    )?;
    Ok(json!({ "task": task }))
}

async fn say(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(said): Json<Said>) -> Result<Json<Value>, Response> {
    blocking(move || send_to(&state, &Caller::Human, id, &said).map(Json)).await
}

async fn cancel(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!({ "task": LocalEndpoint::new(&state.runs).cancel_task(&Caller::Human, &id)? })))).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reassign {
    serving_thread: Option<String>,
    assignee_agent: Option<String>,
}

async fn reassign(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(req): Json<Reassign>) -> Result<Json<Value>, Response> {
    blocking(move || {
        let task = LocalEndpoint::new(&state.runs).reassign_task(
            &Caller::Human,
            &id,
            req.serving_thread.as_deref(),
            req.assignee_agent.as_deref(),
        )?;
        Ok(Json(json!({ "task": task })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Publish {
    document: Value,
    source_hash: String,
    source_path: Option<String>,
}

/// Sent by a plugin that publishes everything a role note can say about working with others.
const CLIENT_HEADER: &str = "x-grimoire-client";
const CLIENT_CURRENT: &str = "tasks.v3";
const OLD_PLUGIN: &str = "a2a_old_plugin";
const OLD_PLUGIN_WARNING: &str = "The Grimoire plugin in Obsidian is older than Core: handoff_to, group_sync and \
    wake_debounce_ms in role notes are not applied, and delegated roles cannot delegate further. Tell the person \
    to update the plugin to the same build as Core.";

async fn publish_policy(
    State(state): State<Arc<AppState>>, Path(role): Path<String>, headers: HeaderMap, Json(req): Json<Publish>,
) -> Response {
    // Only a note's publication says anything about the plugin.
    let old = req.source_path.as_ref().map(|_| {
        headers.get(CLIENT_HEADER).and_then(|value| value.to_str().ok()) != Some(CLIENT_CURRENT)
    });
    let done = tokio::task::spawn_blocking(move || {
        if let Some(old) = old
            && state.runs.keep_setting(OLD_PLUGIN, if old { "1" } else { "0" }).is_err()
        {
            eprintln!("could not record which plugin publishes role policies");
        }
        state.runs.with_transaction(|tx| {
            let result = policy::publish(tx, &role, &req.document, &req.source_hash, req.source_path.as_deref(), crate::a2a::endpoint::now_ms());
            Ok::<_, rusqlite::Error>((result, Vec::<DurableEvent>::new()))
        })
    })
    .await;
    match done {
        Ok(Ok(Ok(_))) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(Err(PublishError::RoleNotFound))) => (StatusCode::NOT_FOUND, Json(json!({ "error": "role_not_found" }))).into_response(),
        Ok(Ok(Err(error))) => (StatusCode::BAD_REQUEST, Json(json!({ "error": "policy_rejected", "detail": format!("{error:?}") }))).into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Whether a thread serves a managed task that has not ended: a surface that announces children
/// itself must not announce these (one notification path, not two).
/// `?endedSince=<ms>` names when the turn being judged was asked: a task that ended after that ended in it,
/// and Core has told the requester. `waiting`: the thread is held for a wait, or a wake for it has not
/// started, so the turn that ended is not the end of its work.
async fn managed(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, Response> {
    let ended_since = query
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("endedSince=")?.parse::<i64>().ok()))
        .unwrap_or(i64::MAX);
    blocking(move || {
        state.runs.with_transaction(|tx| {
            let ids: Vec<String> = tx
                .prepare(
                    "SELECT task_id FROM tasks t WHERE (serving_thread = ?1 OR (serving_thread IS NULL AND EXISTS (
                            SELECT 1 FROM wake_dispatches d
                              JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                              JOIN runs r ON r.id = o.subject_id
                             WHERE d.task_id = t.task_id AND d.agent_id = t.assignee_agent AND r.thread_id = ?1)))
                        AND mechanism = 'managed'
                        AND (state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
                             OR state_changed_ms >= ?2)",
                )?
                .query_map(rusqlite::params![thread, ended_since], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let waiting: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM a2a_holds WHERE thread_id = ?1 AND released_ms IS NULL)
                     OR EXISTS (SELECT 1 FROM thread_wakes WHERE thread_id = ?1 AND state IN ('registered', 'starting'))",
                [&thread],
                |r| r.get(0),
            )?;
            Ok::<_, A2aError>((Json(json!({ "managed": !ids.is_empty(), "taskIds": ids, "waiting": waiting })), Vec::new()))
        })
    })
    .await
}

// ---- The agent's tools --------------------------------------------------------------------

/// The agent a thread key stands for: the thread's binding, or nobody.
fn agent_of(state: &AppState, headers: &HeaderMap) -> Result<(String, String), Response> {
    let thread = inbox_tools::thread_of_key(state, headers).map_err(IntoResponse::into_response)?;
    let agent: Option<String> = state
        .runs
        .with_transaction(|tx| {
            // An archived agent's thread is nobody's.
            let agent: Option<Option<String>> = tx
                .query_row(
                    "SELECT a.id FROM threads t LEFT JOIN agents a ON a.id = t.agent_id AND a.status != 'archived'
                      WHERE t.id = ?1",
                    [&thread],
                    |r| r.get(0),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>((agent.flatten(), Vec::<DurableEvent>::new()))
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    agent
        .map(|agent| (thread, agent))
        .ok_or_else(|| (StatusCode::FORBIDDEN, Json(json!({ "error": "thread_has_no_agent" }))).into_response())
}

async fn as_agent(
    state: Arc<AppState>,
    headers: HeaderMap,
    call: impl FnOnce(&AppState, Caller, &str) -> Result<Value, A2aError> + Send + 'static,
) -> Result<Json<Value>, Response> {
    tokio::task::spawn_blocking(move || {
        let (thread, agent) = agent_of(&state, &headers)?;
        call(&state, Caller::agent(agent), &thread).map(Json).map_err(refuse)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Delegate {
    operation_id: String,
    assignee_agent: String,
    text: String,
    parent_task_id: Option<String>,
    /// Tasks of one group are heard of as its synchronization says.
    group_id: Option<String>,
    sync: Option<String>,
    #[serde(default)]
    fail_fast: bool,
    /// Tasks of this caller that have to complete first.
    #[serde(default)]
    depends_on: Vec<String>,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    /// An ended task this carries on from, with the agent that did it.
    follows_task_id: Option<String>,
}

/// Several tasks made at once, as one group that is sealed when they are.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DelegateMany {
    operation_id: String,
    group_id: String,
    sync: Option<String>,
    #[serde(default)]
    fail_fast: bool,
    tasks: Vec<OneOfMany>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OneOfMany {
    assignee_agent: String,
    text: String,
    /// Places, counted from zero, of earlier tasks in this list that have to complete first.
    #[serde(default)]
    after: Vec<usize>,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
}

struct Wanted {
    task_id: String,
    assignee: String,
    message: Message,
    parent: Option<String>,
    depends_on: Vec<String>,
    asked: Asked,
    follows: Option<String>,
}

struct Grouped {
    name: String,
    sync: Option<groups::Sync>,
    fail_fast: bool,
}

fn grouped(name: Option<String>, sync: Option<String>, fail_fast: bool) -> Result<Option<Grouped>, A2aError> {
    let sync = sync.map(|text| groups::Sync::parse(&text).ok_or(A2aError::Invalid("sync"))).transpose()?;
    match name {
        Some(name) => Ok(Some(Grouped { name, sync, fail_fast })),
        None if sync.is_none() && !fail_fast => Ok(None),
        None => Err(A2aError::Invalid("group_name")),
    }
}

fn role_of(state: &AppState, agent: &str) -> Result<Option<String>, A2aError> {
    Ok(state.runs.with_transaction(|tx| {
        let found: Option<Option<String>> =
            tx.query_row("SELECT role_id FROM agents WHERE id = ?1", [agent], |r| r.get(0)).optional()?;
        Ok::<_, rusqlite::Error>((found.flatten(), Vec::<DurableEvent>::new()))
    })?)
}

fn is_external(state: &AppState, agent: &str) -> Result<bool, A2aError> {
    Ok(state.runs.with_transaction(|tx| {
        Ok::<_, rusqlite::Error>((crate::a2a_remote::is_remote(tx, agent)?, Vec::<DurableEvent>::new()))
    })?)
}

/// Whether a task given to `assignee` would run without approvals: with its role's settings, else
/// with those of the thread asking.
fn runs_without_approvals(state: &AppState, assignee: &str, thread: &str) -> Result<bool, A2aError> {
    let role = role_of(state, assignee)?;
    let mut kept = match role {
        Some(role) => state.launch_secrets.recall(&state.runs, &a2a_spawn::role_execution_key(&role))?,
        None => None,
    };
    if kept.is_none() {
        kept = state.launch_secrets.recall(&state.runs, thread)?;
    }
    Ok(matches!(kept, Some(Ok(found)) if found.permission_mode == "full_access"))
}

/// The provider and model a task given to `assignee` would run on: what was chosen for it, else
/// the settings of the thread it is carried on in, of its role, or of the thread asking.
fn runs_as(
    state: &AppState, assignee: &str, thread: &str, carried_on: Option<&str>, chosen: Option<&a2a_choice::Picked>,
) -> Result<Option<(String, Option<String>)>, A2aError> {
    if let Some(chosen) = chosen {
        return Ok(Some((chosen.provider_id.clone(), chosen.model.clone())));
    }
    let role = role_of(state, assignee)?.map(|role| a2a_spawn::role_execution_key(&role));
    for key in carried_on.map(str::to_owned).into_iter().chain(role) {
        if let Some(Ok(kept)) = state.launch_secrets.recall(&state.runs, &key)? {
            return Ok(Some((kept.provider_id, kept.model)));
        }
    }
    // Of the asking thread's settings only the provider is taken, as a wake does.
    Ok(match state.launch_secrets.recall(&state.runs, thread)? {
        Some(Ok(kept)) => Some((kept.provider_id, None)),
        _ => None,
    })
}

/// Makes the delegated tasks in one transaction: limits are checked and the tasks made together, so
/// delegations asked at once cannot pass a limit, and a list is made whole or not at all.
fn delegate(
    state: &AppState, caller: &Caller, agent: &str, thread: &str, mut wanted: Vec<Wanted>, group: Option<Grouped>,
    seal: bool, warnings: &mut Vec<String>,
) -> Result<Result<Vec<Value>, a2a_spawn::Refusal>, A2aError> {
    let settings = a2a_service::managed(&state.runs)?;
    if !settings.enabled {
        return Err(A2aError::Invalid("managed_tasks_are_off"));
    }
    let in_attempt = state.runs.with_transaction(|tx| {
        Ok::<_, rusqlite::Error>((crate::attempts::thread_in_attempt(tx, thread)?, Vec::<DurableEvent>::new()))
    })?;
    if in_attempt {
        let refused = a2a_spawn::Refusal {
            code: "not-allowed",
            message: "A step of a plan does not delegate. Do it yourself, or report it blocked.".to_owned(),
        };
        a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
        return Ok(Err(refused));
    }
    // Everything a delegation names is settled before anything is made.
    let mut picked = std::collections::HashMap::new();
    let mut followed = std::collections::HashMap::new();
    // Asked again, the same operation only reads what it made: no plan stands in its way.
    let made_before = match wanted.first() {
        Some(first) => state.runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((manager::read_task(tx, &first.task_id).is_ok(), Vec::<DurableEvent>::new()))
        })?,
        None => false,
    };
    if !made_before {
        state.usage.refresh_for_gate();
    }
    for one in &mut wanted {
        // Run by somebody else, with its own settings: nothing of ours to choose or to approve.
        let external = is_external(state, &one.assignee)?;
        if external && one.asked.any() {
            let refused = a2a_spawn::Refusal {
                code: "unavailable",
                message: "An external agent runs with its own settings. Leave provider, model and reasoning out.".to_owned(),
            };
            a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
            return Ok(Err(refused));
        }
        // Carried on in the thread that did the first one, so as that thread is run.
        let mut runs_on = None;
        if let Some(before) = &one.follows {
            let found = match a2a_follow::find(&state.runs, agent, &one.assignee, before)? {
                Ok(_) if one.asked.any() => {
                    Err("A follow-up runs as that task did. Leave provider, model and reasoning out.".to_owned())
                }
                found => found,
            };
            match found {
                Ok(found) => {
                    one.message.context_id = Some(found.context_id.clone());
                    one.message.reference_task_ids = vec![found.task_id.clone()];
                    runs_on = Some(a2a_follow::thread_of(&found));
                    followed.insert(one.task_id.clone(), found);
                }
                Err(message) => {
                    let refused = a2a_spawn::Refusal { code: "unavailable", message };
                    a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
                    return Ok(Err(refused));
                }
            }
        }
        let chosen = if one.asked.any() {
            match a2a_choice::pick(state, role_of(state, &one.assignee)?.as_deref(), &one.asked)? {
                Ok(chosen) => Some(chosen),
                Err(message) => {
                    let refused = a2a_spawn::Refusal { code: "unavailable", message };
                    a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
                    return Ok(Err(refused));
                }
            }
        } else {
            None
        };
        if !settings.allow_full_access && !external && !crate::a2a_serve::secretary::running_exempt(state, thread)? {
            let unasked = match &chosen {
                Some(chosen) => chosen.permission_mode == "full_access",
                None => match runs_on.as_ref().map(|on| state.launch_secrets.recall(&state.runs, on)).transpose()?.flatten() {
                    Some(kept) => matches!(kept, Ok(found) if found.permission_mode == "full_access"),
                    None => runs_without_approvals(state, &one.assignee, thread)?,
                },
            };
            if unasked {
                let refused = a2a_spawn::full_access_refusal();
                a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
                return Ok(Err(refused));
            }
        }
        if !made_before && !external
            && let Some((provider, model)) = runs_as(state, &one.assignee, thread, runs_on.as_deref(), chosen.as_ref())?
        {
            match a2a_spawn::plan_gate(state, &provider, model.as_deref()) {
                Ok(warning) => warnings.extend(warning.filter(|warning| !warnings.contains(warning))),
                Err(refused) => {
                    a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
                    return Ok(Err(refused));
                }
            }
        }
        if let Some(chosen) = chosen {
            picked.insert(one.task_id.clone(), chosen);
        }
    }
    let mut limited = None;
    let made = state.runs.with_transaction(|tx| {
        let mut ctx = manager::Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
        let mut tasks = Vec::new();
        // The same operation asked twice makes the same tasks, once.
        if wanted.first().is_some_and(|first| manager::read_task(tx, &first.task_id).is_ok()) {
            for one in &wanted {
                tasks.push(manager::get_task(tx, &one.task_id, Some(0), false)?);
            }
            return Ok::<_, A2aError>((tasks, Vec::new()));
        }
        if let Some(refused) = a2a_spawn::scheduler_refusal(state) {
            limited = Some(refused);
            return Err(A2aError::Denied);
        }
        let group = group
            .as_ref()
            .map(|g| groups::open(tx, agent, &g.name, g.sync, g.fail_fast, ctx.now))
            .transpose()?;
        // Asked in the transaction that makes the tasks.
        if crate::ceiling::of(tx, thread)?.is_some() {
            limited = Some(a2a_spawn::Refusal { code: "not-allowed", message: crate::ceiling::NO_DELEGATION.to_owned() });
            return Err(A2aError::Denied);
        }
        for one in wanted {
            let role: Option<Option<String>> = tx
                .query_row("SELECT role_id FROM agents WHERE id = ?1", [&one.assignee], |r| r.get(0))
                .optional()?;
            // The role note's limits hold for a delegation as for a started thread.
            if let Some(role) = role.flatten()
                && let Err(refused) = a2a_spawn::admit_in(tx, agent, &role, false)?
                // A role the policy does not list is refused below, as a matter of authority.
                && refused.code != "not-allowed"
            {
                limited = Some(refused);
                return Err(A2aError::Denied);
            }
            let mut new = NewTask::new(Mechanism::Managed);
            new.requester_agent = Some(agent.to_owned());
            new.requester_thread = Some(thread.to_owned());
            new.assignee_agent = Some(one.assignee);
            authz::authorize_create(tx, caller, &mut new, one.parent.as_deref())?;
            for other in &one.depends_on {
                if groups::above(tx, other, new.parent_task_id.as_deref())? {
                    return Err(A2aError::Invalid("dependency_cycle"));
                }
            }
            if groups::depend(tx, agent, &one.task_id, &one.depends_on)? {
                new.hold_reason = Some("dependency".to_owned());
            }
            if let Some(group) = &group {
                groups::add(tx, group, &one.task_id)?;
            }
            new.task_id = Some(one.task_id.clone());
            new.message = Some(one.message);
            manager::create_task(tx, &mut ctx, new)?;
            if let Some(chosen) = picked.get(&one.task_id) {
                a2a_choice::keep(tx, &one.task_id, chosen)?;
            }
            if let Some(before) = followed.get(&one.task_id) {
                a2a_follow::keep(tx, &one.task_id, before)?;
            }
            a2a_spawn::count_start(tx, agent)?;
            tasks.push(manager::get_task(tx, &one.task_id, Some(0), false)?);
        }
        if let Some(group) = group.as_ref().filter(|_| seal) {
            groups::seal_id(tx, &mut ctx, group)?;
        }
        Ok((tasks, ctx.feed))
    });
    match made {
        Ok(tasks) => Ok(Ok(tasks.iter().map(|task| json!(task)).collect())),
        Err(error) => match limited.or_else(|| a2a_spawn::lineage_refusal(&error)) {
            Some(refused) => {
                a2a_spawn::record_refusal(&state.runs, agent, &refused)?;
                Ok(Err(refused))
            }
            None => Err(error),
        },
    }
}

fn instruction(state: &AppState, message_id: String, text: String) -> Result<Message, A2aError> {
    message_of(state, &Said { text, message_id, intent: Some("instruction".to_owned()) })
}

fn planned(mut answer: Value, warnings: &[String]) -> Value {
    if !warnings.is_empty() {
        answer["planWarning"] = json!(warnings.join(" "));
    }
    answer
}

/// The one diagnostic an outdated plugin can still be given: its agent reads it.
fn warned(state: &AppState, mut answer: Value) -> Result<Value, A2aError> {
    if state.runs.setting(OLD_PLUGIN)?.as_deref() == Some("1") {
        answer["warning"] = json!(OLD_PLUGIN_WARNING);
    }
    Ok(answer)
}

async fn tool_delegate(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<Delegate>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, thread| {
        let Caller::Agent(agent) = &caller else { return Err(A2aError::Denied) };
        let wanted = Wanted {
            task_id: stable_id("task", &[agent, &req.operation_id]),
            assignee: req.assignee_agent,
            message: instruction(state, req.operation_id, req.text)?,
            parent: req.parent_task_id,
            depends_on: req.depends_on,
            asked: Asked { provider: req.provider, model: req.model, reasoning: req.reasoning },
            follows: req.follows_task_id,
        };
        let group = grouped(req.group_id, req.sync, req.fail_fast)?;
        let mut warnings = Vec::new();
        Ok(match delegate(state, &caller, agent, thread, vec![wanted], group, false, &mut warnings)? {
            Ok(tasks) => warned(state, planned(json!({ "task": tasks[0] }), &warnings))?,
            Err(refused) => json!({ "refused": refused.code, "message": refused.message }),
        })
    })
    .await
}

async fn tool_delegate_many(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<DelegateMany>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, thread| {
        let Caller::Agent(agent) = &caller else { return Err(A2aError::Denied) };
        if req.tasks.is_empty() || req.tasks.len() > 16 {
            return Err(A2aError::Invalid("tasks"));
        }
        let mut ids: Vec<String> = Vec::new();
        let mut wanted = Vec::new();
        for (place, one) in req.tasks.into_iter().enumerate() {
            let operation = format!("{}-{place}", req.operation_id);
            let task_id = stable_id("task", &[agent, &operation]);
            // Only an earlier one can be waited for, so a list cannot go round.
            let depends_on = one
                .after
                .iter()
                .map(|at| ids.get(*at).cloned().ok_or(A2aError::Invalid("dependency_cycle")))
                .collect::<Result<_, _>>()?;
            ids.push(task_id.clone());
            wanted.push(Wanted {
                task_id,
                assignee: one.assignee_agent,
                message: instruction(state, operation, one.text)?,
                parent: None,
                depends_on,
                asked: Asked { provider: one.provider, model: one.model, reasoning: one.reasoning },
                follows: None,
            });
        }
        let group = grouped(Some(req.group_id), req.sync, req.fail_fast)?;
        let mut warnings = Vec::new();
        Ok(match delegate(state, &caller, agent, thread, wanted, group, true, &mut warnings)? {
            // What was made, without the briefs the caller has just written.
            Ok(tasks) => warned(state, planned(json!({ "tasks": tasks.iter()
                .map(|task| json!({ "id": task["id"], "status": { "state": task["status"]["state"] } }))
                .collect::<Vec<_>>() }), &warnings))?,
            Err(refused) => json!({ "refused": refused.code, "message": refused.message }),
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfGroup {
    group_id: String,
}

async fn tool_seal_group(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<OfGroup>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| {
        let Caller::Agent(agent) = &caller else { return Err(A2aError::Denied) };
        state.runs.with_transaction(|tx| {
            let mut ctx = manager::Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
            groups::seal(tx, &mut ctx, agent, &req.group_id)?;
            Ok::<_, A2aError>(((), ctx.feed))
        })?;
        Ok(json!({ "sealed": req.group_id }))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Report {
    operation_id: String,
    task_id: String,
    state: String,
    text: Option<String>,
}

async fn tool_report(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<Report>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| {
        let to = serde_json::from_value::<TaskState>(Value::String(req.state.clone())).map_err(|_| A2aError::Invalid("state"))?;
        let message = match req.text {
            Some(text) => Some(message_of(state, &Said { text, message_id: req.operation_id.clone(), intent: None })?),
            None => None,
        };
        let task = LocalEndpoint::new(&state.runs).report_status(
            &caller,
            StatusReport {
                task_id: req.task_id,
                to,
                message,
                event_id: Some(stable_id("evt", &[&caller.source(), &req.operation_id])),
                failure_reason: None,
            },
        )?;
        Ok(acknowledged(json!({ "task": task })))
    })
    .await
}

/// What a change answers an agent with: that it holds, and the state now. The rest is what the agent
/// itself just said, which it would pay to read again in every later request.
fn acknowledged(answer: Value) -> Value {
    json!({ "task": { "id": answer["task"]["id"], "status": { "state": answer["task"]["status"]["state"] } } })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OfTask {
    task_id: String,
}

async fn tool_get(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<OfTask>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| {
        let task = LocalEndpoint::new(&state.runs).get_task(&caller, &req.task_id, Some(20))?;
        let external = state.runs.with_transaction(|tx| {
            let assignee = manager::read_task(tx, &req.task_id)?.assignee_agent;
            let found = match assignee {
                Some(assignee) => crate::a2a_remote::is_remote(tx, &assignee)?,
                None => false,
            };
            Ok::<_, A2aError>((found, Vec::<DurableEvent>::new()))
        })?;
        let mut answer = json!({ "task": task });
        if external {
            answer["notice"] = json!(crate::a2a_remote::UNTRUSTED);
        }
        Ok(answer)
    })
    .await
}

async fn tool_list(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(filter): Json<Filter>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| list_for(state, &caller, filter)).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TaskMessage {
    task_id: String,
    operation_id: String,
    text: String,
    intent: Option<String>,
}

async fn tool_message(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<TaskMessage>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| {
        send_to(state, &caller, req.task_id, &Said { text: req.text, message_id: req.operation_id, intent: req.intent })
            .map(acknowledged)
    })
    .await
}

async fn tool_cancel(State(state): State<Arc<AppState>>, headers: HeaderMap, Json(req): Json<OfTask>) -> Result<Json<Value>, Response> {
    as_agent(state, headers, move |state, caller, _| {
        Ok(json!({ "task": LocalEndpoint::new(&state.runs).cancel_task(&caller, &req.task_id)? }))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Binding {
    agent_id: String,
}

/// Makes an existing thread the one an agent talks in. A thread keeps the first agent it is given.
async fn bind_agent(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<Binding>) -> Result<Json<Value>, Response> {
    blocking(move || {
        state.runs.bind_thread_agent(&id, &body.agent_id)?;
        // Ready before the thread's next turn asks for its tools.
        if state.inbox_tools.configured() {
            inbox_tools::describe_a2a_thread(&state.runs, &id, &id).map_err(A2aError::from)?;
        }
        Ok(Json(json!({ "threadId": id, "agentId": body.agent_id })))
    })
    .await
}

async fn read_settings(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!(a2a_service::managed(&state.runs)?)))).await
}

async fn write_settings(
    State(state): State<Arc<AppState>>,
    Json(value): Json<a2a_service::Managed>,
) -> Result<Json<Value>, Response> {
    blocking(move || {
        a2a_service::set_managed(&state.runs, value)?;
        Ok(Json(json!(value)))
    })
    .await
}

async fn write_human_wait(
    State(state): State<Arc<AppState>>,
    Json(value): Json<crate::a2a::human::Times>,
) -> Result<Json<Value>, Response> {
    blocking(move || {
        if value.remind_every_ms <= 0 || value.fail_after_ms <= 0 || !(0..=3).contains(&value.reminders) {
            return Err(A2aError::Invalid("human_wait"));
        }
        let text = serde_json::to_string(&value).map_err(|_| A2aError::Invalid("human_wait"))?;
        state.runs.keep_setting(crate::a2a::human::SETTING, &text)?;
        Ok(Json(json!(value)))
    })
    .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct RootBudget {
    ceiling: i64,
}

async fn read_root_budget(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || {
        let ceiling = state.runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((crate::a2a::resolver::root_budget_ceiling(tx)?, Vec::new()))
        })?;
        Ok(Json(json!({ "ceiling": ceiling })))
    })
    .await
}

/// The operator's ceiling on what one tree of tasks may use. Behind Core's token, like every settings
/// route: a thread's key, which is all an agent is given, does not open it.
async fn write_root_budget(
    State(state): State<Arc<AppState>>,
    Json(value): Json<RootBudget>,
) -> Result<Json<Value>, Response> {
    blocking(move || {
        if !(1..=crate::a2a::resolver::MAX_ROOT_BUDGET).contains(&value.ceiling) {
            return Err(A2aError::Invalid("root_budget"));
        }
        state.runs.keep_setting(crate::a2a::resolver::ROOT_BUDGET_SETTING, &value.ceiling.to_string())?;
        Ok(Json(json!(value)))
    })
    .await
}

async fn revoke_key(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!({ "revoked": state.runs.revoke_tool_key(&id)? })))).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Instructions {
    text: String,
}

/// The role note's words, for a wake that starts a session which has not read them.
async fn write_instructions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Instructions>,
) -> Result<Json<Value>, Response> {
    if body.text.len() > MAX_ROLE_NOTE || body.text.contains(&state.token) {
        return Err(refuse(A2aError::Invalid("instructions")));
    }
    blocking(move || {
        a2a_service::set_role_instructions(&state.runs, &id, &body.text)?;
        Ok(Json(json!({ "roleId": id })))
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Handoff {
    /// One task; every open managed task when absent.
    task_id: Option<String>,
}

async fn handoff(State(state): State<Arc<AppState>>, Json(req): Json<Handoff>) -> Result<Json<Value>, Response> {
    blocking(move || {
        // Handing everything back also stops new managed work.
        if req.task_id.is_none() {
            a2a_service::set_managed(&state.runs, a2a_service::Managed::default())?;
        }
        let tasks = a2a_handoff::to_legacy(&state.runs, req.task_id.as_deref(), inbox_tools::now())?;
        Ok(Json(json!({ "taskIds": tasks })))
    })
    .await
}

async fn thread_notices(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!({ "notices": a2a_handoff::notices(&state.runs, &id, inbox_tools::now())? })))).await
}

async fn notice_delivered(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || {
        a2a_handoff::delivered(&state.runs, &id, inbox_tools::now())?;
        Ok(Json(json!({ "id": id })))
    })
    .await
}

/// `start_thread` where Core runs the thread. A refusal is an answer, in the agent's words.
async fn spawn(State(state): State<Arc<AppState>>, Json(req): Json<a2a_spawn::SpawnRequest>) -> Result<Json<Value>, Response> {
    blocking(move || {
        Ok(Json(match a2a_spawn::spawn(&state, req)? {
            Ok(started) => started,
            Err(refused) => json!({ "refused": refused.code, "message": refused.message }),
        }))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pause {
    paused: bool,
}

async fn pause(State(state): State<Arc<AppState>>, Json(req): Json<Pause>) -> Result<Json<Value>, Response> {
    blocking(move || {
        a2a_service::set_paused(&state.runs, req.paused)?;
        Ok(Json(json!({ "paused": req.paused })))
    })
    .await
}

async fn status(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || {
        Ok(Json(json!({
            "managed": a2a_service::managed(&state.runs)?,
            "paused": a2a_service::paused(&state.runs)?,
            "scheduler": state.scheduler,
            "blocked": a2a_spawn::blocked(&state.runs)?,
        })))
    })
    .await
}

async fn shadow_event(State(state): State<Arc<AppState>>, Json(event): Json<a2a_spawn::ShadowEvent>) -> Result<Json<Value>, Response> {
    blocking(move || {
        let settings = a2a_service::managed(&state.runs)?;
        let recorded = settings.shadow && !settings.enabled && a2a_spawn::shadow(&state.runs, &event)?;
        Ok(Json(json!({ "recorded": recorded })))
    })
    .await
}

async fn shadow_report(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(a2a_spawn::shadow_report(&state.runs)?))).await
}

async fn person_wrote(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, Response> {
    blocking(move || {
        a2a_spawn::person_wrote(&state.runs, &id)?;
        Ok(Json(json!({ "threadId": id })))
    })
    .await
}

/// How a thread made for this role is run when nobody has said for the thread itself.
async fn role_execution(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(req): Json<a2a_spawn::LaunchRequest>,
) -> Result<Json<Value>, Response> {
    blocking(move || {
        let execution: thread_execution::Execution = req.execution(&state).ok_or(A2aError::Invalid("execution"))?;
        state.launch_secrets.remember(&state.runs, &a2a_spawn::role_execution_key(&id), &execution)?;
        Ok(Json(json!({ "roleId": id })))
    })
    .await
}

/// What a delegation to this role may name.
async fn role_choices(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(published): Json<Vec<a2a_choice::Published>>,
) -> Result<Json<Value>, Response> {
    blocking(move || {
        if !a2a_choice::publish(&state, &id, published)? {
            return Err(A2aError::Invalid("execution"));
        }
        Ok(Json(json!({ "roleId": id })))
    })
    .await
}

async fn all_notices(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Response> {
    blocking(move || Ok(Json(json!({
        "threadIds": a2a_handoff::threads_with_notices(&state.runs, inbox_tools::now())?,
        "approvals": waiting_approvals(&state)?,
        "taskThreads": task_threads(&state, inbox_tools::now())?,
        "alerts": alerts(&state, inbox_tools::now())?,
    })))).await
}

/// What Core has to tell the person itself, of the last hour: escalations no agent asked for.
fn alerts(state: &AppState, now: i64) -> Result<Vec<Value>, A2aError> {
    let asks = a2a_service::ASKS_A_PERSON;
    Ok(state.runs.with_transaction(|tx| {
        let found = tx
            .prepare(
                "SELECT escalation_id, task_id, reason FROM escalations
                  WHERE status = 'delivered' AND finished_ms >= ?1 AND reason NOT IN (?2, ?3)",
            )?
            .query_map(rusqlite::params![now - 60 * 60 * 1000, asks[0], asks[1]], |row| {
                Ok(json!({ "id": row.get::<_, String>(0)?, "taskId": row.get::<_, String>(1)?, "reason": row.get::<_, String>(2)? }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })?)
}

/// How long a finished run is still listed, so that one shorter than a surface's look is shown too.
const SHOWN_FOR_MS: i64 = 10 * 60 * 1000;

/// The threads Core made for delegated tasks that have a run to show: a surface opens a chat for each.
fn task_threads(state: &AppState, now: i64) -> Result<Vec<Value>, A2aError> {
    Ok(state.runs.with_transaction(|tx| {
        let found = tx
            .prepare(
                "SELECT r.thread_id, r.id, r.provider_id, a.name, o.knowledge_ref_path, k.requester_thread,
                        (SELECT json_extract(e.payload_json, '$.message.parts[0].text') FROM task_events e
                          WHERE e.task_id = k.task_id AND e.kind IN ('task_created', 'message')
                            AND json_extract(e.payload_json, '$.message') IS NOT NULL
                          ORDER BY e.rowid LIMIT 1),
                        c.model_id, c.reasoning
                   FROM runs r JOIN run_snapshots s ON s.run_id = r.id JOIN threads t ON t.id = r.thread_id
                   JOIN agents a ON a.id = t.agent_id LEFT JOIN roles o ON o.id = a.role_id
                   JOIN wake_dispatches d ON d.dispatch_id = (
                        SELECT w.operation_id FROM workflow_operations w
                         WHERE w.subject_id = r.id AND w.action = 'start_run')
                   JOIN tasks k ON k.task_id = d.task_id
                   LEFT JOIN a2a_choice c ON c.task_id = k.task_id
                  WHERE r.thread_id LIKE ?1
                    AND r.rowid = (SELECT MAX(rowid) FROM runs WHERE thread_id = r.thread_id)
                    AND (r.status IN ('queued', 'running') OR s.created_at_ms >= ?2)",
            )?
            .query_map(
                rusqlite::params![format!("{}-%", a2a_service::TASK_THREAD), now - SHOWN_FOR_MS],
                |row| {
                    Ok(json!({
                        "threadId": row.get::<_, String>(0)?,
                        "runId": row.get::<_, String>(1)?,
                        "providerId": row.get::<_, Option<String>>(2)?,
                        "name": row.get::<_, String>(3)?,
                        "rolePath": row.get::<_, Option<String>>(4)?,
                        "parentThreadId": row.get::<_, Option<String>>(5)?,
                        "brief": row.get::<_, Option<String>>(6)?
                            .map(|text| text.chars().take(80).collect::<String>()),
                        "model": row.get::<_, Option<String>>(7)?,
                        "reasoning": row.get::<_, Option<String>>(8)?,
                    }))
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })?)
}

/// What runs Core itself began are waiting for a person to allow. Nobody may be looking at their chats.
fn waiting_approvals(state: &AppState) -> Result<Vec<Value>, A2aError> {
    Ok(state.runs.with_transaction(|tx| {
        let found = tx
            .prepare(
                "SELECT q.thread_id, q.external_id FROM local_inbox q
                   JOIN runs r ON r.id = q.run_id JOIN run_snapshots s ON s.run_id = r.id
                  WHERE q.answer IS NULL AND q.closed = 0 AND q.kind != 'question' AND s.spawn_source = 'a2a'
                    AND r.status NOT IN ('completed', 'cancelled', 'failed')",
            )?
            .query_map([], |row| Ok(json!({ "threadId": row.get::<_, String>(0)?, "questionId": row.get::<_, String>(1)? })))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })?)
}
