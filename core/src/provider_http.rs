use crate::a2a::approval::Again;
use crate::agents_http::check_memory_ref_list;
use crate::process_ownership::{OwnedProcessControl, TERMINATE_TIMEOUT};
use crate::profiles::{self, ResolveRunInput};
use crate::profiles_http::map_profile_error;
use crate::project_launch::{self, ProjectInput, ProjectLaunch};
use crate::work_places;
use crate::database_path;
use crate::turn_images;
use crate::provider::{Answer, Decision, McpServer, ProviderAdapter, ProtocolFamily, ProviderDescriptor, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::runs::{RunState, Thread, ThreadRun};
use crate::{AppState, sessions_http, thread_execution, workflow};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub(crate) struct ActiveRunCancels {
    flags: Mutex<BTreeMap<String, Arc<AtomicBool>>>,
}

impl ActiveRunCancels {
    pub(crate) fn new() -> Self {
        Self {
            flags: Mutex::new(BTreeMap::new()),
        }
    }

    pub(crate) fn register(&self, run_id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        let mut flags = self.flags.lock().unwrap_or_else(|poison| poison.into_inner());
        flags.insert(run_id.to_owned(), flag.clone());
        flag
    }

    fn mark_cancelled(&self, run_id: &str) {
        let flags = self.flags.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(flag) = flags.get(run_id) {
            flag.store(true, Ordering::Release);
        }
    }

    pub(crate) fn unregister(&self, run_id: &str) {
        let mut flags = self.flags.lock().unwrap_or_else(|poison| poison.into_inner());
        flags.remove(run_id);
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/providers", get(list_providers))
        .route("/threads", post(create_thread))
        .route("/threads/{id}/runs", post(start_run))
        .route("/threads/{id}/runs/withdraw", post(withdraw_start))
        .route("/runs/{id}/cancel", post(cancel_run))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProvidersResponse {
    providers: Vec<ProviderDescriptor>,
}

async fn list_providers(State(state): State<Arc<AppState>>) -> Json<ProvidersResponse> {
    Json(ProvidersResponse {
        providers: state.providers.list_descriptors(),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateThreadRequest {
    thread_id: Option<String>,
    parent_thread_id: Option<String>,
    role_id: Option<String>,
    profile_id: Option<String>,
    project_id: Option<String>,
    agent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartRunRequest {
    operation_id: String,
    provider_id: Option<String>,
    role_id: Option<String>,
    profile_id: Option<String>,
    project_id: Option<String>,
    agent_id: Option<String>,
    memory_refs: Option<Vec<String>>,
    spawn_source: Option<String>,
    prompt: String,
    resume_session_id: Option<String>,
    permission_mode: Option<String>,
    #[serde(default)]
    mcp_servers: Vec<McpServer>,
    model: Option<String>,
    reasoning: Option<String>,
    auto_compact_tokens: Option<u64>,
    project: Option<ProjectInput>,
    #[serde(default)]
    images: Vec<turn_images::TurnImageInput>,
}

async fn create_thread(
    State(state): State<Arc<AppState>>,
    body: String,
) -> Result<(StatusCode, Json<Thread>), Response> {
    let req = if body.trim().is_empty() {
        CreateThreadRequest {
            thread_id: None,
            parent_thread_id: None,
            role_id: None,
            profile_id: None,
            project_id: None,
            agent_id: None,
        }
    } else {
        serde_json::from_str::<CreateThreadRequest>(&body)
            .map_err(|_| StatusCode::BAD_REQUEST.into_response())?
    };
    if let Some(ref id) = req.thread_id {
        check_identifier(&state, id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref parent) = req.parent_thread_id {
        check_identifier(&state, parent).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref role) = req.role_id {
        check_identifier(&state, role).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref profile) = req.profile_id {
        check_identifier(&state, profile).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref project) = req.project_id {
        check_identifier(&state, project).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref agent) = req.agent_id {
        check_identifier(&state, agent).map_err(IntoResponse::into_response)?;
    }
    let thread = tokio::task::spawn_blocking(move || {
        state.runs.create_thread_with_options(
            req.thread_id.as_deref(),
            req.parent_thread_id.as_deref(),
            req.role_id.as_deref(),
            req.profile_id.as_deref(),
            req.project_id.as_deref(),
            req.agent_id.as_deref(),
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(map_profile_error)?;
    Ok((StatusCode::CREATED, Json(thread)))
}

/// Why `start_run` creates no run on a thread held to a work place.
const IN_A_PLACE: &str = "thread_in_a_place";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WithdrawRequest {
    operation_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Withdrawn {
    /// The run the start had made; `null` where it had made none.
    run_id: Option<String>,
    /// That run was over already, so it was left as it ended. Otherwise it is stopped now.
    ended: bool,
}

async fn withdraw_start(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    RawQuery(query): RawQuery,
    Json(req): Json<WithdrawRequest>,
) -> Result<Json<Withdrawn>, Response> {
    check_identifier(&state, &req.operation_id).map_err(IntoResponse::into_response)?;
    tokio::task::spawn_blocking(move || {
        let run_id = state.runs.withdraw_start(&thread_id, &req.operation_id)?;
        // As `cancel_run`: a person's Stop cancels the task the run was doing.
        let by_person = query.as_deref() == Some("stop=person");
        let ended = match &run_id {
            Some(run) => !stop_live_run(&state, run, by_person)?,
            None => false,
        };
        Ok(Json(Withdrawn { run_id, ended }))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(|error| map_workflow_error(error).into_response())
}

/// Starts a turn in a task of its own. A caller that gives up closes its connection, which drops
/// the request; the run it already recorded still has to be launched, or it stays `queued` and
/// keeps every later turn off the thread.
async fn start_run(
    state: State<Arc<AppState>>,
    thread_id: Path<String>,
    input: Result<Json<StartRunRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ThreadRun>), Response> {
    tokio::spawn(admit_and_launch(state, thread_id, input))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
}

async fn admit_and_launch(
    State(state): State<Arc<AppState>>,
    Path(thread_id): Path<String>,
    input: Result<Json<StartRunRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ThreadRun>), Response> {
    let mut req = match input {
        Ok(Json(req)) => req,
        Err(_) => return Err(StatusCode::BAD_REQUEST.into_response()),
    };

    check_identifier(&state, &req.operation_id).map_err(IntoResponse::into_response)?;
    if let Some(ref provider_id) = req.provider_id {
        check_identifier(&state, provider_id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref role_id) = req.role_id {
        check_identifier(&state, role_id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref profile_id) = req.profile_id {
        check_identifier(&state, profile_id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref project_id) = req.project_id {
        check_identifier(&state, project_id).map_err(IntoResponse::into_response)?;
    }
    if let Some(ref agent_id) = req.agent_id {
        check_identifier(&state, agent_id).map_err(IntoResponse::into_response)?;
    }
    let memory_refs = req.memory_refs.unwrap_or_default();
    check_memory_ref_list(&state, &memory_refs)?;
    if let Some(ref spawn_source) = req.spawn_source {
        check_identifier(&state, spawn_source).map_err(IntoResponse::into_response)?;
    }
    check_prompt(&state, &req.prompt).map_err(IntoResponse::into_response)?;
    if req.mcp_servers.len() > crate::provider::MAX_MCP_SERVERS
        || req.mcp_servers.iter().any(|server| !server.is_valid(&state.token))
    {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    if let Some(ref model) = req.model {
        // Reaches CLI arguments and protocol fields, so it must not read as a flag.
        if model.is_empty()
            || model.len() > 200
            || model.starts_with('-')
            || model.contains(&state.token)
            || model.chars().any(char::is_control)
        {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
    }
    if let Some(ref reasoning) = req.reasoning {
        // A level name such as `high`; it reaches CLI options and protocol fields.
        if reasoning.is_empty()
            || reasoning.len() > 32
            || !reasoning.bytes().all(|b| b.is_ascii_lowercase())
        {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
    }
    if req.auto_compact_tokens.is_some_and(|tokens| !(MIN_AUTO_COMPACT_TOKENS..=MAX_AUTO_COMPACT_TOKENS).contains(&tokens)) {
        return Err(StatusCode::BAD_REQUEST.into_response());
    }
    // A wake may have moved the conversation to a session the surface has not heard of.
    if let (Some(given), Some(provider)) = (&req.resume_session_id, &req.provider_id) {
        let current = state.runs.with_transaction(|tx| {
            let current = thread_execution::continued_session(tx, &thread_id, provider, given)?;
            Ok::<_, rusqlite::Error>((current, Vec::new()))
        });
        req.resume_session_id = Some(current.map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?);
    }
    if let Some(ref session_id) = req.resume_session_id {
        if session_id.is_empty()
            || session_id.len() > 256
            || session_id.contains(&state.token)
            || !session_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
    }

    // Before anything is created: a turn whose images cannot be given does not run.
    let images = if req.images.is_empty() {
        Vec::new()
    } else {
        let takes_images = req.provider_id.as_deref()
            .and_then(|id| state.providers.get_adapter(id))
            .is_some_and(|adapter| matches!(
                adapter.capabilities().protocol,
                ProtocolFamily::SdkStream | ProtocolFamily::AppServer,
            ));
        if !takes_images {
            return Err(StatusCode::BAD_REQUEST.into_response());
        }
        let inputs = std::mem::take(&mut req.images);
        tokio::task::spawn_blocking(move || {
            database_path::resolve_provider_root()
                .and_then(|root| turn_images::resolve(&inputs, &root))
        })
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .ok_or_else(|| StatusCode::BAD_REQUEST.into_response())?
    };

    let project = match &req.project {
        Some(input) => Some(
            database_path::resolve_provider_root()
                .and_then(|root| project_launch::resolve(input, &root))
                .ok_or_else(|| {
                    map_profile_error(profiles::ProfileError::Forbidden(
                        "working_folder_invalid",
                        format!(
                            "'{}' is not a folder this Core may work in.",
                            input.working_folder
                        ),
                    ))
                })?,
        ),
        None => None,
    };

    // A thread the plugin described gets Core's `grimoire` server, in place of one it sent.
    let tool_state = state.clone();
    let tool_thread = thread_id.clone();
    let grimoire = tokio::task::spawn_blocking(move || {
        tool_state.inbox_tools.server_for(&tool_state.runs, &tool_thread)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
    if let Some(grimoire) = grimoire {
        req.mcp_servers.retain(|server| server.name != grimoire.name);
        req.mcp_servers.push(grimoire);
    }

    let db_state = state.clone();
    let db_thread_id = thread_id.clone();
    let db_operation_id = req.operation_id.clone();
    let db_provider_id = req.provider_id.clone();
    let db_role_id = req.role_id.clone();
    let db_profile_id = req.profile_id.clone();
    let db_project_id = req.project_id.clone();
    let db_agent_id = req.agent_id.clone();
    let kept_memory_refs = memory_refs.clone();
    let db_memory_refs = memory_refs;
    let db_permission_mode = req.permission_mode.clone();
    let db_resume_session_id = req.resume_session_id.clone();
    let db_spawn_source = req.spawn_source.clone();
    // Kept, before the fields are moved on, so that a wake can run this thread the same way.
    let execution_input = (
        req.mcp_servers.iter().filter(|server| !crate::inbox_tools::is_grimoire_server(&server.name)).cloned().collect::<Vec<_>>(),
        req.project.clone(),
    );
    let db_settings = launch_fingerprint(
        req.model.as_deref(), req.reasoning.as_deref(), req.auto_compact_tokens, &req.mcp_servers,
        project.as_ref(),
    );

    let (created, thread_run, resolved_opt) = tokio::task::spawn_blocking(move || {
        let resolve_input = ResolveRunInput {
            thread_id: &db_thread_id,
            project_id: db_project_id.as_deref(),
            agent_id: db_agent_id.as_deref(),
            memory_refs: &db_memory_refs,
            provider_id: db_provider_id.as_deref(),
            role_id: db_role_id.as_deref(),
            profile_id: db_profile_id.as_deref(),
            permission_mode: db_permission_mode.as_deref(),
            resume_session_id: db_resume_session_id.as_deref(),
            spawn_source: db_spawn_source.as_deref(),
        };
        sessions_http::reap_exited(&db_state);
        // A thread that works in a place takes no turn from a client, also one that names no folder.
        let admit = |tx: &rusqlite::Transaction<'_>| {
            Ok(work_places::binding(tx, &db_thread_id)?.map(|_| IN_A_PLACE))
        };
        db_state.runs.create_provider_run_admitted(
            &db_state.providers,
            &db_operation_id,
            &resolve_input,
            &db_settings,
            crate::a2a_serve::limit::Origin::Person,
            &admit,
        )
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    .map_err(|error| match error {
        profiles::ProfileError::Conflict("dispatch_not_admitted", reason) if reason == IN_A_PLACE => {
            map_profile_error(profiles::ProfileError::Forbidden(
                "place_not_supported",
                "This thread works in a work place; only attempts and their wakes run in it.".to_owned(),
            ))
        }
        profiles::ProfileError::Conflict("dispatch_not_admitted", reason) if reason == crate::ceiling::NOT_ENFORCED => {
            map_profile_error(profiles::ProfileError::Forbidden(
                crate::ceiling::NOT_ENFORCED,
                "This thread runs under a permission ceiling that the provider cannot be held to.".to_owned(),
            ))
        }
        profiles::ProfileError::Conflict("dispatch_not_admitted", reason) if reason == work_places::HAS_RULES.code => {
            map_profile_error(profiles::ProfileError::Forbidden(
                work_places::HAS_RULES.code,
                "The role's deny and ask rules are not held in full access.".to_owned(),
            ))
        }
        error => map_profile_error(error),
    })?;

    if !created {
        return Ok((StatusCode::OK, Json(thread_run)));
    }
    let Some(resolved) = resolved_opt else {
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    };

    let execution = thread_execution::Execution {
        provider_id: resolved.provider_id.clone(),
        permission_mode: resolved.permission_mode.as_str().to_owned(),
        model: req.model.clone(),
        reasoning: req.reasoning.clone(),
        auto_compact_tokens: req.auto_compact_tokens,
        profile_id: req.profile_id.clone(),
        memory_refs: kept_memory_refs,
        project: execution_input.1,
        mcp_servers: execution_input.0,
    };
    let keep_state = state.clone();
    let keep_thread = thread_id.clone();
    let kept = tokio::task::spawn_blocking(move || keep_state.launch_secrets.remember(&keep_state.runs, &keep_thread, &execution)).await;
    if !matches!(kept, Ok(Ok(()))) {
        eprintln!("Could not keep a thread's run settings; wakes on it will use its agent's defaults.");
    }
    // A test holds here, between a run being recorded and being launched.
    let _ = tokio::task::spawn_blocking(|| work_places::test_pause_at("launch")).await;
    let run_id = thread_run.run.id.clone();
    // For an agent's thread: what a new provider session is told, should this one be lost.
    let said_state = state.clone();
    let (said_run, said_thread, said) = (run_id.clone(), thread_id.clone(), req.prompt.clone());
    let _ = tokio::task::spawn_blocking(move || match said_state.runs.thread_agent(&said_thread)? {
        Some(_) => crate::a2a_spawn::keep_said(&said_state.runs, &said_run, &said_thread, &said),
        None => Ok(()),
    })
    .await;
    // Before the agent can say anything: the person's answer ends the wait it was asked for.
    let resume_state = state.clone();
    let (run, thread, operation, prompt) = (run_id.clone(), thread_id.clone(), req.operation_id.clone(), req.prompt.clone());
    let resumed = tokio::task::spawn_blocking(move || {
        crate::a2a_service::resume_answered(&resume_state.runs, &thread, &run, &operation, &prompt, crate::a2a::endpoint::now_ms())
    })
    .await;
    if !matches!(resumed, Ok(Ok(()))) {
        eprintln!("Could not resume the task this answer is for; it stays waiting for input.");
    }
    let provider_request = ProviderRunRequest {
        run_id,
        thread_id,
        prompt: req.prompt,
        resume_session_id: req.resume_session_id,
        permission_mode: resolved.permission_mode,
        mcp_servers: req.mcp_servers,
        model: req.model,
        reasoning: req.reasoning,
        auto_compact_tokens: req.auto_compact_tokens,
        project,
        images,
    };
    launch_run(&state, resolved.adapter, resolved.provider_id, provider_request);

    Ok((StatusCode::CREATED, Json(thread_run)))
}

/// Stops a run: its flag, its process, its record, and its turn in a kept session.
pub(crate) fn stop_run(state: &AppState, run_id: &str) -> crate::workflow::Result<RunState> {
    state.run_cancels.mark_cancelled(run_id);
    state.processes.cancel_run_process(run_id);
    let session = state.runs.session_of_run(run_id).ok().flatten();
    let cancelled = state.runs.cancel_run(run_id)?;
    // A session's turn is interrupted; its process and tasks stay.
    if let Some(session) = session {
        sessions_http::interrupt(state, &session, run_id);
    }
    Ok(cancelled)
}

/// `stop_run` for a run that may be over: that one is left alone, its task and its process
/// too, and the answer is `false`.
fn stop_live_run(state: &AppState, run_id: &str, by_person: bool) -> crate::workflow::Result<bool> {
    let session = state.runs.session_of_run(run_id).ok().flatten();
    // Whether it is over, the task and the run are settled in one transaction.
    let stopped = state.runs.cancel_live_run(run_id, |tx| {
        if by_person { cancel_task_of_run(tx, run_id) } else { Ok(Vec::new()) }
    })?;
    if stopped {
        state.run_cancels.mark_cancelled(run_id);
        state.processes.cancel_run_process(run_id);
        if let Some(session) = session {
            sessions_http::interrupt(state, &session, run_id);
        }
    }
    Ok(stopped)
}

fn cancel_task_of_run(
    tx: &rusqlite::Transaction<'_>,
    run_id: &str,
) -> Result<Vec<crate::events::DurableEvent>, crate::a2a::manager::A2aError> {
    let mut ctx = crate::a2a::manager::Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
    if let Some(task) = crate::a2a::lineage::worked_by_run(tx, run_id)? {
        crate::a2a::manager::cancel_task(tx, &mut ctx, &task.task_id, "person")?;
    }
    Ok(ctx.feed)
}

fn stop_task_of_run(state: &AppState, run_id: &str) {
    let cancelled = state.runs.with_transaction(|tx| {
        Ok::<_, crate::a2a::manager::A2aError>(((), cancel_task_of_run(tx, run_id)?))
    });
    if cancelled.is_err() {
        eprintln!("Could not cancel the task of a stopped run.");
    }
}

async fn cancel_run(
    State(state): State<Arc<AppState>>,
    Path(run_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<RunState>, StatusCode> {
    state.run_cancels.mark_cancelled(&run_id);
    let cancel_state = state.clone();
    let id = run_id.clone();
    let run_state = tokio::task::spawn_blocking(move || {
        // A person's Stop cancels the task the run was doing. Any other end of a run leaves the task.
        if query.as_deref() == Some("stop=person") {
            stop_task_of_run(&cancel_state, &id);
        }
        stop_run(&cancel_state, &id)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(map_workflow_error)?;
    Ok(Json(run_state))
}

/// Runs an already created run on its own thread. A cancellation that committed between the run's
/// creation and its registration here is seen now rather than lost.
pub(crate) fn launch_run(
    state: &Arc<AppState>,
    adapter: Arc<dyn ProviderAdapter>,
    provider_id: String,
    request: ProviderRunRequest,
) {
    let run_id = request.run_id.clone();
    let cancel_flag = state.run_cancels.register(&run_id);
    if state.runs.is_run_cancelled(&run_id).unwrap_or(false) {
        state.run_cancels.mark_cancelled(&run_id);
    }
    let exec_state = state.clone();
    std::thread::spawn(move || {
        let sink = CoreProviderSink { state: exec_state.clone(), run_id: run_id.clone(), provider_id, cancel_flag };
        match exec_state.runs.session_of_run(&run_id) {
            Ok(Some(session)) => sessions_http::run_turn(
                &exec_state, &session, adapter.as_ref(), &request, &sink,
            ),
            _ => adapter.execute(request, &sink),
        }
        let _ = exec_state.runs.release_session_lease(&run_id);
        exec_state.processes.unregister_run_process(&run_id);
        exec_state.run_cancels.unregister(&run_id);
    });
}

pub(crate) struct CoreProviderSink {
    pub(crate) state: Arc<AppState>,
    pub(crate) run_id: String,
    pub(crate) provider_id: String,
    pub(crate) cancel_flag: Arc<AtomicBool>,
}

impl ProviderSink for CoreProviderSink {
    fn on_process_started(&self, control: Arc<OwnedProcessControl>) {
        if self.is_cancelled() {
            control.terminate_and_reap(TERMINATE_TIMEOUT);
            return;
        }
        let pid = control.pid();
        self.state
            .processes
            .register_run_process(&self.run_id, control.clone());
        // Re-check after registration in case cancel raced right before register_run_process.
        if self.is_cancelled() {
            self.state.processes.unregister_run_process(&self.run_id);
            control.terminate_and_reap(TERMINATE_TIMEOUT);
            return;
        }
        let _ = self
            .state
            .runs
            .mark_run_running(&self.run_id, &self.provider_id, pid);
    }

    fn on_event(&self, event: ProviderEvent) {
        // What a stopped run used was still used.
        if self.is_cancelled() && !matches!(event, ProviderEvent::Usage { .. }) {
            return;
        }
        match event {
            ProviderEvent::SessionBound { session_id } => {
                let _ = self
                    .state
                    .runs
                    .bind_run_session(&self.run_id, &self.provider_id, &session_id);
            }
            ProviderEvent::Delta { text } => {
                if !text.contains(&self.state.token) {
                    let _ = self.state.runs.append_run_delta(&self.run_id, &text);
                }
            }
            ProviderEvent::ContextUsage { usage } => {
                let _ = self.state.runs.set_run_context_usage(&self.run_id, &usage);
            }
            ProviderEvent::Usage { usage } => {
                let _ = self.state.runs.set_run_usage(&self.run_id, &usage);
            }
            ProviderEvent::Activity { event } => {
                // What the person's transcript would hold anyway, but never Core's own token.
                if !event.to_string().contains(&self.state.token) {
                    let _ = self.state.runs.append_run_event(&self.run_id, &event);
                }
            }
            ProviderEvent::Completed { session_id, output } => {
                let safe_output = if output.contains(&self.state.token) {
                    "[redacted]".to_owned()
                } else {
                    output
                };
                let _ = self.state.runs.complete_provider_run(
                    &self.run_id,
                    session_id.as_deref(),
                    &safe_output,
                    self.state.delivery_backend,
                );
            }
            ProviderEvent::Failed { kind, message } => {
                let safe_message = if message.contains(&self.state.token) {
                    "Provider run failed.".to_owned()
                } else {
                    message
                };
                let _ = self
                    .state
                    .runs
                    .fail_provider_run(&self.run_id, kind.as_str(), &safe_message);
            }
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel_flag.load(Ordering::Acquire)
    }

    fn unattended(&self) -> Option<Vec<String>> {
        // A database that cannot be read refuses too: nothing is left waiting or allowed by mistake.
        self.state
            .runs
            .with_transaction(|tx| {
                Ok::<_, rusqlite::Error>((crate::attempts::unattended(tx, &self.run_id)?, Vec::new()))
            })
            .unwrap_or_else(|_| Some(Vec::new()))
    }

    fn request_decision(&self, decision: Decision) -> Option<Answer> {
        // A plan is the thing being decided, so it is kept whole where a question is cut short.
        let limit = if decision.kind == "plan" { 64_000 } else { 4000 };
        let mut text: String = decision.question.chars().take(limit).collect();
        if text.contains(&self.state.token) {
            text = "[redacted]".to_owned();
        }
        // What the person has refused in this task is refused again without asking them.
        if let Some(operation) = &decision.operation {
            match self.state.runs.repeat_of_refused(&self.run_id, operation, &decision.options) {
                Ok(Some(Again::Refuse(value))) => return Some(Answer { inbox_id: String::new(), value }),
                // It is not taking the answer: the run ends, with nothing said to it.
                Ok(Some(Again::EndRun)) => {
                    if stop_run(&self.state, &self.run_id).is_err() {
                        eprintln!("Could not end a run that kept asking for what was refused.");
                    }
                    return None;
                }
                Ok(None) | Err(_) => {}
            }
        }
        let options = serde_json::to_value(&decision.options).ok()?;
        let id = self
            .state
            .runs
            .open_provider_question(
                &self.run_id,
                decision.kind,
                &text,
                &options,
                decision.subject.as_deref(),
                decision.operation.as_deref(),
            )
            .ok()??;
        loop {
            if self.is_cancelled() || *self.state.shutdown.borrow() {
                return None;
            }
            match self.state.runs.provider_answer(&id) {
                Ok(Some(value)) => return Some(Answer { inbox_id: id, value }),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => return None,
            }
        }
    }

    fn answer_delivered(&self, answer: &Answer, delivered: bool) {
        let _ = self
            .state
            .runs
            .mark_answer_delivered(&answer.inbox_id, delivered);
    }
}

/// Stands for everything a session's process was started with, without keeping it:
/// MCP environments can hold secrets.
pub(crate) fn launch_fingerprint(model: Option<&str>, reasoning: Option<&str>, auto_compact_tokens: Option<u64>,
    servers: &[McpServer], project: Option<&ProjectLaunch>,
) -> String {
    let mut hasher = std::hash::DefaultHasher::new();
    model.hash(&mut hasher);
    // Hashed only when set, so sessions started without one keep theirs.
    if let Some(reasoning) = reasoning {
        reasoning.hash(&mut hasher);
    }
    // A CLI reads its compaction limit once, when it starts.
    if let Some(tokens) = auto_compact_tokens {
        tokens.hash(&mut hasher);
    }
    for server in servers {
        (&server.name, &server.command, &server.args, &server.env).hash(&mut hasher);
        // A remote server joins the hash only when there is one, so a stdio session
        // keeps its fingerprint. Only the hash is stored: URLs and header values can
        // be tokens and never appear in clear text.
        if server.is_remote() {
            (&server.transport, &server.url, &server.headers).hash(&mut hasher);
        }
    }
    // A live process cannot move to another folder or take other rules.
    if let Some(project) = project {
        project.hash(&mut hasher);
    }
    format!("{:016x}", hasher.finish())
}

fn check_identifier(state: &AppState, value: &str) -> Result<(), StatusCode> {
    if value.is_empty()
        || value.len() > 128
        || value.contains(&state.token)
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

/// A chat turn carries note context and, for a new session, earlier messages.
const MAX_PROMPT_BYTES: usize = 512 * 1024;
/// Bounds for the context size at which a CLI compacts by itself.
const MIN_AUTO_COMPACT_TOKENS: u64 = 50_000;
const MAX_AUTO_COMPACT_TOKENS: u64 = 10_000_000;

fn check_prompt(state: &AppState, text: &str) -> Result<(), StatusCode> {
    if text.trim().is_empty() || text.len() > MAX_PROMPT_BYTES || text.contains(&state.token) {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(())
}

fn map_workflow_error(error: workflow::Error) -> StatusCode {
    match error {
        workflow::Error::NotFound => StatusCode::NOT_FOUND,
        workflow::Error::Conflict => StatusCode::CONFLICT,
        workflow::Error::Database => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

#[cfg(test)]
mod remote_mcp_tests {
    use super::*;

    fn remote(url: &str, header: &str) -> McpServer {
        serde_json::from_value(serde_json::json!({
            "name": "docs", "type": "http", "url": url, "headers": { "Authorization": header },
        })).unwrap()
    }

    #[test]
    fn a_fingerprint_follows_remote_servers_without_holding_their_secrets() {
        let print = |servers: &[McpServer]| launch_fingerprint(None, None, None, servers, None);
        let one = print(&[remote("https://h.test/mcp?key=sk-secret", "Bearer sk-secret")]);

        assert_eq!(one.len(), 16);
        assert!(one.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!one.contains("secret"));
        assert_eq!(one, print(&[remote("https://h.test/mcp?key=sk-secret", "Bearer sk-secret")]));
        assert_ne!(one, print(&[remote("https://h.test/mcp?key=sk-secret", "Bearer other")]));
        assert_ne!(one, print(&[remote("https://h.test/other", "Bearer sk-secret")]));
        assert_ne!(one, print(&[]));
    }

    #[test]
    fn a_stdio_only_fingerprint_is_the_one_sessions_already_hold() {
        let stdio: McpServer = serde_json::from_value(serde_json::json!({ "name": "l", "command": "node" })).unwrap();
        let mut hasher = std::hash::DefaultHasher::new();
        None::<&str>.hash(&mut hasher);
        (&stdio.name, &stdio.command, &stdio.args, &stdio.env).hash(&mut hasher);
        assert_eq!(launch_fingerprint(None, None, None, &[stdio], None), format!("{:016x}", hasher.finish()));
    }
}
