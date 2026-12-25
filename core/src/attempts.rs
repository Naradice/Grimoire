//! Attempts of the Task service (`core/docs/task-service.md`): one managed A2A task with one turn,
//! run with the execution the service names. The service reaches the attempts it created, by their
//! keys, and no other task.
//!
//! What makes a task an attempt is its row in `a2a_attempts` (made by `a2a::store`):
//! * the end of its turn is its outcome, and nothing resumes it or escalates it;
//! * its wake gives the whole brief and names `submit_step_result`;
//! * it delegates nothing.

use crate::a2a::authz::{self, Caller};
use crate::a2a::endpoint::now_ms;
use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, A2aError, ApplyStatus, Ctx, Mechanism, NewTask};
use crate::a2a::model::{Message, Part, Role, TaskState, rfc3339};
use crate::ceiling::{self, Ceiling};
use crate::project_launch::ProjectInput;
use crate::provider::{PermissionMode, ProtocolFamily, ProviderAdapter};
use crate::thread_execution::Execution;
use crate::work_places::{self, Refusal};
use crate::worktrees::{self, Owner};
use crate::{AppState, a2a_service, a2a_spawn, agents, profiles, provider_http, sessions_http, unattended};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;

/// A brief, in characters: what a wake gives whole.
const MAX_BRIEF: usize = 16_000;
const TERMINAL: &str = "('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')";
const INTERRUPTED: &str = "core_restarted_before_completion";

// ---- What the rest of Core asks ---------------------------------------------------------------

pub(crate) fn is_attempt(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM a2a_attempts WHERE task_id = ?1)", [task_id], |r| r.get(0))
}

/// Whether what the thread does now is an attempt: its live turn is one, or an open one is served there.
pub(crate) fn thread_in_attempt(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM a2a_attempts a JOIN tasks t ON t.task_id = a.task_id
              WHERE (t.serving_thread = ?1 AND t.state NOT IN {TERMINAL})
                 OR EXISTS (SELECT 1 FROM wake_dispatches d
                      JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                      JOIN runs r ON r.id = o.subject_id
                     WHERE d.task_id = t.task_id AND r.thread_id = ?1
                       AND (t.state NOT IN {TERMINAL} OR r.status IN ('queued', 'running'))))"
        ),
        [thread],
        |r| r.get(0),
    )
}

/// For the run of an attempt, the commands it runs unasked; `None` for any other run.
pub(crate) fn unattended(tx: &Transaction<'_>, run_id: &str) -> rusqlite::Result<Option<Vec<String>>> {
    let thread: Option<String> =
        tx.query_row("SELECT thread_id FROM runs WHERE id = ?1", [run_id], |r| r.get(0)).optional()?;
    let Some(thread) = thread else { return Ok(None) };
    // The attempt whose wake started the run; else the open one served in its thread (a woken turn).
    let execution: Option<String> = tx
        .query_row(
            "SELECT a.execution_json FROM a2a_attempts a
               JOIN wake_dispatches d ON d.task_id = a.task_id
               JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              WHERE o.subject_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()?;
    let execution = match execution {
        Some(execution) => Some(execution),
        None if thread_in_attempt(tx, &thread)? => tx
            .query_row(
                "SELECT a.execution_json FROM a2a_attempts a JOIN tasks t ON t.task_id = a.task_id
                  WHERE t.serving_thread = ?1 ORDER BY a.created_ms DESC, a.rowid DESC LIMIT 1",
                [&thread],
                |r| r.get(0),
            )
            .optional()?
            .or_else(|| Some(String::new())),
        None => None,
    };
    let listed = execution.map(|text| serde_json::from_str::<Wanted>(&text).map_or_else(|_| Vec::new(), |w| w.commands));
    // Under a ceiling nothing is asked of a person either, and no run has more commands than it names.
    Ok(match (ceiling::of(tx, &thread)?, listed) {
        (Some(allowed), Some(mut listed)) => {
            listed.retain(|command| allowed.contains(command));
            Some(listed)
        }
        (Some(allowed), None) => Some(allowed),
        (None, listed) => listed,
    })
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wanted {
    provider_id: String,
    permission_mode: String,
    model: Option<String>,
    reasoning: Option<String>,
    /// Relative to the root Core serves, with forward slashes; `name:rest` below a work place.
    working_folder: Option<String>,
    /// What the person approved of the work place. Left out for any other folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    place_reference: Option<String>,
    /// The run and Task a `name@id` folder is for. Left out for any other folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<Owner>,
    /// Shell commands that run without asking (`unattended`). Left out when empty, so that the request
    /// of an attempt made before reads as the same one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    commands: Vec<String>,
}

/// What a wake of an attempt runs with, whatever the thread or the role says. `None` for any other task.
pub(crate) fn execution(state: &AppState, task_id: &str) -> rusqlite::Result<Option<Execution>> {
    let row: Option<(String, Option<String>)> = state.runs.with_transaction(|tx| {
        let row = tx
            .query_row("SELECT execution_json, project_json FROM a2a_attempts WHERE task_id = ?1", [task_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        Ok::<_, rusqlite::Error>((row, Vec::new()))
    })?;
    let Some((wanted, project)) = row else { return Ok(None) };
    let wanted: Wanted = serde_json::from_str(&wanted).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let project = match project {
        Some(text) => Some(serde_json::from_str(&text).map_err(|_| rusqlite::Error::InvalidQuery)?),
        None => None,
    };
    Ok(Some(Execution {
        provider_id: wanted.provider_id,
        permission_mode: wanted.permission_mode,
        model: wanted.model,
        reasoning: wanted.reasoning,
        auto_compact_tokens: None,
        profile_id: None,
        memory_refs: Vec::new(),
        project,
        mcp_servers: Vec::new(),
    }))
}

/// The reference of the work place the attempt was approved for.
pub(crate) fn place_reference(state: &AppState, task_id: &str) -> rusqlite::Result<Option<String>> {
    Ok(wanted_of(state, task_id)?.and_then(|wanted| wanted.place_reference))
}

/// The run and Task of the worktree the attempt was approved for.
pub(crate) fn worktree_owner(state: &AppState, task_id: &str) -> rusqlite::Result<Option<Owner>> {
    Ok(wanted_of(state, task_id)?.and_then(|wanted| wanted.worktree))
}

fn wanted_of(state: &AppState, task_id: &str) -> rusqlite::Result<Option<Wanted>> {
    let text: Option<String> = state.runs.with_transaction(|tx| {
        let text = tx
            .query_row("SELECT execution_json FROM a2a_attempts WHERE task_id = ?1", [task_id], |r| r.get(0))
            .optional()?;
        Ok::<_, rusqlite::Error>((text, Vec::new()))
    })?;
    Ok(text.and_then(|text| serde_json::from_str::<Wanted>(&text).ok()))
}

/// Whether the agent's role has deny or ask rules, which are written against the vault.
pub(crate) fn has_folder_rules(tx: &Transaction<'_>, agent_id: &str) -> rusqlite::Result<bool> {
    let role: Option<Option<String>> =
        tx.query_row("SELECT role_id FROM agents WHERE id = ?1", [agent_id], |r| r.get(0)).optional()?;
    Ok(role_rules(tx, role.flatten().as_deref())?.is_some())
}

/// An attempt whose turn could not be started is over: nothing else would end it.
pub(crate) fn fail_unstarted(tx: &Transaction<'_>, ctx: &mut Ctx<'_>) -> rusqlite::Result<()> {
    let rows: Vec<(String, String)> = tx
        .prepare(&format!(
            "SELECT t.task_id, COALESCE(d.last_error, 'not_started') FROM a2a_attempts a
               JOIN tasks t ON t.task_id = a.task_id
               JOIN wake_dispatches d ON d.task_id = t.task_id AND d.status = 'failed'
              WHERE t.state NOT IN {TERMINAL}
                AND NOT EXISTS (SELECT 1 FROM workflow_operations o
                     WHERE o.operation_id = d.dispatch_id AND o.action = 'start_run')"
        ))?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (task_id, reason) in rows {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus {
                task_id: &task_id,
                to: TaskState::Failed,
                message: None,
                source: "scheduler",
                event_id: Some(stable_id("evt", &[&task_id, "not_started"])),
                failure_reason: Some(&reason),
            },
        )
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    }
    Ok(())
}

pub(crate) fn has_unstarted(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    tx.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM a2a_attempts a JOIN tasks t ON t.task_id = a.task_id
               JOIN wake_dispatches d ON d.task_id = t.task_id AND d.status = 'failed'
              WHERE t.state NOT IN {TERMINAL})"
        ),
        [],
        |r| r.get(0),
    )
}

// ---- Errors -----------------------------------------------------------------------------------

struct Refused {
    status: StatusCode,
    code: &'static str,
    message: String,
}

fn refused(status: StatusCode, code: &'static str, message: impl Into<String>) -> Refused {
    Refused { status, code, message: message.into() }
}

fn invalid(message: &str) -> Refused {
    refused(StatusCode::BAD_REQUEST, "invalid_request", message)
}

/// Core will not run these values: nothing is substituted.
fn cannot(code: &'static str, message: &str) -> Refused {
    refused(StatusCode::CONFLICT, code, message)
}

impl From<rusqlite::Error> for Refused {
    fn from(_: rusqlite::Error) -> Self {
        refused(StatusCode::INTERNAL_SERVER_ERROR, "database", "The database could not be used.")
    }
}

impl From<A2aError> for Refused {
    fn from(error: A2aError) -> Self {
        match error {
            A2aError::Database(error) => error.into(),
            A2aError::Denied => cannot("thread_not_bound", "The thread is not the agent's."),
            _ => cannot("task_refused", "The task cannot be made or changed now."),
        }
    }
}

impl From<profiles::ProfileError> for Refused {
    fn from(error: profiles::ProfileError) -> Self {
        match error {
            profiles::ProfileError::NotFound(code, message) => refused(StatusCode::NOT_FOUND, code, message),
            profiles::ProfileError::Conflict(code, message) => refused(StatusCode::CONFLICT, code, message),
            profiles::ProfileError::BadRequest(code, message) => refused(StatusCode::BAD_REQUEST, code, message),
            profiles::ProfileError::Forbidden(code, message) => refused(StatusCode::FORBIDDEN, code, message),
            _ => refused(StatusCode::INTERNAL_SERVER_ERROR, "database", "The database could not be used."),
        }
    }
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        cannot(refusal.code, refusal.message)
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": { "code": self.code, "message": self.message } }))).into_response()
    }
}

async fn run(call: impl FnOnce() -> Result<Value, Refused> + Send + 'static) -> Result<Json<Value>, Refused> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| refused(StatusCode::INTERNAL_SERVER_ERROR, "internal", "Core could not finish the request."))?
        .map(Json)
}

// ---- Routes -----------------------------------------------------------------------------------

/// Behind the service's `coreToken` (`task_waits::routes`).
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/attempts", post(create))
        .route("/a2a/attempts/{key}", get(read))
        .route("/a2a/attempts/{key}/cancel", post(cancel))
        .route("/a2a/agents", get(list_agents).post(create_agent))
}

fn safe_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 200 && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Create {
    key: String,
    agent_id: String,
    brief: String,
    /// The thread of an earlier attempt, to carry on in it; absent for a thread of its own.
    thread_id: Option<String>,
    execution: Wanted,
    /// Sent for a run or Task no person approved (`ceiling`). Left out when absent, so that the
    /// request of an attempt made before reads as the same one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_ceiling: Option<Ceiling>,
}

async fn create(
    State(state): State<Arc<AppState>>,
    body: Result<Json<Create>, JsonRejection>,
) -> Result<Json<Value>, Refused> {
    let Json(body) = body.map_err(|_| invalid("The attempt is not readable."))?;
    run(move || make(&state, body)).await
}

/// The role's published folder rules, and the folder they were published for.
fn role_rules(tx: &Transaction<'_>, role: Option<&str>) -> rusqlite::Result<Option<ProjectInput>> {
    let Some(role) = role else { return Ok(None) };
    let kept: Option<Option<String>> = tx
        .query_row(
            "SELECT project_json FROM thread_execution WHERE thread_id = ?1",
            [a2a_spawn::role_execution_key(role)],
            |r| r.get(0),
        )
        .optional()?;
    Ok(kept
        .flatten()
        .and_then(|text| serde_json::from_str::<ProjectInput>(&text).ok())
        .filter(|project| !project.deny.is_empty() || !project.ask.is_empty()))
}

/// The provider and the permission mode an agent's profile holds it to, found as a run finds them.
fn profile_of(tx: &Transaction<'_>, agent: &agents::Agent) -> profiles::Result<Option<profiles::Profile>> {
    let role_id = match &agent.role_id {
        Some(role) => Some(role.clone()),
        None => agents::read_project_tx(tx, &agent.project_id)?.and_then(|p| p.default_role_id),
    };
    let role = match role_id {
        Some(id) => profiles::read_role_tx(tx, &id)?,
        None => None,
    };
    match agent.profile_id.clone().or_else(|| role.and_then(|r| r.default_profile_id)) {
        Some(id) => Ok(profiles::read_profile_tx(tx, &id)?),
        None => Ok(None),
    }
}

fn plain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 200 && !text.starts_with('-') && !text.chars().any(char::is_control)
}

/// What an attempt that may be run has: its folder and rules, and what is to be made for it.
struct Admitted {
    /// The mode it runs in: the one asked for, or the ceiling where that is lower.
    mode: PermissionMode,
    project: Option<ProjectInput>,
    /// The missing working folder to make, and the root or work place it is made below.
    make: Option<(ProjectInput, std::path::PathBuf)>,
}

fn folder_unavailable() -> Refused {
    cannot("working_folder_unavailable", "The working folder is not available.")
}

/// Claude is given only reading tools and every other call is refused by Core. The synthetic ACP fixture refuses
/// writes itself. The sandbox and approval settings of the other CLIs have not been shown to do the same.
fn enforces_read_only(provider_id: &str, protocol: ProtocolFamily) -> bool {
    protocol == ProtocolFamily::SdkStream || provider_id == "acp-synthetic"
}

/// Whether the values can be run now.
fn admit(state: &AppState, tx: &Transaction<'_>, body: &Create, worker_declared: bool) -> Result<Admitted, Refused> {
    let settings: a2a_service::Managed = a2a_service::managed_tx(tx)?;
    if !settings.enabled {
        return Err(cannot("managed_tasks_are_off", "Managed tasks are off."));
    }
    let agent = agents::read_agent_tx(tx, &body.agent_id)?
        .filter(|agent| agent.status != "archived")
        .ok_or_else(|| cannot("agent_not_available", "The agent is unknown or archived."))?;
    let wanted = &body.execution;
    let adapter = state
        .providers
        .get_adapter(&wanted.provider_id)
        .ok_or_else(|| cannot("provider_not_available", "Core has no such provider."))?;
    let mode = PermissionMode::parse(&wanted.permission_mode).map_err(|_| invalid("Unknown permission mode."))?;
    if matches!(mode, PermissionMode::Plan | PermissionMode::ApprovalRequired) {
        return Err(cannot("mode_not_allowed", "An attempt runs unattended: nobody would be asked in this mode."));
    }
    if !adapter.capabilities().allowed_permission_modes.contains(&mode) {
        return Err(cannot("mode_not_allowed", "The provider does not offer this permission mode."));
    }
    // A read-only attempt may be repeated by itself and its result used, so only a provider known to refuse
    // every change in that mode may run one.
    if mode == PermissionMode::ReadOnly && !enforces_read_only(&wanted.provider_id, adapter.capabilities().protocol) {
        return Err(cannot("read_only_not_enforced", "The provider is not known to hold a run to read-only."));
    }
    // A thread once held to a ceiling stays held, whatever this request says.
    let ceiled = body.permission_ceiling.is_some()
        || match &body.thread_id {
            Some(thread) => ceiling::of(tx, thread)?.is_some(),
            None => false,
        };
    let mode = if ceiled {
        let mode = ceiling::lower(mode);
        if !ceiling::holds(&wanted.provider_id, adapter.capabilities().protocol)
            || !adapter.capabilities().allowed_permission_modes.contains(&mode)
        {
            return Err(cannot(ceiling::NOT_ENFORCED, "The provider cannot be held to the permission ceiling."));
        }
        // Work a fuller turn left running there would go on above the ceiling.
        if let Some(thread) = &body.thread_id
            && tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM background_tasks b JOIN provider_sessions s ON s.id = b.session_id
                   JOIN runs r ON r.id = s.last_run_id
                  WHERE s.thread_id = ?1 AND b.status = 'running' AND r.permission_mode = 'full_access')",
                [thread],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(cannot(ceiling::NOT_ENFORCED, "The thread has background work with full access."));
        }
        mode
    } else {
        mode
    };
    if !wanted.commands.is_empty() {
        if adapter.capabilities().protocol != ProtocolFamily::SdkStream {
            return Err(cannot("commands_not_applicable", "The provider cannot be held to a list of commands."));
        }
        if mode != PermissionMode::WorkspaceWrite {
            return Err(invalid("Commands go with workspace_write only."));
        }
        if wanted.commands.len() > unattended::MAX_COMMANDS || !wanted.commands.iter().all(|c| unattended::valid_entry(c)) {
            return Err(invalid("A command is not usable: letters, digits, space and _-./:=+ only, and a final ` *`."));
        }
    }
    if let Some(profile) = profile_of(tx, &agent)? {
        if profile.provider_id != wanted.provider_id {
            return Err(cannot("provider_not_allowed", "The agent's profile has another provider."));
        }
        if let Some(limit) = profile.permission_mode.as_deref().and_then(|m| PermissionMode::parse(m).ok())
            && profiles::permission_rank(mode) > profiles::permission_rank(limit)
        {
            return Err(cannot("mode_not_allowed", "The permission mode exceeds the agent's profile."));
        }
    }
    if mode == PermissionMode::FullAccess && !settings.allow_full_access {
        return Err(cannot("full_access_not_allowed", "Unattended full access is not allowed in Core's settings."));
    }
    if [&wanted.model, &wanted.reasoning].into_iter().flatten().any(|text| !plain(text)) {
        return Err(invalid("The model or reasoning level is not usable."));
    }
    let rules = role_rules(tx, agent.role_id.as_deref())?;
    // Only Claude applies deny and ask rules, and none is shown to hold in full access: a restriction
    // that cannot be held refuses the start.
    if rules.is_some() && adapter.capabilities().protocol != ProtocolFamily::SdkStream {
        return Err(cannot("folder_rules_not_applicable", "The provider cannot apply the role's deny and ask rules."));
    }
    if rules.is_some() && mode == PermissionMode::FullAccess {
        return Err(cannot("folder_rules_not_applicable", "The role's deny and ask rules are not held in full access."));
    }
    // A folder rule that asks before a shell command wants a person, and a listed command is run without one.
    let asks_shell = |rule: &String| rule.starts_with("Bash") || rule.starts_with("PowerShell");
    if !wanted.commands.is_empty() && rules.as_ref().is_some_and(|r| r.ask.iter().any(asks_shell)) {
        return Err(cannot("commands_not_applicable", "The role's folder rules ask before shell commands."));
    }
    // `.` is the root Core serves, where a run without a folder works. Folder rules are kept for a folder
    // below it, so they cannot go there.
    // A thread that worked in a place is carried on only in that place: what it read there goes nowhere else.
    if let Some(thread) = &body.thread_id
        && let Some(bound) = work_places::binding(tx, thread)?
        && wanted.working_folder.as_deref().and_then(work_places::name_of) != Some(bound.place.as_str())
    {
        return Err(work_places::CHANGED.into());
    }
    if let Some(folder) = wanted.working_folder.as_deref().filter(|folder| work_places::is_place_folder(folder)) {
        return admit_place(state, tx, body, folder, mode, adapter.as_ref(), rules.is_some(), worker_declared);
    }
    if wanted.worktree.is_some() {
        return Err(invalid("A run and Task go with a folder in a worktree only."));
    }
    if wanted.place_reference.is_some() {
        return Err(invalid("A place reference goes with a folder in a place only."));
    }
    let at_root = wanted.working_folder.as_deref() == Some(".");
    if at_root && rules.is_some() {
        return Err(cannot("working_folder_unavailable", "With the role's folder rules, name a folder below the root."));
    }
    let project = match (&wanted.working_folder, rules) {
        (None, None) => None,
        _ if at_root => None,
        (folder, rules) => {
            let rules = rules.unwrap_or_else(|| ProjectInput {
                working_folder: String::new(),
                additional_folders: Vec::new(),
                deny: Vec::new(),
                ask: Vec::new(),
                root_marker: None,
            });
            // With none assigned, the rules keep the folder they were published for.
            Some(ProjectInput {
                working_folder: folder.clone().unwrap_or(rules.working_folder),
                additional_folders: Vec::new(),
                ..rules
            })
        }
    };
    let mut make = None;
    if let Some(project) = &project {
        let root = crate::database_path::resolve_provider_root().ok_or_else(folder_unavailable)?;
        if crate::project_launch::resolve(project, &root).is_none() {
            if !crate::project_launch::can_create_working_folder(project, &root) {
                return Err(folder_unavailable());
            }
            if mode == PermissionMode::ReadOnly {
                return Err(cannot(
                    "working_folder_unavailable",
                    "The working folder does not exist, and a read-only attempt creates nothing.",
                ));
            }
            make = Some((project.clone(), root));
        }
    }
    Ok(Admitted { mode, project, make })
}

/// The part of `admit` for a folder in a work place. The reference is compared here, in the
/// transaction that admits the attempt.
fn admit_place(
    state: &AppState, tx: &Transaction<'_>, body: &Create, folder: &str, mode: PermissionMode,
    adapter: &dyn ProviderAdapter, has_rules: bool, worker_declared: bool,
) -> Result<Admitted, Refused> {
    let mut found = state.places.find(folder, Some(adapter), has_rules)?;
    if body.execution.place_reference.as_deref() != Some(found.place.reference.as_str()) {
        return Err(work_places::CHANGED.into());
    }
    match &found.worktree {
        Some(id) => {
            let owner = body.execution.worktree.as_ref();
            found.root = worktrees::admitted(tx, id, &found.place.name, &found.place.reference, owner)??;
        }
        None if body.execution.worktree.is_some() => {
            return Err(invalid("A run and Task go with a folder in a worktree only."));
        }
        None => {}
    }
    if !worker_declared {
        return Err(work_places::OLD_WORKER.into());
    }
    let mut make = None;
    if found.launch().is_none() {
        let missing = found.missing().ok_or_else(folder_unavailable)?;
        if mode == PermissionMode::ReadOnly {
            return Err(cannot(
                "working_folder_unavailable",
                "The working folder does not exist, and a read-only attempt creates nothing.",
            ));
        }
        make = Some((missing, found.root.clone()));
    }
    let project = ProjectInput {
        working_folder: folder.to_owned(),
        additional_folders: Vec::new(),
        deny: Vec::new(),
        ask: Vec::new(),
        root_marker: None,
    };
    Ok(Admitted { mode, project: Some(project), make })
}

fn make(state: &AppState, body: Create) -> Result<Value, Refused> {
    if !safe_key(&body.key) {
        return Err(invalid("The key is not usable."));
    }
    if body.brief.trim().is_empty() || body.brief.chars().count() > MAX_BRIEF || body.brief.contains(&state.token) {
        return Err(invalid("The brief is empty or too long."));
    }
    let request = serde_json::to_string(&body).map_err(|_| invalid("The attempt is not readable."))?;
    // Asked of a worker process before the transaction, which starts none.
    let worker_declared = body.execution.working_folder.as_deref().is_some_and(work_places::is_place_folder)
        && work_places::runs_enabled()
        && state
            .providers
            .get_adapter(&body.execution.provider_id)
            .filter(|adapter| adapter.runs_in_places())
            .is_some_and(|adapter| {
                let folder = body.execution.working_folder.as_deref().unwrap_or_default();
                let worktree = work_places::name_of(folder).is_some_and(|name| name.contains('@'));
                work_places::worker_declares(adapter.as_ref(), worktree)
            });
    state.runs.with_transaction(|tx| {
        let known: Option<(Option<String>, Option<i64>)> = tx
            .query_row("SELECT request_json, cancelled_ms FROM a2a_attempts WHERE key = ?1", [&body.key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        if let Some((kept, cancelled)) = known {
            // A key cancelled before its create has no request: nothing is started for it, ever.
            return match kept {
                Some(kept) if kept != request => {
                    Err(cannot("idempotency_conflict", "The key was used for another attempt."))
                }
                None if cancelled.is_none() => Err(Refused::from(rusqlite::Error::InvalidQuery)),
                _ => Ok((view(tx, &body.key)?, Vec::new())),
            };
        }
        let Admitted { mode, project: folder, make } = admit(state, tx, &body, worker_declared)?;
        let task_id = stable_id("attempt", &[&body.key]);
        let kept = Wanted { permission_mode: mode.as_str().to_owned(), ..body.execution.clone() };
        let execution = serde_json::to_string(&kept).map_err(|_| invalid("The execution is not readable."))?;
        let project = folder
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| invalid("The folder is not readable."))?;
        // Before the task: what is decided on its creation already knows it for an attempt.
        tx.execute(
            "INSERT INTO a2a_attempts (key, task_id, request_json, execution_json, project_json, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![body.key, task_id, request, execution, project, now_ms()],
        )?;
        let mut new = NewTask::new(Mechanism::Managed);
        new.task_id = Some(task_id);
        new.assignee_agent = Some(body.agent_id.clone());
        new.serving_thread = body.thread_id.clone();
        authz::authorize_create(tx, &Caller::System, &mut new, None)?;
        new.message = Some(Message {
            message_id: stable_id("brief", &[&body.key]),
            context_id: None,
            task_id: None,
            role: Role::Agent,
            parts: vec![Part::text(&body.brief)],
            metadata: None,
            extensions: Vec::new(),
            reference_task_ids: Vec::new(),
        });
        let mut ctx = Ctx::new(now_ms(), &crate::a2a::decider::PolicyDecider);
        manager::create_task(tx, &mut ctx, new)?;
        // A thread of its own is held from its first run; a continued one from now.
        if body.permission_ceiling.is_some()
            && let Some(thread) = &body.thread_id
        {
            ceiling::bind(tx, thread, &body.execution.commands)?;
        }
        // Last, so that a refused attempt leaves nothing behind.
        if let Some((folder, root)) = &make
            && !crate::project_launch::create_working_folder(folder, root)
        {
            return Err(folder_unavailable());
        }
        Ok::<_, Refused>((view(tx, &body.key)?, ctx.feed))
    })
}

/// A run of the attempt: `(id, status, error, usage, thread)`.
type RunRow = (String, String, Option<String>, Option<String>, String);

/// The attempt's own turns, and those its background work woke before the thread's next task.
fn runs_of(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<Vec<RunRow>> {
    tx.prepare(
        "WITH own AS (
            SELECT r.rowid AS at, r.id, r.thread_id FROM wake_dispatches d
              JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              JOIN runs r ON r.id = o.subject_id
             WHERE d.task_id = ?1),
         first AS (SELECT at, thread_id FROM own ORDER BY at LIMIT 1),
         next AS (SELECT MIN(r.rowid) AS at FROM wake_dispatches d
              JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              JOIN runs r ON r.id = o.subject_id
              JOIN first ON first.thread_id = r.thread_id AND r.rowid > first.at
             WHERE d.task_id != ?1)
         SELECT r.id, r.status, r.error_message, r.usage, r.thread_id FROM runs r
          WHERE r.id IN (SELECT id FROM own)
             OR EXISTS (SELECT 1 FROM first, next, run_snapshots s
                  WHERE s.run_id = r.id AND s.spawn_source = 'background_task' AND r.thread_id = first.thread_id
                    AND r.rowid > first.at AND (next.at IS NULL OR r.rowid < next.at))
          ORDER BY r.rowid",
    )?
    .query_map([task_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
    .collect()
}

fn view(tx: &Transaction<'_>, key: &str) -> Result<Value, Refused> {
    let (task_id, execution, project, cancelled): (Option<String>, Option<String>, Option<String>, Option<i64>) = tx
        .query_row(
            "SELECT task_id, execution_json, project_json, cancelled_ms FROM a2a_attempts WHERE key = ?1",
            [key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "attempt_not_found", "No such attempt."))?;
    let Some(task_id) = task_id else {
        // Cancelled before it was created.
        return Ok(json!({
            "key": key, "cancelled": true, "ended": true, "state": TaskState::Canceled.as_str(),
            "taskId": null, "threadId": null, "runs": [], "backgroundRunning": 0, "interrupted": false,
            "failureReason": null, "blockedReason": null, "lastActivityAt": cancelled.map(rfc3339),
            "waitingForApproval": false,
        }));
    };
    let task = manager::read_task(tx, &task_id)?;
    let runs = runs_of(tx, &task_id)?;
    let thread = task.serving_thread.clone().or_else(|| runs.first().map(|run| run.4.clone()));
    let background: i64 = match &thread {
        Some(thread) => tx.query_row(
            "SELECT COUNT(*) FROM background_tasks JOIN provider_sessions ON id = session_id
              WHERE thread_id = ?1 AND status = 'running'",
            [thread],
            |r| r.get(0),
        )?,
        None => 0,
    };
    let live = runs.iter().any(|run| matches!(run.1.as_str(), "queued" | "running"));
    let mut last = task.state_changed_ms;
    let mut waiting = false;
    for run in &runs {
        let seen: Option<i64> =
            tx.query_row("SELECT MAX(created_at_ms) FROM durable_events WHERE run_id = ?1", [&run.0], |r| r.get(0))?;
        last = last.max(seen.unwrap_or(0));
        waiting |= tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM local_inbox WHERE run_id = ?1 AND status = 'open')",
            [&run.0],
            |r| r.get::<_, bool>(0),
        )?;
    }
    let blocked: Option<String> = tx
        .query_row("SELECT reason FROM a2a_blocked WHERE task_id = ?1", [&task_id], |r| r.get(0))
        .optional()?;
    let parsed = |text: Option<String>| text.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let project = parsed(project);
    let count = |name: &str| project.as_ref().and_then(|p| p[name].as_array()).map_or(0, Vec::len);
    Ok(json!({
        "key": key,
        "cancelled": cancelled.is_some(),
        "ended": task.state.is_terminal() && !live && background == 0,
        "state": task.state.as_str(),
        "taskId": task_id,
        "threadId": thread,
        "runs": runs.iter().map(|(id, status, error, usage, _)| json!({
            "id": id, "status": status, "error": error, "usage": parsed(usage.clone()),
        })).collect::<Vec<_>>(),
        "backgroundRunning": background,
        "interrupted": runs.iter().any(|run| run.2.as_deref() == Some(INTERRUPTED)),
        "failureReason": task.failure_reason,
        "blockedReason": blocked.filter(|_| !task.state.is_terminal()),
        "lastActivityAt": rfc3339(last),
        "waitingForApproval": waiting,
        "execution": parsed(execution),
        "folderRules": { "deny": count("deny"), "ask": count("ask") },
    }))
}

async fn read(State(state): State<Arc<AppState>>, Path(key): Path<String>) -> Result<Json<Value>, Refused> {
    run(move || state.runs.with_transaction(|tx| Ok::<_, Refused>((view(tx, &key)?, Vec::new())))).await
}

async fn cancel(State(state): State<Arc<AppState>>, Path(key): Path<String>) -> Result<Json<Value>, Refused> {
    run(move || stop(&state, &key)).await
}

/// Cancels by key, also before the create has arrived: the key then starts nothing.
fn stop(state: &AppState, key: &str) -> Result<Value, Refused> {
    if !safe_key(key) {
        return Err(invalid("The key is not usable."));
    }
    let found = state.runs.with_transaction(|tx| {
        let task: Option<Option<String>> =
            tx.query_row("SELECT task_id FROM a2a_attempts WHERE key = ?1", [key], |r| r.get(0)).optional()?;
        let mut ctx = Ctx::new(now_ms(), &crate::a2a::decider::PolicyDecider);
        match &task {
            None => {
                tx.execute(
                    "INSERT INTO a2a_attempts (key, created_ms, cancelled_ms) VALUES (?1, ?2, ?2)",
                    params![key, ctx.now],
                )?;
            }
            Some(task) => {
                tx.execute(
                    "UPDATE a2a_attempts SET cancelled_ms = COALESCE(cancelled_ms, ?2) WHERE key = ?1",
                    params![key, ctx.now],
                )?;
                if let Some(task) = task
                    && !manager::read_task(tx, task)?.state.is_terminal()
                {
                    manager::cancel_task(tx, &mut ctx, task, "system")?;
                }
            }
        }
        let now = view(tx, key)?;
        Ok::<_, Refused>((now, ctx.feed))
    })?;
    // The turn and what it left running are stopped here, not only when the scheduler comes by.
    for run in found["runs"].as_array().into_iter().flatten() {
        if matches!(run["status"].as_str(), Some("queued" | "running"))
            && let Some(id) = run["id"].as_str()
        {
            let _ = provider_http::stop_run(state, id);
        }
    }
    if found["backgroundRunning"].as_i64().unwrap_or(0) > 0
        && let Some(thread) = found["threadId"].as_str()
    {
        for session in state.runs.provider_sessions()? {
            if session.thread_id == thread && session.state != "closed" {
                sessions_http::end(state, &session.id, "stopped", "stopped");
            }
        }
    }
    state.runs.with_transaction(|tx| Ok::<_, Refused>((view(tx, key)?, Vec::new())))
}

// ---- Agents -----------------------------------------------------------------------------------

fn agent_view(tx: &Transaction<'_>, agent: &agents::Agent) -> Result<Value, Refused> {
    let profile = profile_of(tx, agent)?;
    let rules = role_rules(tx, agent.role_id.as_deref())?;
    Ok(json!({
        "id": agent.id,
        "name": agent.name,
        "projectId": agent.project_id,
        "roleId": agent.role_id,
        "status": agent.status,
        "providerId": profile.as_ref().map(|p| &p.provider_id),
        "permissionMode": profile.as_ref().and_then(|p| p.permission_mode.as_ref()),
        "folderRules": rules.map(|r| json!({ "deny": r.deny.len(), "ask": r.ask.len() })),
    }))
}

async fn list_agents(State(state): State<Arc<AppState>>) -> Result<Json<Value>, Refused> {
    run(move || {
        let listed = state.runs.list_agents(None)?;
        let places = state.places.read();
        let providers: Vec<Value> = state
            .providers
            .usable()
            .map(|(id, capabilities)| {
                json!({
                    "id": id,
                    "permissionModes": capabilities.allowed_permission_modes.iter()
                        .filter(|m| **m != PermissionMode::ReadOnly || enforces_read_only(id, capabilities.protocol))
                        .map(|m| m.as_str()).collect::<Vec<_>>(),
                    "appliesFolderRules": capabilities.protocol == ProtocolFamily::SdkStream,
                    "allowsCommands": capabilities.protocol == ProtocolFamily::SdkStream,
                })
            })
            .collect();
        state.runs.with_transaction(|tx| {
            let settings = a2a_service::managed_tx(tx)?;
            // Names to offer: those published for roles. Core cannot tell whether a name is valid.
            let published: Vec<(String, String)> = tx
                .prepare(
                    "SELECT DISTINCT provider_id, model FROM thread_execution
                      WHERE thread_id LIKE 'role:%' AND model IS NOT NULL ORDER BY model",
                )?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let providers: Vec<Value> = providers
                .into_iter()
                .map(|mut provider| {
                    let models: Vec<&String> =
                        published.iter().filter(|(id, _)| provider["id"] == id.as_str()).map(|(_, model)| model).collect();
                    provider["models"] = json!(models);
                    provider
                })
                .collect();
            let projects: Vec<Value> = tx
                .prepare("SELECT id, name FROM projects ORDER BY id")?
                .query_map([], |r| Ok(json!({ "id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)? })))?
                .collect::<rusqlite::Result<_>>()?;
            let agents = listed.iter().map(|a| agent_view(tx, a)).collect::<Result<Vec<_>, _>>()?;
            Ok::<_, Refused>((
                json!({
                    "managedTasks": settings.enabled,
                    "allowFullAccess": settings.allow_full_access,
                    "providers": providers,
                    "projects": projects,
                    "agents": agents,
                    "places": places.places,
                    "ignoredPlaces": places.ignored,
                }),
                Vec::new(),
            ))
        })
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NewAgent {
    id: Option<String>,
    name: String,
    project_id: String,
}

async fn create_agent(
    State(state): State<Arc<AppState>>,
    body: Result<Json<NewAgent>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), Refused> {
    let Json(body) = body.map_err(|_| invalid("The agent is not readable."))?;
    let made = run(move || {
        let name = body.name.trim().to_owned();
        if name.is_empty() || name.len() > 200 || name.contains(&state.token) || body.id.as_deref().is_some_and(|id| !safe_key(id)) {
            return Err(invalid("The name or id is not usable."));
        }
        let agent = state.runs.create_agent(agents::CreateAgentInput {
            id: body.id,
            name,
            project_id: body.project_id,
            role_id: None,
            profile_id: None,
            memory_refs: Vec::new(),
            status: "active".to_owned(),
        })?;
        state.runs.with_transaction(|tx| Ok::<_, Refused>((json!({ "agent": agent_view(tx, &agent)? }), Vec::new())))
    })
    .await?;
    Ok((StatusCode::CREATED, made))
}

#[cfg(test)]
mod read_only_tests {
    use super::*;

    #[test]
    fn read_only_attempts_need_a_provider_that_holds_to_it() {
        assert!(enforces_read_only("claude", ProtocolFamily::SdkStream));
        assert!(enforces_read_only("acp-synthetic", ProtocolFamily::Acp));
        for (id, protocol) in [("codex", ProtocolFamily::AppServer), ("opencode", ProtocolFamily::Acp)] {
            assert!(!enforces_read_only(id, protocol), "{id}");
        }
    }
}
