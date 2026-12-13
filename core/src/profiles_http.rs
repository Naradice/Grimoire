use crate::AppState;
use crate::profiles::{
    CreateProfileInput, CreateRoleInput, Profile, ProfileError, Role, RunSnapshot,
    UpdateProfileInput, UpdateRoleInput,
};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/profiles", get(list_profiles).post(create_profile))
        .route("/profiles/{id}", get(get_profile).put(update_profile))
        .route("/profiles/{id}/deprecate", post(deprecate_profile))
        .route("/roles", get(list_roles).post(create_role))
        .route("/roles/{id}", get(get_role).put(update_role))
        .route("/runs/{id}/snapshot", get(get_run_snapshot))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ProfilesResponse {
    profiles: Vec<Profile>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RolesResponse {
    roles: Vec<Role>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateProfileRequest {
    id: Option<String>,
    name: String,
    provider_id: String,
    model: Option<String>,
    reasoning: Option<String>,
    permission_mode: Option<String>,
    max_children: Option<i64>,
    required_capabilities: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateProfileRequest {
    name: Option<String>,
    provider_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    model: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    reasoning: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    permission_mode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    max_children: Option<Option<i64>>,
    required_capabilities: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRoleRequest {
    id: Option<String>,
    name: String,
    knowledge_ref_path: Option<String>,
    default_profile_id: Option<String>,
    allowed_profile_ids: Option<Vec<String>>,
    max_spawn_depth: Option<i64>,
    max_children: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateRoleRequest {
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    knowledge_ref_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    default_profile_id: Option<Option<String>>,
    allowed_profile_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    max_spawn_depth: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    max_children: Option<Option<i64>>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

async fn create_profile(
    State(state): State<Arc<AppState>>,
    input: Result<Json<CreateProfileRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Profile>), Response> {
    let req = parse_json(input)?;
    if let Some(ref id) = req.id {
        check_id(&state, id, "invalid_profile_id")?;
    }
    check_text(&state, &req.name, 256, "invalid_profile_name")?;
    check_id(&state, &req.provider_id, "invalid_provider_id")?;
    if let Some(ref model) = req.model {
        check_text(&state, model, 256, "invalid_model")?;
    }
    if let Some(ref reasoning) = req.reasoning {
        check_text(&state, reasoning, 128, "invalid_reasoning")?;
    }
    if let Some(ref mode) = req.permission_mode {
        check_id(&state, mode, "invalid_permission_mode")?;
    }
    if let Some(limit) = req.max_children {
        check_non_negative(limit, "invalid_max_children")?;
    }
    let required_capabilities = req.required_capabilities.unwrap_or_default();
    check_capabilities(&state, &required_capabilities)?;

    let create_input = CreateProfileInput {
        id: req.id,
        name: req.name,
        provider_id: req.provider_id,
        model: req.model,
        reasoning: req.reasoning,
        permission_mode: req.permission_mode,
        max_children: req.max_children,
        required_capabilities,
    };
    let profile = profile_call(move || state.runs.create_profile(create_input)).await?;
    Ok((StatusCode::CREATED, Json(profile)))
}

async fn list_profiles(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ProfilesResponse>, Response> {
    let profiles = profile_call(move || state.runs.list_profiles()).await?;
    Ok(Json(ProfilesResponse { profiles }))
}

async fn get_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Profile>, Response> {
    check_id(&state, &id, "invalid_profile_id")?;
    let profile = profile_call(move || state.runs.get_profile(&id)).await?;
    Ok(Json(profile))
}

async fn update_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    input: Result<Json<UpdateProfileRequest>, JsonRejection>,
) -> Result<Json<Profile>, Response> {
    check_id(&state, &id, "invalid_profile_id")?;
    let req = parse_json(input)?;
    if let Some(ref name) = req.name {
        check_text(&state, name, 256, "invalid_profile_name")?;
    }
    if let Some(ref provider_id) = req.provider_id {
        check_id(&state, provider_id, "invalid_provider_id")?;
    }
    if let Some(Some(ref model)) = req.model {
        check_text(&state, model, 256, "invalid_model")?;
    }
    if let Some(Some(ref reasoning)) = req.reasoning {
        check_text(&state, reasoning, 128, "invalid_reasoning")?;
    }
    if let Some(Some(ref mode)) = req.permission_mode {
        check_id(&state, mode, "invalid_permission_mode")?;
    }
    if let Some(Some(limit)) = req.max_children {
        check_non_negative(limit, "invalid_max_children")?;
    }
    if let Some(ref caps) = req.required_capabilities {
        check_capabilities(&state, caps)?;
    }

    let update_input = UpdateProfileInput {
        name: req.name,
        provider_id: req.provider_id,
        model: req.model,
        reasoning: req.reasoning,
        permission_mode: req.permission_mode,
        max_children: req.max_children,
        required_capabilities: req.required_capabilities,
    };
    let profile = profile_call(move || state.runs.update_profile(&id, update_input)).await?;
    Ok(Json(profile))
}

async fn deprecate_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Profile>, Response> {
    check_id(&state, &id, "invalid_profile_id")?;
    let profile = profile_call(move || state.runs.deprecate_profile(&id)).await?;
    Ok(Json(profile))
}

async fn create_role(
    State(state): State<Arc<AppState>>,
    input: Result<Json<CreateRoleRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Role>), Response> {
    let req = parse_json(input)?;
    if let Some(ref id) = req.id {
        check_id(&state, id, "invalid_role_id")?;
    }
    check_text(&state, &req.name, 256, "invalid_role_name")?;
    if let Some(ref path) = req.knowledge_ref_path {
        check_knowledge_path(&state, path)?;
    }
    if let Some(ref default_id) = req.default_profile_id {
        check_id(&state, default_id, "invalid_profile_id")?;
    }
    let allowed_profile_ids = req.allowed_profile_ids.unwrap_or_default();
    check_profile_id_list(&state, &allowed_profile_ids)?;
    if let Some(limit) = req.max_spawn_depth {
        check_non_negative(limit, "invalid_max_spawn_depth")?;
    }
    if let Some(limit) = req.max_children {
        check_non_negative(limit, "invalid_max_children")?;
    }

    let create_input = CreateRoleInput {
        id: req.id,
        name: req.name,
        knowledge_ref_path: req.knowledge_ref_path,
        default_profile_id: req.default_profile_id,
        allowed_profile_ids,
        max_spawn_depth: req.max_spawn_depth,
        max_children: req.max_children,
    };
    let role = profile_call(move || state.runs.create_role(create_input)).await?;
    Ok((StatusCode::CREATED, Json(role)))
}

async fn list_roles(State(state): State<Arc<AppState>>) -> Result<Json<RolesResponse>, Response> {
    let roles = profile_call(move || state.runs.list_roles()).await?;
    Ok(Json(RolesResponse { roles }))
}

async fn get_role(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Role>, Response> {
    check_id(&state, &id, "invalid_role_id")?;
    let role = profile_call(move || state.runs.get_role(&id)).await?;
    Ok(Json(role))
}

async fn update_role(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    input: Result<Json<UpdateRoleRequest>, JsonRejection>,
) -> Result<Json<Role>, Response> {
    check_id(&state, &id, "invalid_role_id")?;
    let req = parse_json(input)?;
    if let Some(ref name) = req.name {
        check_text(&state, name, 256, "invalid_role_name")?;
    }
    if let Some(Some(ref path)) = req.knowledge_ref_path {
        check_knowledge_path(&state, path)?;
    }
    if let Some(Some(ref default_id)) = req.default_profile_id {
        check_id(&state, default_id, "invalid_profile_id")?;
    }
    if let Some(ref allowed) = req.allowed_profile_ids {
        check_profile_id_list(&state, allowed)?;
    }
    if let Some(Some(limit)) = req.max_spawn_depth {
        check_non_negative(limit, "invalid_max_spawn_depth")?;
    }
    if let Some(Some(limit)) = req.max_children {
        check_non_negative(limit, "invalid_max_children")?;
    }

    let update_input = UpdateRoleInput {
        name: req.name,
        knowledge_ref_path: req.knowledge_ref_path,
        default_profile_id: req.default_profile_id,
        allowed_profile_ids: req.allowed_profile_ids,
        max_spawn_depth: req.max_spawn_depth,
        max_children: req.max_children,
    };
    let role = profile_call(move || state.runs.update_role(&id, update_input)).await?;
    Ok(Json(role))
}

async fn get_run_snapshot(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<RunSnapshot>, Response> {
    check_id(&state, &id, "invalid_run_id")?;
    let snapshot = profile_call(move || state.runs.get_run_snapshot(&id)).await?;
    Ok(Json(snapshot))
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
        return Err(bad_request(code, "Identifier contains invalid characters or length."));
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
        return Err(bad_request(code, "Text field is empty, too long, or invalid."));
    }
    Ok(())
}

fn check_knowledge_path(state: &AppState, path: &str) -> Result<(), Response> {
    if path.trim().is_empty()
        || path.len() > 512
        || path.contains(&state.token)
        || path.bytes().any(|b| b == 0)
        || path.contains("..")
        || path.starts_with('/')
        || path.starts_with('\\')
    {
        return Err(bad_request(
            "invalid_knowledge_ref_path",
            "knowledgeRefPath must be a safe relative vault path.",
        ));
    }
    Ok(())
}

fn check_non_negative(value: i64, code: &'static str) -> Result<(), Response> {
    if value < 0 {
        return Err(bad_request(code, "Limit must be a non-negative integer."));
    }
    Ok(())
}

fn check_capabilities(state: &AppState, caps: &[String]) -> Result<(), Response> {
    if caps.len() > 16 {
        return Err(bad_request(
            "invalid_required_capabilities",
            "Too many required capabilities.",
        ));
    }
    for cap in caps {
        check_id(state, cap, "invalid_required_capabilities")?;
    }
    Ok(())
}

fn check_profile_id_list(state: &AppState, ids: &[String]) -> Result<(), Response> {
    if ids.len() > 64 {
        return Err(bad_request(
            "invalid_allowed_profile_ids",
            "Too many allowed profile IDs.",
        ));
    }
    for id in ids {
        check_id(state, id, "invalid_allowed_profile_ids")?;
    }
    Ok(())
}

pub(crate) fn map_profile_error(error: ProfileError) -> Response {
    match error {
        ProfileError::BadRequest(code, message) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": code, "message": message })),
        )
            .into_response(),
        ProfileError::NotFound(code, message) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": code, "message": message })),
        )
            .into_response(),
        ProfileError::Forbidden(code, message) => (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": code, "message": message })),
        )
            .into_response(),
        ProfileError::Conflict(code, message) => (
            StatusCode::CONFLICT,
            Json(json!({ "error": code, "message": message })),
        )
            .into_response(),
        ProfileError::Database => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

async fn profile_call<T: Send + 'static>(
    call: impl FnOnce() -> crate::profiles::Result<T> + Send + 'static,
) -> Result<T, Response> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
        .map_err(map_profile_error)
}
