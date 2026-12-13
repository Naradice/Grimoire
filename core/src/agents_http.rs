use crate::AppState;
use crate::agents::{
    AGENT_STATUSES, AUTH_RESOURCE_KINDS, Agent, CreateAgentInput, CreateProjectInput,
    ISOLATION_MODES, IsolationBoundary, Project, ProjectAuthorization, SessionLease,
    UpdateAgentInput, UpdateProjectInput,
};
use crate::profiles_http::map_profile_error;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/projects", get(list_projects).post(create_project))
        .route("/projects/{id}", get(get_project).put(update_project))
        .route("/projects/{id}/isolation", get(get_project_isolation))
        .route(
            "/projects/{id}/authorizations",
            get(list_project_authorizations).post(add_project_authorization),
        )
        .route("/agents", get(list_agents).post(create_agent))
        .route("/agents/{id}", get(get_agent).put(update_agent))
        .route("/session-leases", get(list_session_leases))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectsResponse {
    projects: Vec<Project>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentsResponse {
    agents: Vec<Agent>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthorizationsResponse {
    authorizations: Vec<ProjectAuthorization>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionLeasesResponse {
    leases: Vec<SessionLease>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateProjectRequest {
    id: Option<String>,
    name: String,
    root_scope_path: Option<String>,
    isolation_mode: Option<String>,
    default_role_id: Option<String>,
    authorized_memory_refs: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateProjectRequest {
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    root_scope_path: Option<Option<String>>,
    isolation_mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    default_role_id: Option<Option<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddAuthorizationRequest {
    resource_kind: String,
    resource_ref: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateAgentRequest {
    id: Option<String>,
    name: String,
    project_id: String,
    role_id: Option<String>,
    profile_id: Option<String>,
    memory_refs: Option<Vec<String>>,
    status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateAgentRequest {
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    role_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    profile_id: Option<Option<String>>,
    memory_refs: Option<Vec<String>>,
    status: Option<String>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

async fn create_project(
    State(state): State<Arc<AppState>>,
    input: Result<Json<CreateProjectRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Project>), Response> {
    let req = parse_json(input)?;
    if let Some(ref id) = req.id {
        check_id(&state, id, "invalid_project_id")?;
    }
    check_text(&state, &req.name, 256, "invalid_project_name")?;
    if let Some(ref scope) = req.root_scope_path {
        check_scope_ref(&state, scope, "invalid_root_scope_path")?;
    }
    let isolation_mode = req
        .isolation_mode
        .unwrap_or_else(|| "logical_only".to_owned());
    check_isolation_mode(&isolation_mode)?;
    if let Some(ref role_id) = req.default_role_id {
        check_id(&state, role_id, "invalid_role_id")?;
    }
    let authorized_memory_refs = req.authorized_memory_refs.unwrap_or_default();
    check_memory_ref_list(&state, &authorized_memory_refs)?;

    let create_input = CreateProjectInput {
        id: req.id,
        name: req.name,
        root_scope_path: req.root_scope_path,
        isolation_mode,
        default_role_id: req.default_role_id,
        authorized_memory_refs,
    };
    let project = agent_call(move || state.runs.create_project(create_input)).await?;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn list_projects(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ProjectsResponse>, Response> {
    let projects = agent_call(move || state.runs.list_projects()).await?;
    Ok(Json(ProjectsResponse { projects }))
}

async fn get_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Project>, Response> {
    check_id(&state, &id, "invalid_project_id")?;
    let project = agent_call(move || state.runs.get_project(&id)).await?;
    Ok(Json(project))
}

async fn update_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    input: Result<Json<UpdateProjectRequest>, JsonRejection>,
) -> Result<Json<Project>, Response> {
    check_id(&state, &id, "invalid_project_id")?;
    let req = parse_json(input)?;
    if let Some(ref name) = req.name {
        check_text(&state, name, 256, "invalid_project_name")?;
    }
    if let Some(Some(ref scope)) = req.root_scope_path {
        check_scope_ref(&state, scope, "invalid_root_scope_path")?;
    }
    if let Some(ref mode) = req.isolation_mode {
        check_isolation_mode(mode)?;
    }
    if let Some(Some(ref role_id)) = req.default_role_id {
        check_id(&state, role_id, "invalid_role_id")?;
    }
    let update_input = UpdateProjectInput {
        name: req.name,
        root_scope_path: req.root_scope_path,
        isolation_mode: req.isolation_mode,
        default_role_id: req.default_role_id,
    };
    let project = agent_call(move || state.runs.update_project(&id, update_input)).await?;
    Ok(Json(project))
}

async fn get_project_isolation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<IsolationBoundary>, Response> {
    check_id(&state, &id, "invalid_project_id")?;
    let project = agent_call(move || state.runs.get_project(&id)).await?;
    Ok(Json(project.isolation_boundary))
}

async fn list_project_authorizations(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<AuthorizationsResponse>, Response> {
    check_id(&state, &id, "invalid_project_id")?;
    let authorizations = agent_call(move || state.runs.list_project_authorizations(&id)).await?;
    Ok(Json(AuthorizationsResponse { authorizations }))
}

async fn add_project_authorization(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    input: Result<Json<AddAuthorizationRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<ProjectAuthorization>), Response> {
    check_id(&state, &id, "invalid_project_id")?;
    let req = parse_json(input)?;
    if !AUTH_RESOURCE_KINDS.contains(&req.resource_kind.as_str()) {
        return Err(bad_request(
            "invalid_resource_kind",
            "resourceKind must be one of memory_ref, knowledge_prefix, agent, thread.",
        ));
    }
    check_scope_ref(&state, &req.resource_ref, "invalid_resource_ref")?;
    let auth = agent_call(move || {
        state
            .runs
            .add_project_authorization(&id, &req.resource_kind, &req.resource_ref)
    })
    .await?;
    Ok((StatusCode::CREATED, Json(auth)))
}

async fn create_agent(
    State(state): State<Arc<AppState>>,
    input: Result<Json<CreateAgentRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Agent>), Response> {
    let req = parse_json(input)?;
    if let Some(ref id) = req.id {
        check_id(&state, id, "invalid_agent_id")?;
    }
    check_text(&state, &req.name, 256, "invalid_agent_name")?;
    check_id(&state, &req.project_id, "invalid_project_id")?;
    if let Some(ref role_id) = req.role_id {
        check_id(&state, role_id, "invalid_role_id")?;
    }
    if let Some(ref profile_id) = req.profile_id {
        check_id(&state, profile_id, "invalid_profile_id")?;
    }
    let memory_refs = req.memory_refs.unwrap_or_default();
    check_memory_ref_list(&state, &memory_refs)?;
    let status = req.status.unwrap_or_else(|| "dormant".to_owned());
    check_agent_status(&status)?;

    let create_input = CreateAgentInput {
        id: req.id,
        name: req.name,
        project_id: req.project_id,
        role_id: req.role_id,
        profile_id: req.profile_id,
        memory_refs,
        status,
    };
    let agent = agent_call(move || state.runs.create_agent(create_input)).await?;
    Ok((StatusCode::CREATED, Json(agent)))
}

async fn list_agents(
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
) -> Result<Json<AgentsResponse>, Response> {
    let project_id = parse_optional_query_param(query.as_deref(), "projectId")
        .map_err(|_| bad_request("invalid_query", "Duplicate or malformed projectId query parameter."))?;
    if let Some(ref pid) = project_id {
        check_id(&state, pid, "invalid_project_id")?;
    }
    let agents = agent_call(move || state.runs.list_agents(project_id.as_deref())).await?;
    Ok(Json(AgentsResponse { agents }))
}

pub(crate) fn parse_optional_query_param(
    query: Option<&str>,
    key_name: &str,
) -> Result<Option<String>, ()> {
    let mut values = query
        .unwrap_or_default()
        .split('&')
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let (key, value) = part.split_once('=').unwrap_or((part, ""));
            (key == key_name).then_some(value)
        });
    let first = values.next();
    if values.next().is_some() {
        return Err(());
    }
    Ok(first.map(str::to_owned))
}

async fn get_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Agent>, Response> {
    check_id(&state, &id, "invalid_agent_id")?;
    let agent = agent_call(move || state.runs.get_agent(&id)).await?;
    Ok(Json(agent))
}

async fn update_agent(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    input: Result<Json<UpdateAgentRequest>, JsonRejection>,
) -> Result<Json<Agent>, Response> {
    check_id(&state, &id, "invalid_agent_id")?;
    let req = parse_json(input)?;
    if let Some(ref name) = req.name {
        check_text(&state, name, 256, "invalid_agent_name")?;
    }
    if let Some(Some(ref role_id)) = req.role_id {
        check_id(&state, role_id, "invalid_role_id")?;
    }
    if let Some(Some(ref profile_id)) = req.profile_id {
        check_id(&state, profile_id, "invalid_profile_id")?;
    }
    if let Some(ref refs) = req.memory_refs {
        check_memory_ref_list(&state, refs)?;
    }
    if let Some(ref status) = req.status {
        check_agent_status(status)?;
    }
    let update_input = UpdateAgentInput {
        name: req.name,
        role_id: req.role_id,
        profile_id: req.profile_id,
        memory_refs: req.memory_refs,
        status: req.status,
    };
    let agent = agent_call(move || state.runs.update_agent(&id, update_input)).await?;
    Ok(Json(agent))
}

async fn list_session_leases(
    State(state): State<Arc<AppState>>,
) -> Result<Json<SessionLeasesResponse>, Response> {
    let leases = agent_call(move || state.runs.list_session_leases()).await?;
    Ok(Json(SessionLeasesResponse { leases }))
}

fn parse_json<T>(input: Result<Json<T>, JsonRejection>) -> Result<T, Response> {
    input
        .map(|Json(value)| value)
        .map_err(|_| bad_request("invalid_json", "Invalid JSON request body."))
}

fn bad_request(code: &'static str, message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": code, "message": message })),
    )
        .into_response()
}

fn check_id(state: &AppState, value: &str, code: &'static str) -> Result<(), Response> {
    if value.is_empty()
        || value.len() > 128
        || value.contains(&state.token)
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(bad_request(
            code,
            "Identifier contains invalid characters or length.",
        ));
    }
    Ok(())
}

fn check_text(
    state: &AppState,
    value: &str,
    max_len: usize,
    code: &'static str,
) -> Result<(), Response> {
    if value.trim().is_empty()
        || value.len() > max_len
        || value.contains(&state.token)
        || value.bytes().any(|b| b == 0)
    {
        return Err(bad_request(
            code,
            "Text field is empty, too long, or invalid.",
        ));
    }
    Ok(())
}

pub(crate) fn check_scope_ref(
    state: &AppState,
    value: &str,
    code: &'static str,
) -> Result<(), Response> {
    if value.trim().is_empty()
        || value.len() > 512
        || value.contains(&state.token)
        || value.bytes().any(|b| b == 0)
        || value.contains("..")
        || value.starts_with('/')
        || value.starts_with('\\')
    {
        return Err(bad_request(
            code,
            "Reference must be a safe relative scope identifier without traversal.",
        ));
    }
    Ok(())
}

pub(crate) fn check_memory_ref_list(state: &AppState, refs: &[String]) -> Result<(), Response> {
    if refs.len() > 64 {
        return Err(bad_request(
            "invalid_memory_refs",
            "Too many memory references.",
        ));
    }
    for item in refs {
        check_scope_ref(state, item, "invalid_memory_refs")?;
    }
    Ok(())
}

fn check_isolation_mode(mode: &str) -> Result<(), Response> {
    if !ISOLATION_MODES.contains(&mode) {
        return Err(bad_request(
            "invalid_isolation_mode",
            "isolationMode must be one of logical_only, job_object_process, isolated_dev_vault.",
        ));
    }
    Ok(())
}

fn check_agent_status(status: &str) -> Result<(), Response> {
    if !AGENT_STATUSES.contains(&status) {
        return Err(bad_request(
            "invalid_agent_status",
            "Agent status must be one of dormant, active, archived.",
        ));
    }
    Ok(())
}

async fn agent_call<T: Send + 'static>(
    call: impl FnOnce() -> crate::profiles::Result<T> + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(map_profile_error)
}
