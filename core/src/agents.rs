use crate::profiles::{self, ProfileError, now_ms};
use crate::runs::Runs;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub(crate) const ISOLATION_MODES: [&str; 3] = [
    "logical_only",
    "job_object_process",
    "isolated_dev_vault",
];

pub(crate) const AGENT_STATUSES: [&str; 3] = ["dormant", "active", "archived"];

pub(crate) const AUTH_RESOURCE_KINDS: [&str; 4] = [
    "memory_ref",
    "knowledge_prefix",
    "agent",
    "thread",
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IsolationBoundary {
    pub isolation_mode: String,
    pub logical_separation: bool,
    pub os_sandbox: bool,
    pub process_ownership: String,
    pub summary: String,
}

impl IsolationBoundary {
    pub(crate) fn for_project_mode(mode: &str) -> Self {
        let summary = match mode {
            "job_object_process" => {
                "Logical project scope separation with Windows Job Object process tree ownership; no OS sandbox."
            }
            "isolated_dev_vault" => {
                "Logical project scope separation targeting an isolated dev vault; no OS sandbox (process lifecycle owned by Windows Job Object)."
            }
            _ => {
                "Logical project scope separation only; no OS sandbox (process lifecycle tracked by Windows Job Object)."
            }
        };
        Self {
            isolation_mode: mode.to_owned(),
            logical_separation: true,
            os_sandbox: false,
            process_ownership: "windows_job_object".to_owned(),
            summary: summary.to_owned(),
        }
    }

    pub(crate) fn unscoped() -> Self {
        Self {
            isolation_mode: "logical_only".to_owned(),
            logical_separation: false,
            os_sandbox: false,
            process_ownership: "windows_job_object".to_owned(),
            summary: "No project scope attached; no OS sandbox (process lifecycle owned by Windows Job Object)."
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Project {
    pub id: String,
    pub name: String,
    pub root_scope_path: Option<String>,
    pub isolation_mode: String,
    pub isolation_boundary: IsolationBoundary,
    pub default_role_id: Option<String>,
    pub version: i64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Agent {
    pub id: String,
    pub name: String,
    pub project_id: String,
    pub role_id: Option<String>,
    pub profile_id: Option<String>,
    pub memory_refs: Vec<String>,
    pub status: String,
    pub version: i64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectAuthorization {
    pub project_id: String,
    pub resource_kind: String,
    pub resource_ref: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionLease {
    pub provider_id: String,
    pub native_session_id: String,
    pub run_id: String,
    pub thread_id: String,
    pub agent_id: Option<String>,
    pub acquired_at_ms: u64,
}

pub(crate) struct CreateProjectInput {
    pub id: Option<String>,
    pub name: String,
    pub root_scope_path: Option<String>,
    pub isolation_mode: String,
    pub default_role_id: Option<String>,
    pub authorized_memory_refs: Vec<String>,
}

pub(crate) struct UpdateProjectInput {
    pub name: Option<String>,
    pub root_scope_path: Option<Option<String>>,
    pub isolation_mode: Option<String>,
    pub default_role_id: Option<Option<String>>,
}

pub(crate) struct CreateAgentInput {
    pub id: Option<String>,
    pub name: String,
    pub project_id: String,
    pub role_id: Option<String>,
    pub profile_id: Option<String>,
    pub memory_refs: Vec<String>,
    pub status: String,
}

pub(crate) struct UpdateAgentInput {
    pub name: Option<String>,
    pub role_id: Option<Option<String>>,
    pub profile_id: Option<Option<String>>,
    pub memory_refs: Option<Vec<String>>,
    pub status: Option<String>,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            root_scope_path TEXT,
            isolation_mode TEXT NOT NULL DEFAULT 'logical_only'
                CHECK (isolation_mode IN ('logical_only', 'job_object_process', 'isolated_dev_vault')),
            default_role_id TEXT,
            version INTEGER NOT NULL DEFAULT 1,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS agents (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            project_id TEXT NOT NULL REFERENCES projects(id),
            role_id TEXT,
            profile_id TEXT,
            memory_refs_json TEXT NOT NULL DEFAULT '[]',
            status TEXT NOT NULL DEFAULT 'dormant'
                CHECK (status IN ('dormant', 'active', 'archived')),
            version INTEGER NOT NULL DEFAULT 1,
            updated_at_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS agents_by_project ON agents (project_id, id);
        CREATE TABLE IF NOT EXISTS project_authorizations (
            project_id TEXT NOT NULL REFERENCES projects(id),
            resource_kind TEXT NOT NULL,
            resource_ref TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            PRIMARY KEY (project_id, resource_kind, resource_ref)
        );
        CREATE INDEX IF NOT EXISTS project_auth_by_resource
            ON project_authorizations (resource_kind, resource_ref);
        CREATE TABLE IF NOT EXISTS session_leases (
            provider_id TEXT NOT NULL,
            native_session_id TEXT NOT NULL,
            run_id TEXT NOT NULL REFERENCES runs(id),
            thread_id TEXT NOT NULL REFERENCES threads(id),
            agent_id TEXT,
            acquired_at_ms INTEGER NOT NULL,
            PRIMARY KEY (provider_id, native_session_id)
        );
        CREATE INDEX IF NOT EXISTS session_leases_by_run ON session_leases (run_id);",
    )?;

    for (table, column, ddl) in [
        (
            "threads",
            "project_id",
            "ALTER TABLE threads ADD COLUMN project_id TEXT REFERENCES projects(id)",
        ),
        (
            "threads",
            "agent_id",
            "ALTER TABLE threads ADD COLUMN agent_id TEXT REFERENCES agents(id)",
        ),
        (
            "runs",
            "project_id",
            "ALTER TABLE runs ADD COLUMN project_id TEXT REFERENCES projects(id)",
        ),
        (
            "runs",
            "agent_id",
            "ALTER TABLE runs ADD COLUMN agent_id TEXT REFERENCES agents(id)",
        ),
    ] {
        let query = format!("SELECT EXISTS (SELECT 1 FROM pragma_table_info('{table}') WHERE name = ?1)");
        let exists: bool = tx.query_row(&query, [column], |row| row.get(0))?;
        if !exists {
            tx.execute(ddl, [])?;
        }
    }

    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS threads_by_project ON threads (project_id, id);
         CREATE INDEX IF NOT EXISTS runs_by_project ON runs (project_id, id);",
    )?;
    Ok(())
}

impl Runs {
    pub(crate) fn create_project(&self, input: CreateProjectInput) -> profiles::Result<Project> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(ref role_id) = input.default_role_id {
            if profiles::read_role_tx(&tx, role_id)?.is_none() {
                return Err(ProfileError::NotFound(
                    "role_not_found",
                    format!("Role '{role_id}' was not found."),
                ));
            }
        }
        let ts = now_ms()?;
        let id = match input.id {
            Some(requested) => {
                let inserted = tx.execute(
                    "INSERT INTO projects (
                        id, name, root_scope_path, isolation_mode, default_role_id, version, updated_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
                    ON CONFLICT(id) DO NOTHING",
                    params![
                        requested,
                        input.name,
                        input.root_scope_path,
                        input.isolation_mode,
                        input.default_role_id,
                        ts,
                    ],
                )?;
                if inserted == 0 {
                    return Err(ProfileError::Conflict(
                        "project_exists",
                        format!("Project '{requested}' already exists."),
                    ));
                }
                requested
            }
            None => tx.query_row(
                "INSERT INTO projects (
                    id, name, root_scope_path, isolation_mode, default_role_id, version, updated_at_ms
                ) VALUES (
                    'project-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, 1, ?5
                ) RETURNING id",
                params![
                    input.name,
                    input.root_scope_path,
                    input.isolation_mode,
                    input.default_role_id,
                    ts,
                ],
                |row| row.get(0),
            )?,
        };
        for mem_ref in &input.authorized_memory_refs {
            tx.execute(
                "INSERT OR IGNORE INTO project_authorizations (project_id, resource_kind, resource_ref, created_at_ms)
                 VALUES (?1, 'memory_ref', ?2, ?3)",
                params![id, mem_ref, ts],
            )?;
        }
        let project = read_project_tx(&tx, &id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(project)
    }

    pub(crate) fn list_projects(&self) -> profiles::Result<Vec<Project>> {
        let db = self.connection.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT id, name, root_scope_path, isolation_mode, default_role_id, version, updated_at_ms
             FROM projects ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], map_project_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn get_project(&self, id: &str) -> profiles::Result<Project> {
        let db = self.connection.lock().unwrap();
        db.query_row(
            "SELECT id, name, root_scope_path, isolation_mode, default_role_id, version, updated_at_ms
             FROM projects WHERE id = ?1",
            [id],
            map_project_row,
        )
        .optional()?
        .ok_or_else(|| {
            ProfileError::NotFound("project_not_found", format!("Project '{id}' was not found."))
        })
    }

    pub(crate) fn update_project(
        &self,
        id: &str,
        input: UpdateProjectInput,
    ) -> profiles::Result<Project> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_project_tx(&tx, id)?.ok_or_else(|| {
            ProfileError::NotFound("project_not_found", format!("Project '{id}' was not found."))
        })?;
        let name = input.name.unwrap_or(existing.name);
        let root_scope_path = input.root_scope_path.unwrap_or(existing.root_scope_path);
        let isolation_mode = input.isolation_mode.unwrap_or(existing.isolation_mode);
        let default_role_id = input.default_role_id.unwrap_or(existing.default_role_id);
        if let Some(ref role_id) = default_role_id {
            if profiles::read_role_tx(&tx, role_id)?.is_none() {
                return Err(ProfileError::NotFound(
                    "role_not_found",
                    format!("Role '{role_id}' was not found."),
                ));
            }
        }
        let ts = now_ms()?;
        tx.execute(
            "UPDATE projects
             SET name = ?1, root_scope_path = ?2, isolation_mode = ?3, default_role_id = ?4,
                 version = version + 1, updated_at_ms = ?5
             WHERE id = ?6",
            params![name, root_scope_path, isolation_mode, default_role_id, ts, id],
        )?;
        let updated = read_project_tx(&tx, id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn add_project_authorization(
        &self,
        project_id: &str,
        resource_kind: &str,
        resource_ref: &str,
    ) -> profiles::Result<ProjectAuthorization> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if read_project_tx(&tx, project_id)?.is_none() {
            return Err(ProfileError::NotFound(
                "project_not_found",
                format!("Project '{project_id}' was not found."),
            ));
        }
        let ts = now_ms()?;
        tx.execute(
            "INSERT OR IGNORE INTO project_authorizations (project_id, resource_kind, resource_ref, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![project_id, resource_kind, resource_ref, ts],
        )?;
        let auth = tx.query_row(
            "SELECT project_id, resource_kind, resource_ref, created_at_ms
             FROM project_authorizations
             WHERE project_id = ?1 AND resource_kind = ?2 AND resource_ref = ?3",
            params![project_id, resource_kind, resource_ref],
            map_auth_row,
        )?;
        tx.commit()?;
        Ok(auth)
    }

    pub(crate) fn list_project_authorizations(
        &self,
        project_id: &str,
    ) -> profiles::Result<Vec<ProjectAuthorization>> {
        let db = self.connection.lock().unwrap();
        let exists: bool = db.query_row(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE id = ?1)",
            [project_id],
            |row| row.get(0),
        )?;
        if !exists {
            return Err(ProfileError::NotFound(
                "project_not_found",
                format!("Project '{project_id}' was not found."),
            ));
        }
        let mut stmt = db.prepare(
            "SELECT project_id, resource_kind, resource_ref, created_at_ms
             FROM project_authorizations
             WHERE project_id = ?1
             ORDER BY resource_kind, resource_ref",
        )?;
        let rows = stmt
            .query_map([project_id], map_auth_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn create_agent(&self, input: CreateAgentInput) -> profiles::Result<Agent> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if read_project_tx(&tx, &input.project_id)?.is_none() {
            return Err(ProfileError::NotFound(
                "project_not_found",
                format!("Project '{}' was not found.", input.project_id),
            ));
        }
        if let Some(ref role_id) = input.role_id {
            if profiles::read_role_tx(&tx, role_id)?.is_none() {
                return Err(ProfileError::NotFound(
                    "role_not_found",
                    format!("Role '{role_id}' was not found."),
                ));
            }
        }
        if let Some(ref profile_id) = input.profile_id {
            let prof = profiles::read_profile_tx(&tx, profile_id)?.ok_or_else(|| {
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
        }
        check_memory_refs_scope_tx(&tx, Some(&input.project_id), &input.memory_refs)?;

        let ts = now_ms()?;
        let mem_json =
            serde_json::to_string(&input.memory_refs).map_err(|_| ProfileError::Database)?;
        let id = match input.id {
            Some(requested) => {
                let inserted = tx.execute(
                    "INSERT INTO agents (
                        id, name, project_id, role_id, profile_id, memory_refs_json,
                        status, version, updated_at_ms
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8)
                    ON CONFLICT(id) DO NOTHING",
                    params![
                        requested,
                        input.name,
                        input.project_id,
                        input.role_id,
                        input.profile_id,
                        mem_json,
                        input.status,
                        ts,
                    ],
                )?;
                if inserted == 0 {
                    return Err(ProfileError::Conflict(
                        "agent_exists",
                        format!("Agent '{requested}' already exists."),
                    ));
                }
                requested
            }
            None => tx.query_row(
                "INSERT INTO agents (
                    id, name, project_id, role_id, profile_id, memory_refs_json,
                    status, version, updated_at_ms
                ) VALUES (
                    'agent-' || lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, 1, ?7
                ) RETURNING id",
                params![
                    input.name,
                    input.project_id,
                    input.role_id,
                    input.profile_id,
                    mem_json,
                    input.status,
                    ts,
                ],
                |row| row.get(0),
            )?,
        };
        for mem_ref in &input.memory_refs {
            tx.execute(
                "INSERT OR IGNORE INTO project_authorizations (project_id, resource_kind, resource_ref, created_at_ms)
                 VALUES (?1, 'memory_ref', ?2, ?3)",
                params![input.project_id, mem_ref, ts],
            )?;
        }
        let agent = read_agent_tx(&tx, &id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(agent)
    }

    pub(crate) fn list_agents(&self, project_id: Option<&str>) -> profiles::Result<Vec<Agent>> {
        let db = self.connection.lock().unwrap();
        let rows = match project_id {
            Some(pid) => {
                let mut stmt = db.prepare(
                    "SELECT id, name, project_id, role_id, profile_id, memory_refs_json,
                            status, version, updated_at_ms
                     FROM agents WHERE project_id = ?1 ORDER BY id",
                )?;
                stmt.query_map([pid], map_agent_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
            None => {
                let mut stmt = db.prepare(
                    "SELECT id, name, project_id, role_id, profile_id, memory_refs_json,
                            status, version, updated_at_ms
                     FROM agents ORDER BY id",
                )?;
                stmt.query_map([], map_agent_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            }
        };
        Ok(rows)
    }

    pub(crate) fn get_agent(&self, id: &str) -> profiles::Result<Agent> {
        let db = self.connection.lock().unwrap();
        db.query_row(
            "SELECT id, name, project_id, role_id, profile_id, memory_refs_json,
                    status, version, updated_at_ms
             FROM agents WHERE id = ?1",
            [id],
            map_agent_row,
        )
        .optional()?
        .ok_or_else(|| {
            ProfileError::NotFound("agent_not_found", format!("Agent '{id}' was not found."))
        })
    }

    pub(crate) fn update_agent(
        &self,
        id: &str,
        input: UpdateAgentInput,
    ) -> profiles::Result<Agent> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = read_agent_tx(&tx, id)?.ok_or_else(|| {
            ProfileError::NotFound("agent_not_found", format!("Agent '{id}' was not found."))
        })?;
        let name = input.name.unwrap_or(existing.name);
        let role_id = input.role_id.unwrap_or(existing.role_id);
        let profile_id = input.profile_id.unwrap_or(existing.profile_id);
        let memory_refs = input.memory_refs.unwrap_or(existing.memory_refs);
        let status = input.status.unwrap_or(existing.status);

        if let Some(ref rid) = role_id {
            if profiles::read_role_tx(&tx, rid)?.is_none() {
                return Err(ProfileError::NotFound(
                    "role_not_found",
                    format!("Role '{rid}' was not found."),
                ));
            }
        }
        if let Some(ref pid) = profile_id {
            let prof = profiles::read_profile_tx(&tx, pid)?.ok_or_else(|| {
                ProfileError::NotFound(
                    "profile_not_found",
                    format!("Profile '{pid}' was not found."),
                )
            })?;
            if prof.status == "deprecated" {
                return Err(ProfileError::Conflict(
                    "profile_deprecated",
                    format!("Profile '{pid}' is deprecated."),
                ));
            }
        }
        check_memory_refs_scope_tx(&tx, Some(&existing.project_id), &memory_refs)?;

        let ts = now_ms()?;
        let mem_json =
            serde_json::to_string(&memory_refs).map_err(|_| ProfileError::Database)?;
        tx.execute(
            "UPDATE agents
             SET name = ?1, role_id = ?2, profile_id = ?3, memory_refs_json = ?4,
                 status = ?5, version = version + 1, updated_at_ms = ?6
             WHERE id = ?7",
            params![name, role_id, profile_id, mem_json, status, ts, id],
        )?;
        for mem_ref in &memory_refs {
            tx.execute(
                "INSERT OR IGNORE INTO project_authorizations (project_id, resource_kind, resource_ref, created_at_ms)
                 VALUES (?1, 'memory_ref', ?2, ?3)",
                params![existing.project_id, mem_ref, ts],
            )?;
        }
        let updated = read_agent_tx(&tx, id)?.ok_or(ProfileError::Database)?;
        tx.commit()?;
        Ok(updated)
    }

    pub(crate) fn list_session_leases(&self) -> profiles::Result<Vec<SessionLease>> {
        let db = self.connection.lock().unwrap();
        let mut stmt = db.prepare(
            "SELECT provider_id, native_session_id, run_id, thread_id, agent_id, acquired_at_ms
             FROM session_leases
             ORDER BY provider_id, native_session_id",
        )?;
        let rows = stmt
            .query_map([], map_lease_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub(crate) fn release_session_lease(&self, run_id: &str) -> rusqlite::Result<usize> {
        let mut db = self.connection.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = release_session_lease_tx(&tx, run_id)?;
        tx.commit()?;
        Ok(count)
    }
}

pub(crate) fn read_project_tx(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Project>> {
    tx.query_row(
        "SELECT id, name, root_scope_path, isolation_mode, default_role_id, version, updated_at_ms
         FROM projects WHERE id = ?1",
        [id],
        map_project_row,
    )
    .optional()
}

pub(crate) fn read_agent_tx(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Agent>> {
    tx.query_row(
        "SELECT id, name, project_id, role_id, profile_id, memory_refs_json,
                status, version, updated_at_ms
         FROM agents WHERE id = ?1",
        [id],
        map_agent_row,
    )
    .optional()
}

pub(crate) fn check_memory_refs_scope_tx(
    tx: &Transaction<'_>,
    project_id: Option<&str>,
    memory_refs: &[String],
) -> profiles::Result<()> {
    for mem_ref in memory_refs {
        match project_id {
            Some(pid) => {
                let authorized_here: bool = tx.query_row(
                    "SELECT EXISTS (
                        SELECT 1 FROM project_authorizations
                        WHERE project_id = ?1 AND resource_kind = 'memory_ref' AND resource_ref = ?2
                    )",
                    params![pid, mem_ref],
                    |row| row.get(0),
                )?;
                if authorized_here {
                    continue;
                }
                let other_project: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM project_authorizations
                         WHERE resource_kind = 'memory_ref' AND resource_ref = ?1 AND project_id != ?2
                         LIMIT 1",
                        params![mem_ref, pid],
                        |row| row.get(0),
                    )
                    .optional()?;
                if other_project.is_some() {
                    return Err(ProfileError::Forbidden(
                        "project_scope_violation",
                        format!(
                            "Memory reference '{mem_ref}' belongs to another project and is not authorized for project '{pid}'."
                        ),
                    ));
                }
            }
            None => {
                let owning_project: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM project_authorizations
                         WHERE resource_kind = 'memory_ref' AND resource_ref = ?1
                         LIMIT 1",
                        [mem_ref],
                        |row| row.get(0),
                    )
                    .optional()?;
                if owning_project.is_some() {
                    return Err(ProfileError::Forbidden(
                        "project_scope_violation",
                        format!(
                            "Memory reference '{mem_ref}' belongs to a project scope and cannot be accessed without project authorization."
                        ),
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn acquire_session_lease_tx(
    tx: &Transaction<'_>,
    provider_id: &str,
    native_session_id: &str,
    run_id: &str,
    thread_id: &str,
    agent_id: Option<&str>,
) -> profiles::Result<()> {
    // A lease held by the run's own live session passes to the run.
    tx.execute(
        "UPDATE session_leases SET run_id = ?1
         WHERE provider_id = ?2 AND native_session_id = ?3
           AND session_ref = (SELECT provider_session FROM runs WHERE id = ?1)",
        params![run_id, provider_id, native_session_id],
    )?;
    let existing_holder: Option<String> = tx
        .query_row(
            "SELECT run_id FROM session_leases WHERE provider_id = ?1 AND native_session_id = ?2",
            params![provider_id, native_session_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(holder) = existing_holder {
        if holder != run_id {
            return Err(ProfileError::Conflict(
                "session_lease_conflict",
                format!(
                    "Native session '{native_session_id}' on provider '{provider_id}' is currently leased by run '{holder}'."
                ),
            ));
        }
        return Ok(());
    }
    let ts = now_ms()?;
    tx.execute(
        "INSERT INTO session_leases (provider_id, native_session_id, run_id, thread_id, agent_id, acquired_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![provider_id, native_session_id, run_id, thread_id, agent_id, ts],
    )?;
    Ok(())
}

pub(crate) fn bind_session_lease_tx(
    tx: &Transaction<'_>,
    provider_id: &str,
    native_session_id: &str,
    run_id: &str,
    thread_id: &str,
    agent_id: Option<&str>,
) -> rusqlite::Result<bool> {
    let existing_holder: Option<String> = tx
        .query_row(
            "SELECT run_id FROM session_leases WHERE provider_id = ?1 AND native_session_id = ?2",
            params![provider_id, native_session_id],
            |row| row.get(0),
        )
        .optional()?;
    match existing_holder {
        Some(holder) if holder == run_id => Ok(true),
        Some(_) => Ok(false),
        None => {
            let ts = now_ms()?;
            tx.execute(
                "INSERT INTO session_leases (provider_id, native_session_id, run_id, thread_id, agent_id, acquired_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![provider_id, native_session_id, run_id, thread_id, agent_id, ts],
            )?;
            Ok(true)
        }
    }
}

pub(crate) fn release_session_lease_tx(tx: &Transaction<'_>, run_id: &str) -> rusqlite::Result<usize> {
    tx.execute("DELETE FROM session_leases WHERE run_id = ?1 AND session_ref IS NULL", [run_id])
}

pub(crate) fn release_terminal_session_leases_tx(tx: &Transaction<'_>) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM session_leases
         WHERE session_ref IS NULL
           AND run_id IN (SELECT id FROM runs WHERE status IN ('completed', 'failed', 'cancelled'))",
        [],
    )
}

fn map_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    let isolation_mode: String = row.get(3)?;
    let isolation_boundary = IsolationBoundary::for_project_mode(&isolation_mode);
    Ok(Project {
        id: row.get(0)?,
        name: row.get(1)?,
        root_scope_path: row.get(2)?,
        isolation_mode,
        isolation_boundary,
        default_role_id: row.get(4)?,
        version: row.get(5)?,
        updated_at_ms: row.get(6)?,
    })
}

fn map_agent_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Agent> {
    let mem_raw: String = row.get(5)?;
    let memory_refs: Vec<String> = serde_json::from_str(&mem_raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(err))
    })?;
    Ok(Agent {
        id: row.get(0)?,
        name: row.get(1)?,
        project_id: row.get(2)?,
        role_id: row.get(3)?,
        profile_id: row.get(4)?,
        memory_refs,
        status: row.get(6)?,
        version: row.get(7)?,
        updated_at_ms: row.get(8)?,
    })
}

fn map_auth_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectAuthorization> {
    Ok(ProjectAuthorization {
        project_id: row.get(0)?,
        resource_kind: row.get(1)?,
        resource_ref: row.get(2)?,
        created_at_ms: row.get(3)?,
    })
}

fn map_lease_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionLease> {
    Ok(SessionLease {
        provider_id: row.get(0)?,
        native_session_id: row.get(1)?,
        run_id: row.get(2)?,
        thread_id: row.get(3)?,
        agent_id: row.get(4)?,
        acquired_at_ms: row.get(5)?,
    })
}
