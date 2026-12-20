use crate::agents::{self, Agent, IsolationBoundary, Project};
use crate::provider::{PermissionMode, ProviderAdapter, ProviderRegistry};
use crate::runs::Runs;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const GLOBAL_MAX_CHILDREN: i64 = 4;
pub(crate) const GLOBAL_MAX_SPAWN_DEPTH: i64 = 2;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub id: String,
    pub name: String,
    pub provider_id: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub permission_mode: Option<String>,
    pub max_children: Option<i64>,
    pub required_capabilities: Vec<String>,
    pub status: String,
    pub version: i64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Role {
    pub id: String,
    pub name: String,
    pub knowledge_ref_path: Option<String>,
    pub default_profile_id: Option<String>,
    pub allowed_profile_ids: Vec<String>,
    pub max_spawn_depth: Option<i64>,
    pub max_children: Option<i64>,
    pub version: i64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunSnapshot {
    pub run_id: String,
    pub thread_id: String,
    pub project_id: Option<String>,
    pub agent_id: Option<String>,
    pub agent_version: Option<i64>,
    pub profile_id: Option<String>,
    pub profile_version: Option<i64>,
    pub role_id: Option<String>,
    pub role_version: Option<i64>,
    pub provider_id: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub permission_mode: String,
    pub knowledge_ref_path: Option<String>,
    pub memory_refs: Vec<String>,
    pub isolation_boundary: IsolationBoundary,
    pub spawn_source: String,
    pub resolved: Value,
    pub created_at_ms: u64,
}

pub(crate) struct CreateProfileInput {
    pub id: Option<String>,
    pub name: String,
    pub provider_id: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub permission_mode: Option<String>,
    pub max_children: Option<i64>,
    pub required_capabilities: Vec<String>,
}

pub(crate) struct UpdateProfileInput {
    pub name: Option<String>,
    pub provider_id: Option<String>,
    pub model: Option<Option<String>>,
    pub reasoning: Option<Option<String>>,
    pub permission_mode: Option<Option<String>>,
    pub max_children: Option<Option<i64>>,
    pub required_capabilities: Option<Vec<String>>,
}

pub(crate) struct CreateRoleInput {
    pub id: Option<String>,
    pub name: String,
    pub knowledge_ref_path: Option<String>,
    pub default_profile_id: Option<String>,
    pub allowed_profile_ids: Vec<String>,
    pub max_spawn_depth: Option<i64>,
    pub max_children: Option<i64>,
}

pub(crate) struct UpdateRoleInput {
    pub name: Option<String>,
    pub knowledge_ref_path: Option<Option<String>>,
    pub default_profile_id: Option<Option<String>>,
    pub allowed_profile_ids: Option<Vec<String>>,
    pub max_spawn_depth: Option<Option<i64>>,
    pub max_children: Option<Option<i64>>,
}

pub(crate) struct ResolveRunInput<'a> {
    pub thread_id: &'a str,
    pub project_id: Option<&'a str>,
    pub agent_id: Option<&'a str>,
    pub memory_refs: &'a [String],
    pub provider_id: Option<&'a str>,
    pub role_id: Option<&'a str>,
    pub profile_id: Option<&'a str>,
    pub permission_mode: Option<&'a str>,
    pub resume_session_id: Option<&'a str>,
    pub spawn_source: Option<&'a str>,
}

pub(crate) struct ResolvedExecution {
    pub adapter: Arc<dyn ProviderAdapter>,
    pub provider_id: String,
    pub permission_mode: PermissionMode,
    pub project: Option<Project>,
    pub agent: Option<Agent>,
    pub memory_refs: Vec<String>,
    pub isolation_boundary: IsolationBoundary,
    pub profile: Option<Profile>,
    pub role: Option<Role>,
    pub spawn_source: String,
    pub effective_max_children: Option<i64>,
    pub effective_max_spawn_depth: Option<i64>,
}

#[derive(Debug)]
pub(crate) enum ProfileError {
    BadRequest(&'static str, String),
    NotFound(&'static str, String),
    Forbidden(&'static str, String),
    Conflict(&'static str, String),
    Database,
}

impl From<rusqlite::Error> for ProfileError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Database
    }
}

pub(crate) type Result<T> = std::result::Result<T, ProfileError>;

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS profiles (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            provider_id TEXT NOT NULL,
            model TEXT,
            reasoning TEXT,
            permission_mode TEXT,
            max_children INTEGER,
            required_capabilities_json TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'deprecated')),
            version INTEGER NOT NULL DEFAULT 1,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS roles (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            knowledge_ref_path TEXT,
            default_profile_id TEXT,
            allowed_profile_ids_json TEXT NOT NULL DEFAULT '[]',
            max_spawn_depth INTEGER,
            max_children INTEGER,
            version INTEGER NOT NULL DEFAULT 1,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS run_snapshots (
            run_id TEXT PRIMARY KEY NOT NULL REFERENCES runs(id),
            thread_id TEXT NOT NULL REFERENCES threads(id),
            project_id TEXT,
            agent_id TEXT,
            agent_version INTEGER,
            profile_id TEXT,
            profile_version INTEGER,
            role_id TEXT,
            role_version INTEGER,
            provider_id TEXT NOT NULL,
            model TEXT,
            reasoning TEXT,
            permission_mode TEXT NOT NULL,
            knowledge_ref_path TEXT,
            memory_refs_json TEXT NOT NULL DEFAULT '[]',
            isolation_boundary_json TEXT NOT NULL DEFAULT '{}',
            spawn_source TEXT NOT NULL,
            resolved_json TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS run_snapshots_by_thread
            ON run_snapshots (thread_id, created_at_ms DESC);
        CREATE TRIGGER IF NOT EXISTS run_snapshots_no_update
            BEFORE UPDATE ON run_snapshots
            BEGIN
                SELECT RAISE(ABORT, 'run_snapshots are immutable');
            END;
        CREATE TRIGGER IF NOT EXISTS run_snapshots_no_delete
            BEFORE DELETE ON run_snapshots
            BEGIN
                SELECT RAISE(ABORT, 'run_snapshots are immutable');
            END;",
    )?;
    for (column, ddl) in [
        ("project_id", "ALTER TABLE run_snapshots ADD COLUMN project_id TEXT"),
        ("agent_id", "ALTER TABLE run_snapshots ADD COLUMN agent_id TEXT"),
        ("agent_version", "ALTER TABLE run_snapshots ADD COLUMN agent_version INTEGER"),
        (
            "memory_refs_json",
            "ALTER TABLE run_snapshots ADD COLUMN memory_refs_json TEXT NOT NULL DEFAULT '[]'",
        ),
        (
            "isolation_boundary_json",
            "ALTER TABLE run_snapshots ADD COLUMN isolation_boundary_json TEXT NOT NULL DEFAULT '{}'",
        ),
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('run_snapshots') WHERE name = ?1)",
            [column],
            |row| row.get(0),
        )?;
        if !exists {
            tx.execute(ddl, [])?;
        }
    }
    Ok(())
}

pub(crate) fn now_ms() -> rusqlite::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .ok_or(rusqlite::Error::InvalidQuery)
}

impl Runs {
    pub(crate) fn create_profile(&self, input: CreateProfileInput) -> Result<Profile> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_ms()?;
        let caps_json = serde_json::to_string(&input.required_capabilities)
            .map_err(|_| ProfileError::Database)?;
        let id = match input.id {
            Some(requested) => {
                let inserted = tx.execute(
                    "INSERT INTO profiles (
                        id, name, provider_id, model, reasoning, permission_mode,
                        max_children, required_capabilities_json, status, version, updated_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'active', 1, ?9)
                    ON CONFLICT(id) DO NOTHING",
                    params![
                        requested,
                        input.name,
                        input.provider_id,
                        input.model,
                        input.reasoning,
                        input.permission_mode,
                        input.max_children,
                        caps_json,
                        ts,
                    ],
                )?;
                if inserted == 0 {
                    return Err(ProfileError::Conflict(
                        "profile_exists",
                        format!("Profile '{requested}' already exists."),
                    ));
                }
                requested
            }
            None => tx.query_row(
                "INSERT INTO profiles (
                    id, name, provider_id, model, reasoning, permission_mode,
                    max_children, required_capabilities_json, status, version, updated_at_ms
                ) VALUES (
                    'profile-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', 1, ?8
                ) RETURNING id",
                params![
                    input.name,
                    input.provider_id,
                    input.model,
                    input.reasoning,
                    input.permission_mode,
                    input.max_children,
                    caps_json,
                    ts,
                ],
                |row| row.get(0),
            )?,
        };
        let profile = read_profile_tx(&tx, &id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(profile)
    }

    pub(crate) fn list_profiles(&self) -> Result<Vec<Profile>> {
        let db = self.connection.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT id, name, provider_id, model, reasoning, permission_mode,
                    max_children, required_capabilities_json, status, version, updated_at_ms
             FROM profiles ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], map_profile_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn get_profile(&self, id: &str) -> Result<Profile> {
        let db = self.connection.lock().unwrap();
        db.query_row(
            "SELECT id, name, provider_id, model, reasoning, permission_mode,
                    max_children, required_capabilities_json, status, version, updated_at_ms
             FROM profiles WHERE id = ?1",
            [id],
            map_profile_row,
        )
        .optional()?
        .ok_or_else(|| {
            ProfileError::NotFound("profile_not_found", format!("Profile '{id}' was not found."))
        })
    }

    pub(crate) fn update_profile(&self, id: &str, input: UpdateProfileInput) -> Result<Profile> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_profile_tx(&tx, id)?.ok_or_else(|| {
            ProfileError::NotFound("profile_not_found", format!("Profile '{id}' was not found."))
        })?;
        if existing.status == "deprecated" {
            return Err(ProfileError::Conflict(
                "profile_deprecated",
                format!("Profile '{id}' is deprecated and cannot be updated."),
            ));
        }
        let name = input.name.unwrap_or(existing.name);
        let provider_id = input.provider_id.unwrap_or(existing.provider_id);
        let model = input.model.unwrap_or(existing.model);
        let reasoning = input.reasoning.unwrap_or(existing.reasoning);
        let permission_mode = input.permission_mode.unwrap_or(existing.permission_mode);
        let max_children = input.max_children.unwrap_or(existing.max_children);
        let required_capabilities = input
            .required_capabilities
            .unwrap_or(existing.required_capabilities);
        let caps_json =
            serde_json::to_string(&required_capabilities).map_err(|_| ProfileError::Database)?;
        let ts = now_ms()?;
        tx.execute(
            "UPDATE profiles
             SET name = ?1, provider_id = ?2, model = ?3, reasoning = ?4, permission_mode = ?5,
                 max_children = ?6, required_capabilities_json = ?7, version = version + 1,
                 updated_at_ms = ?8
             WHERE id = ?9",
            params![
                name,
                provider_id,
                model,
                reasoning,
                permission_mode,
                max_children,
                caps_json,
                ts,
                id,
            ],
        )?;
        let updated = read_profile_tx(&tx, id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn deprecate_profile(&self, id: &str) -> Result<Profile> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_profile_tx(&tx, id)?.ok_or_else(|| {
            ProfileError::NotFound("profile_not_found", format!("Profile '{id}' was not found."))
        })?;
        if existing.status == "deprecated" {
            tx.commit()?;
            return Ok(existing);
        }
        let ts = now_ms()?;
        tx.execute(
            "UPDATE profiles
             SET status = 'deprecated', version = version + 1, updated_at_ms = ?1
             WHERE id = ?2",
            params![ts, id],
        )?;
        let updated = read_profile_tx(&tx, id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn create_role(&self, input: CreateRoleInput) -> Result<Role> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now_ms()?;
        let allowed_json = serde_json::to_string(&input.allowed_profile_ids)
            .map_err(|_| ProfileError::Database)?;
        let id = match input.id {
            Some(requested) => {
                let inserted = tx.execute(
                    "INSERT INTO roles (
                        id, name, knowledge_ref_path, default_profile_id,
                        allowed_profile_ids_json, max_spawn_depth, max_children,
                        version, updated_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8)
                    ON CONFLICT(id) DO NOTHING",
                    params![
                        requested,
                        input.name,
                        input.knowledge_ref_path,
                        input.default_profile_id,
                        allowed_json,
                        input.max_spawn_depth,
                        input.max_children,
                        ts,
                    ],
                )?;
                if inserted == 0 {
                    return Err(ProfileError::Conflict(
                        "role_exists",
                        format!("Role '{requested}' already exists."),
                    ));
                }
                requested
            }
            None => tx.query_row(
                "INSERT INTO roles (
                    id, name, knowledge_ref_path, default_profile_id,
                    allowed_profile_ids_json, max_spawn_depth, max_children,
                    version, updated_at_ms
                ) VALUES (
                    'role-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, 1, ?7
                ) RETURNING id",
                params![
                    input.name,
                    input.knowledge_ref_path,
                    input.default_profile_id,
                    allowed_json,
                    input.max_spawn_depth,
                    input.max_children,
                    ts,
                ],
                |row| row.get(0),
            )?,
        };
        let role = read_role_tx(&tx, &id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(role)
    }

    pub(crate) fn list_roles(&self) -> Result<Vec<Role>> {
        let db = self.connection.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT id, name, knowledge_ref_path, default_profile_id,
                    allowed_profile_ids_json, max_spawn_depth, max_children,
                    version, updated_at_ms
             FROM roles ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], map_role_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn get_role(&self, id: &str) -> Result<Role> {
        let db = self.connection.lock().unwrap();
        db.query_row(
            "SELECT id, name, knowledge_ref_path, default_profile_id,
                    allowed_profile_ids_json, max_spawn_depth, max_children,
                    version, updated_at_ms
             FROM roles WHERE id = ?1",
            [id],
            map_role_row,
        )
        .optional()?
        .ok_or_else(|| {
            ProfileError::NotFound("role_not_found", format!("Role '{id}' was not found."))
        })
    }

    pub(crate) fn update_role(&self, id: &str, input: UpdateRoleInput) -> Result<Role> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_role_tx(&tx, id)?.ok_or_else(|| {
            ProfileError::NotFound("role_not_found", format!("Role '{id}' was not found."))
        })?;
        let name = input.name.unwrap_or(existing.name);
        let knowledge_ref_path = input
            .knowledge_ref_path
            .unwrap_or(existing.knowledge_ref_path);
        let default_profile_id = input
            .default_profile_id
            .unwrap_or(existing.default_profile_id);
        let allowed_profile_ids = input
            .allowed_profile_ids
            .unwrap_or(existing.allowed_profile_ids);
        let max_spawn_depth = input.max_spawn_depth.unwrap_or(existing.max_spawn_depth);
        let max_children = input.max_children.unwrap_or(existing.max_children);
        let allowed_json =
            serde_json::to_string(&allowed_profile_ids).map_err(|_| ProfileError::Database)?;
        let ts = now_ms()?;
        tx.execute(
            "UPDATE roles
             SET name = ?1, knowledge_ref_path = ?2, default_profile_id = ?3,
                 allowed_profile_ids_json = ?4, max_spawn_depth = ?5, max_children = ?6,
                 version = version + 1, updated_at_ms = ?7
             WHERE id = ?8",
            params![
                name,
                knowledge_ref_path,
                default_profile_id,
                allowed_json,
                max_spawn_depth,
                max_children,
                ts,
                id,
            ],
        )?;
        let updated = read_role_tx(&tx, id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn get_run_snapshot(&self, run_id: &str) -> Result<RunSnapshot> {
        let db = self.connection.lock().unwrap();
        db.query_row(
            "SELECT run_id, thread_id, project_id, agent_id, agent_version,
                    profile_id, profile_version, role_id, role_version,
                    provider_id, model, reasoning, permission_mode, knowledge_ref_path,
                    memory_refs_json, isolation_boundary_json,
                    spawn_source, resolved_json, created_at_ms
             FROM run_snapshots WHERE run_id = ?1",
            [run_id],
            map_run_snapshot_row,
        )
        .optional()?
        .ok_or_else(|| {
            ProfileError::NotFound(
                "run_snapshot_not_found",
                format!("Run snapshot for '{run_id}' was not found."),
            )
        })
    }
}

pub(crate) fn read_profile_tx(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Profile>> {
    tx.query_row(
        "SELECT id, name, provider_id, model, reasoning, permission_mode,
                max_children, required_capabilities_json, status, version, updated_at_ms
         FROM profiles WHERE id = ?1",
        [id],
        map_profile_row,
    )
    .optional()
}

pub(crate) fn read_role_tx(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Role>> {
    tx.query_row(
        "SELECT id, name, knowledge_ref_path, default_profile_id,
                allowed_profile_ids_json, max_spawn_depth, max_children,
                version, updated_at_ms
         FROM roles WHERE id = ?1",
        [id],
        map_role_row,
    )
    .optional()
}

pub(crate) fn read_thread_latest_limits(
    tx: &Transaction<'_>,
    thread_id: &str,
) -> rusqlite::Result<(Option<i64>, Option<i64>)> {
    let resolved_json: Option<String> = tx
        .query_row(
            "SELECT resolved_json FROM run_snapshots
             WHERE thread_id = ?1
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = resolved_json else {
        return Ok((None, None));
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Ok((None, None));
    };
    let max_children = parsed.get("maxChildren").and_then(Value::as_i64);
    let max_spawn_depth = parsed.get("maxSpawnDepth").and_then(Value::as_i64);
    Ok((max_children, max_spawn_depth))
}

pub(crate) fn thread_hierarchy_stats(
    tx: &Transaction<'_>,
    thread_id: &str,
) -> rusqlite::Result<(Option<String>, i64, i64)> {
    let parent_thread_id: Option<String> = tx.query_row(
        "SELECT parent_thread_id FROM threads WHERE id = ?1",
        [thread_id],
        |row| row.get(0),
    )?;
    let depth: i64 = tx.query_row(
        "WITH RECURSIVE ancestors(id, parent_thread_id) AS (
            SELECT id, parent_thread_id FROM threads WHERE id = ?1
            UNION ALL
            SELECT threads.id, threads.parent_thread_id
            FROM threads JOIN ancestors ON threads.id = ancestors.parent_thread_id
         )
         SELECT COUNT(*) - 1 FROM ancestors",
        [thread_id],
        |row| row.get(0),
    )?;
    let parent_children_count = match parent_thread_id.as_deref() {
        Some(parent) => tx.query_row(
            "SELECT COUNT(*) FROM threads WHERE parent_thread_id = ?1",
            [parent],
            |row| row.get(0),
        )?,
        None => 0,
    };
    Ok((parent_thread_id, depth, parent_children_count))
}

pub(crate) fn min_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

pub(crate) fn permission_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::Plan | PermissionMode::ReadOnly => 0,
        PermissionMode::ApprovalRequired => 1,
        PermissionMode::WorkspaceWrite => 2,
        PermissionMode::FullAccess => 3,
    }
}

fn check_required_capability(
    caps: &crate::provider::ProviderCapabilities,
    required: &str,
) -> bool {
    match required {
        "authVerified" | "auth_verified" => caps.auth_verified,
        "supportsCancel" | "supports_cancel" => caps.supports_cancel,
        "sessionIsolation" | "session_isolation" => caps.session_isolation,
        "supportsResume" | "supports_resume" => caps.supports_resume,
        _ => false,
    }
}

pub(crate) fn resolve_execution_tx(
    tx: &Transaction<'_>,
    providers: &ProviderRegistry,
    input: &ResolveRunInput<'_>,
) -> Result<ResolvedExecution> {
    let (thread_project_id, thread_agent_id): (Option<String>, Option<String>) = tx.query_row(
        "SELECT project_id, agent_id FROM threads WHERE id = ?1",
        [input.thread_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;

    if let (Some(req_pid), Some(tp)) = (input.project_id, &thread_project_id) {
        if req_pid != tp {
            return Err(ProfileError::Forbidden(
                "project_scope_violation",
                format!(
                    "Requested projectId '{req_pid}' does not match thread project '{tp}'."
                ),
            ));
        }
    }

    let effective_agent_id: Option<String> = input
        .agent_id
        .map(str::to_owned)
        .or(thread_agent_id);

    let agent = match effective_agent_id.as_deref() {
        Some(aid) => {
            let loaded = agents::read_agent_tx(tx, aid)?.ok_or_else(|| {
                ProfileError::NotFound("agent_not_found", format!("Agent '{aid}' was not found."))
            })?;
            if loaded.status == "archived" {
                return Err(ProfileError::Conflict(
                    "agent_archived",
                    format!("Agent '{aid}' is archived and cannot be launched."),
                ));
            }
            Some(loaded)
        }
        None => None,
    };

    let explicit_or_thread_project_id: Option<String> = input
        .project_id
        .map(str::to_owned)
        .or(thread_project_id);

    if let (Some(pid), Some(a)) = (&explicit_or_thread_project_id, &agent) {
        if a.project_id != *pid {
            return Err(ProfileError::Forbidden(
                "project_scope_violation",
                format!(
                    "Agent '{}' belongs to project '{}' and cannot run in project '{pid}'.",
                    a.id, a.project_id
                ),
            ));
        }
    }

    let effective_project_id: Option<String> = explicit_or_thread_project_id
        .or_else(|| agent.as_ref().map(|a| a.project_id.clone()));

    let project = match effective_project_id.as_deref() {
        Some(pid) => Some(agents::read_project_tx(tx, pid)?.ok_or_else(|| {
            ProfileError::NotFound(
                "project_not_found",
                format!("Project '{pid}' was not found."),
            )
        })?),
        None => None,
    };

    agents::check_memory_refs_scope_tx(tx, effective_project_id.as_deref(), input.memory_refs)?;
    if let Some(ref a) = agent {
        agents::check_memory_refs_scope_tx(tx, effective_project_id.as_deref(), &a.memory_refs)?;
    }

    let mut memory_refs: Vec<String> = Vec::new();
    if let Some(ref a) = agent {
        for mem in &a.memory_refs {
            if !memory_refs.contains(mem) {
                memory_refs.push(mem.clone());
            }
        }
    }
    for mem in input.memory_refs {
        if !memory_refs.contains(mem) {
            memory_refs.push(mem.clone());
        }
    }

    let isolation_boundary = match project {
        Some(ref p) => p.isolation_boundary.clone(),
        None => IsolationBoundary::unscoped(),
    };

    let effective_role_id: Option<String> = input
        .role_id
        .map(str::to_owned)
        .or_else(|| agent.as_ref().and_then(|a| a.role_id.clone()))
        .or_else(|| project.as_ref().and_then(|p| p.default_role_id.clone()));

    let role = match effective_role_id.as_deref() {
        Some(role_id) => Some(read_role_tx(tx, role_id)?.ok_or_else(|| {
            ProfileError::NotFound("role_not_found", format!("Role '{role_id}' was not found."))
        })?),
        None => None,
    };

    let effective_profile_id: Option<String> = input
        .profile_id
        .map(str::to_owned)
        .or_else(|| agent.as_ref().and_then(|a| a.profile_id.clone()))
        .or_else(|| role.as_ref().and_then(|r| r.default_profile_id.clone()));

    let profile = match effective_profile_id.as_deref() {
        Some(profile_id) => {
            let prof = read_profile_tx(tx, profile_id)?.ok_or_else(|| {
                ProfileError::NotFound(
                    "profile_not_found",
                    format!("Profile '{profile_id}' was not found."),
                )
            })?;
            if prof.status == "deprecated" {
                return Err(ProfileError::Conflict(
                    "profile_deprecated",
                    format!("Profile '{profile_id}' is deprecated."),
                ));
            }
            if let Some(ref r) = role {
                if !r.allowed_profile_ids.is_empty()
                    && !r.allowed_profile_ids.iter().any(|allowed| allowed == &prof.id)
                {
                    return Err(ProfileError::Forbidden(
                        "profile_not_allowed",
                        format!("Profile '{}' is not allowed by role '{}'.", prof.id, r.id),
                    ));
                }
            }
            if let Some(req_provider) = input.provider_id {
                if req_provider != prof.provider_id {
                    return Err(ProfileError::BadRequest(
                        "provider_profile_mismatch",
                        format!(
                            "Requested providerId '{req_provider}' conflicts with profile '{}' provider '{}'.",
                            prof.id, prof.provider_id
                        ),
                    ));
                }
            }
            Some(prof)
        }
        None => None,
    };

    let (adapter, permission_mode, provider_id) = match profile {
        Some(ref prof) => {
            let adapter = providers.get_adapter(&prof.provider_id).ok_or_else(|| {
                ProfileError::Forbidden(
                    "unsupported_required_constraint",
                    format!("Provider '{}' is not registered.", prof.provider_id),
                )
            })?;
            let caps = adapter.capabilities();
            if let Err(rej) = caps.validate_mandatory(&prof.provider_id) {
                return Err(ProfileError::Forbidden(
                    "unsupported_required_constraint",
                    rej.message,
                ));
            }
            for req_cap in &prof.required_capabilities {
                if !check_required_capability(caps, req_cap) {
                    return Err(ProfileError::Forbidden(
                        "unsupported_required_constraint",
                        format!(
                            "Provider '{}' does not support required capability '{}'.",
                            prof.provider_id, req_cap
                        ),
                    ));
                }
            }
            let prof_mode = match prof.permission_mode.as_deref() {
                Some(raw) => Some(PermissionMode::parse(raw).map_err(|rej| {
                    ProfileError::Forbidden("unsupported_required_constraint", rej.message)
                })?),
                None => None,
            };
            let req_mode = match input.permission_mode {
                Some(raw) => Some(PermissionMode::parse(raw).map_err(|rej| {
                    ProfileError::Forbidden("unsupported_required_constraint", rej.message)
                })?),
                None => None,
            };
            if let (Some(pm), Some(rm)) = (prof_mode, req_mode) {
                if permission_rank(rm) > permission_rank(pm) {
                    return Err(ProfileError::Forbidden(
                        "unsupported_required_constraint",
                        format!(
                            "Requested permission mode '{}' exceeds profile permission mode '{}'.",
                            rm.as_str(),
                            pm.as_str()
                        ),
                    ));
                }
            }
            let effective_mode = req_mode
                .or(prof_mode)
                .unwrap_or(PermissionMode::WorkspaceWrite);
            if !caps.allowed_permission_modes.contains(&effective_mode) {
                return Err(ProfileError::Forbidden(
                    "unsupported_required_constraint",
                    format!(
                        "Provider '{}' does not permit permission mode '{}'.",
                        prof.provider_id,
                        effective_mode.as_str()
                    ),
                ));
            }
            if input.resume_session_id.is_some() && !caps.supports_resume {
                return Err(ProfileError::Forbidden(
                    "unsupported_required_constraint",
                    format!("Provider '{}' does not support session resume.", prof.provider_id),
                ));
            }
            (adapter, effective_mode, prof.provider_id.clone())
        }
        None => {
            let pid = input.provider_id.ok_or_else(|| {
                ProfileError::BadRequest(
                    "missing_provider_or_profile",
                    "Specify providerId, profileId, or a roleId with defaultProfileId.".to_owned(),
                )
            })?;
            let (adapter, mode) = providers
                .resolve_and_validate(pid, input.permission_mode, input.resume_session_id)
                .map_err(|rej| ProfileError::Forbidden(rej.code, rej.message))?;
            (adapter, mode, pid.to_owned())
        }
    };

    let (parent_thread_id, depth, parent_children_count) =
        thread_hierarchy_stats(tx, input.thread_id)?;
    let (parent_max_children, parent_max_depth) = match parent_thread_id.as_deref() {
        Some(parent) => read_thread_latest_limits(tx, parent)?,
        None => (None, None),
    };

    let role_max_children = role.as_ref().and_then(|r| r.max_children);
    let role_max_depth = role.as_ref().and_then(|r| r.max_spawn_depth);
    let profile_max_children = profile.as_ref().and_then(|p| p.max_children);

    let effective_max_spawn_depth = min_opt(role_max_depth, parent_max_depth);
    if let Some(max_depth) = effective_max_spawn_depth {
        if depth > max_depth {
            return Err(ProfileError::Forbidden(
                "limit_exceeded",
                format!("Thread depth {depth} exceeds maxSpawnDepth {max_depth}."),
            ));
        }
    }

    let own_max_children = min_opt(role_max_children, profile_max_children);
    let parent_enforced_max_children = min_opt(parent_max_children, own_max_children);
    if parent_thread_id.is_some() {
        if let Some(max_children) = parent_enforced_max_children {
            if parent_children_count > max_children {
                return Err(ProfileError::Forbidden(
                    "limit_exceeded",
                    format!(
                        "Parent child count {parent_children_count} exceeds maxChildren {max_children}."
                    ),
                ));
            }
        }
    }

    let spawn_source = match input.spawn_source {
        Some(src) => src.to_owned(),
        None if parent_thread_id.is_some() => "child_spawn".to_owned(),
        None => "direct".to_owned(),
    };

    Ok(ResolvedExecution {
        adapter,
        provider_id,
        permission_mode,
        project,
        agent,
        memory_refs,
        isolation_boundary,
        profile,
        role,
        spawn_source,
        effective_max_children: own_max_children,
        effective_max_spawn_depth,
    })
}

pub(crate) fn insert_run_snapshot_tx(
    tx: &Transaction<'_>,
    run_id: &str,
    thread_id: &str,
    resolved: &ResolvedExecution,
) -> rusqlite::Result<RunSnapshot> {
    let created_at_ms = now_ms()?;
    let project_id = resolved.project.as_ref().map(|p| p.id.clone());
    let agent_id = resolved.agent.as_ref().map(|a| a.id.clone());
    let agent_version = resolved.agent.as_ref().map(|a| a.version);
    let profile_id = resolved.profile.as_ref().map(|p| p.id.clone());
    let profile_version = resolved.profile.as_ref().map(|p| p.version);
    let role_id = resolved.role.as_ref().map(|r| r.id.clone());
    let role_version = resolved.role.as_ref().map(|r| r.version);
    let model = resolved.profile.as_ref().and_then(|p| p.model.clone());
    let reasoning = resolved.profile.as_ref().and_then(|p| p.reasoning.clone());
    let knowledge_ref_path = resolved
        .role
        .as_ref()
        .and_then(|r| r.knowledge_ref_path.clone());
    let permission_mode = resolved.permission_mode.as_str().to_owned();
    let required_capabilities = resolved
        .profile
        .as_ref()
        .map(|p| p.required_capabilities.clone())
        .unwrap_or_default();
    let memory_refs = resolved.memory_refs.clone();
    let isolation_boundary = resolved.isolation_boundary.clone();
    let memory_refs_json =
        serde_json::to_string(&memory_refs).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let isolation_boundary_json =
        serde_json::to_string(&isolation_boundary).map_err(|_| rusqlite::Error::InvalidQuery)?;

    let resolved_value = json!({
        "providerId": resolved.provider_id,
        "model": model,
        "reasoning": reasoning,
        "permissionMode": permission_mode,
        "projectId": project_id,
        "agentId": agent_id,
        "agentVersion": agent_version,
        "memoryRefs": memory_refs,
        "isolationBoundary": isolation_boundary,
        "profileId": profile_id,
        "profileVersion": profile_version,
        "roleId": role_id,
        "roleVersion": role_version,
        "knowledgeRefPath": knowledge_ref_path,
        "requiredCapabilities": required_capabilities,
        "maxChildren": resolved.effective_max_children,
        "maxSpawnDepth": resolved.effective_max_spawn_depth,
        "spawnSource": resolved.spawn_source,
    });
    let resolved_json = resolved_value.to_string();

    tx.execute(
        "INSERT INTO run_snapshots (
            run_id, thread_id, project_id, agent_id, agent_version,
            profile_id, profile_version, role_id, role_version,
            provider_id, model, reasoning, permission_mode, knowledge_ref_path,
            memory_refs_json, isolation_boundary_json,
            spawn_source, resolved_json, created_at_ms
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            run_id,
            thread_id,
            project_id,
            agent_id,
            agent_version,
            profile_id,
            profile_version,
            role_id,
            role_version,
            resolved.provider_id,
            model,
            reasoning,
            permission_mode,
            knowledge_ref_path,
            memory_refs_json,
            isolation_boundary_json,
            resolved.spawn_source,
            resolved_json,
            created_at_ms,
        ],
    )?;

    Ok(RunSnapshot {
        run_id: run_id.to_owned(),
        thread_id: thread_id.to_owned(),
        project_id,
        agent_id,
        agent_version,
        profile_id,
        profile_version,
        role_id,
        role_version,
        provider_id: resolved.provider_id.clone(),
        model,
        reasoning,
        permission_mode,
        knowledge_ref_path,
        memory_refs,
        isolation_boundary,
        spawn_source: resolved.spawn_source.clone(),
        resolved: resolved_value,
        created_at_ms,
    })
}

fn map_profile_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    let caps_raw: String = row.get(7)?;
    let required_capabilities: Vec<String> = serde_json::from_str(&caps_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(Profile {
        id: row.get(0)?,
        name: row.get(1)?,
        provider_id: row.get(2)?,
        model: row.get(3)?,
        reasoning: row.get(4)?,
        permission_mode: row.get(5)?,
        max_children: row.get(6)?,
        required_capabilities,
        status: row.get(8)?,
        version: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

fn map_role_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Role> {
    let allowed_raw: String = row.get(4)?;
    let allowed_profile_ids: Vec<String> = serde_json::from_str(&allowed_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(Role {
        id: row.get(0)?,
        name: row.get(1)?,
        knowledge_ref_path: row.get(2)?,
        default_profile_id: row.get(3)?,
        allowed_profile_ids,
        max_spawn_depth: row.get(5)?,
        max_children: row.get(6)?,
        version: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
}

fn map_run_snapshot_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<RunSnapshot> {
    let memory_refs_raw: String = row.get(14)?;
    let memory_refs: Vec<String> = serde_json::from_str(&memory_refs_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(14, rusqlite::types::Type::Text, Box::new(err))
    })?;
    let boundary_raw: String = row.get(15)?;
    let isolation_boundary: IsolationBoundary = serde_json::from_str(&boundary_raw)
        .unwrap_or_else(|_| IsolationBoundary::unscoped());
    let resolved_raw: String = row.get(17)?;
    let resolved: Value = serde_json::from_str(&resolved_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(17, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(RunSnapshot {
        run_id: row.get(0)?,
        thread_id: row.get(1)?,
        project_id: row.get(2)?,
        agent_id: row.get(3)?,
        agent_version: row.get(4)?,
        profile_id: row.get(5)?,
        profile_version: row.get(6)?,
        role_id: row.get(7)?,
        role_version: row.get(8)?,
        provider_id: row.get(9)?,
        model: row.get(10)?,
        reasoning: row.get(11)?,
        permission_mode: row.get(12)?,
        knowledge_ref_path: row.get(13)?,
        memory_refs,
        isolation_boundary,
        spawn_source: row.get(16)?,
        resolved,
        created_at_ms: row.get(18)?,
    })
}
