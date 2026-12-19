//! Local agent resolution (P1-04): from a logical agent id to everything a wake or a message
//! needs, using the registries Core already has. Nothing here adds a table.
//!
//! agent id -> `agents` (name, project, status)
//!          -> `roles` (id, version) -> latest `policy_snapshots` document
//!          -> `profiles` (provider id = the runtime) -> local endpoint
//!
//! The endpoint of every agent in Phase 1 is `Local`; a remote endpoint is Phase 4 and will need
//! its own registry fields then, not before.

use super::manager::TaskRow;
use super::policy::{self, Layer, Resolved};
use rusqlite::{OptionalExtension, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndpointKind {
    Local,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedAgent {
    pub agent_id: String,
    pub name: String,
    pub project_id: String,
    pub status: String,
    pub endpoint: EndpointKind,
    pub role_id: Option<String>,
    pub role_version: Option<i64>,
    pub profile_id: Option<String>,
    /// The runtime that runs this agent.
    pub provider_id: Option<String>,
}

pub(crate) fn resolve_agent(tx: &Transaction<'_>, agent_id: &str) -> rusqlite::Result<Option<ResolvedAgent>> {
    tx.query_row(
        "SELECT a.id, a.name, a.project_id, a.status, a.role_id, r.version, a.profile_id,
                COALESCE(p.provider_id, rp.provider_id)
           FROM agents a
           LEFT JOIN roles r ON r.id = a.role_id
           LEFT JOIN profiles p ON p.id = a.profile_id
           LEFT JOIN profiles rp ON rp.id = r.default_profile_id
          WHERE a.id = ?1",
        [agent_id],
        |r| {
            Ok(ResolvedAgent {
                agent_id: r.get(0)?,
                name: r.get(1)?,
                project_id: r.get(2)?,
                status: r.get(3)?,
                endpoint: EndpointKind::Local,
                role_id: r.get(4)?,
                role_version: r.get(5)?,
                profile_id: r.get(6)?,
                provider_id: r.get(7)?,
            })
        },
    )
    .optional()
}

/// The policy layers that bind an agent, least to most specific: Core's own constraints, then
/// the agent's role. (The project and task layers have no storage yet; see doc 11.)
pub(crate) fn policy_for(tx: &Transaction<'_>, agent_id: Option<&str>) -> rusqlite::Result<Resolved> {
    let mut layers = vec![policy::core_security_layer()];
    if let Some(agent) = agent_id.map(|id| resolve_agent(tx, id)).transpose()?.flatten() {
        if let Some(role) = agent.role_id.as_deref() {
            if let Some((_, document)) = policy::current(tx, role)? {
                layers.push(Layer { name: "role", document: Some(document) });
            }
        }
    }
    Ok(policy::resolve(&layers))
}

/// Binds a party to the role policy in force when it joins a task. Defaults (notification, wake,
/// routing, escalation) then come from that version for the life of the task; constraints are still
/// read live (`policy_for_task`). A party whose role has no published policy is bound to version 0,
/// "no defaults", so a policy published later does not change a task that already exists.
pub(crate) fn bind_task_policy(tx: &Transaction<'_>, task_id: &str, agent_id: &str, now: i64) -> rusqlite::Result<()> {
    let role = resolve_agent(tx, agent_id)?.and_then(|a| a.role_id);
    let version = match role.as_deref() {
        Some(role) => policy::current(tx, role)?.map_or(0, |(version, _)| version),
        None => 0,
    };
    tx.execute(
        "INSERT OR IGNORE INTO task_policy_bindings (task_id, agent_id, role_id, role_version, bound_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![task_id, agent_id, role, version, now],
    )?;
    Ok(())
}

/// The policy that governs `agent` on `task` (R3-01, ADR-009):
/// * **defaults** come from the immutable snapshot the agent was bound to, so notification, wake and
///   routing never change under a running task;
/// * **constraints** (delegation and communication lists, limits) are the snapshot's *and* the
///   role's current ones, combined as always: allow-lists intersect, deny-lists unite, limits take
///   the minimum. A tightening therefore takes effect on tasks already running; a loosening cannot
///   widen what the task was bound to;
/// * Core's own security layer always applies.
/// An agent not bound to the task (a third party) gets its role's current policy.
pub(crate) fn policy_for_task(tx: &Transaction<'_>, task_id: &str, agent_id: Option<&str>) -> rusqlite::Result<Resolved> {
    let mut layers = vec![policy::core_security_layer()];
    let Some(agent_id) = agent_id else { return Ok(policy::resolve(&layers)) };
    let current_role = resolve_agent(tx, agent_id)?.and_then(|a| a.role_id);
    let current = match current_role.as_deref() {
        Some(role) => policy::current(tx, role)?.map(|(_, document)| document),
        None => None,
    };
    let bound: Option<(Option<String>, i64)> = tx
        .query_row(
            "SELECT role_id, role_version FROM task_policy_bindings WHERE task_id = ?1 AND agent_id = ?2",
            rusqlite::params![task_id, agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match bound {
        None => layers.push(Layer { name: "role", document: current }),
        Some((role, version)) => {
            let snapshot = match (role.as_deref(), version) {
                (Some(role), version) if version > 0 => policy::at_version(tx, role, version)?,
                _ => None,
            };
            layers.push(Layer { name: "role@bound", document: snapshot });
            layers.push(Layer { name: "role-constraints", document: current.map(|d| d.constraints_only()) });
        }
    }
    Ok(policy::resolve(&layers))
}

/// Of the reasons for waking `agent`, the ones still allowed (R3-03). A reason that came from a
/// message by a registered agent was permitted when it was made; it is permitted now only if that
/// sender may still message the recipient under the policy as it stands. The rest (a timer, a
/// finished child, a recovery resume) are Core's own and are not communication.
pub(crate) fn allowed_reasons(
    tx: &Transaction<'_>,
    task_id: &str,
    agent: &str,
    reasons: &[serde_json::Value],
) -> rusqlite::Result<Vec<serde_json::Value>> {
    let task = super::manager::read_task(tx, task_id).ok();
    let mut kept = Vec::new();
    for reason in reasons {
        let purpose = reason.get("purpose").and_then(serde_json::Value::as_str).unwrap_or_default();
        let event = reason.get("event").and_then(serde_json::Value::as_str).unwrap_or_default();
        let is_message = matches!(purpose, "assignee_input" | "requester_input");
        let source: Option<String> = if is_message {
            tx.query_row("SELECT source FROM task_events WHERE event_id = ?1", [event], |r| r.get(0)).optional()?
        } else {
            None
        };
        let allowed = match source {
            Some(source) if source != agent && resolve_agent(tx, &source)?.is_some() => {
                can_message(tx, &source, agent, task.as_ref())?
            }
            _ => true,
        };
        if allowed {
            kept.push(reason.clone());
        }
    }
    Ok(kept)
}

/// May `from` start work with an agent of `to_role`? Closed by default.
pub(crate) fn can_delegate(tx: &Transaction<'_>, from_agent: &str, to_role: &str) -> rusqlite::Result<bool> {
    Ok(policy_for(tx, Some(from_agent))?.may_delegate_to(to_role))
}

/// May `from` message `to`? A deny wins; an allow-list is exclusive; with no list the default is
/// the task's own parties, requester and assignee, and nobody else.
pub(crate) fn can_message(
    tx: &Transaction<'_>,
    from_agent: &str,
    to_agent: &str,
    task: Option<&TaskRow>,
) -> rusqlite::Result<bool> {
    let policy = match task {
        Some(task) => policy_for_task(tx, &task.task_id, Some(from_agent))?,
        None => policy_for(tx, Some(from_agent))?,
    };
    let target_role = resolve_agent(tx, to_agent)?.and_then(|a| a.role_id);
    let names: Vec<&str> = [Some(to_agent), target_role.as_deref()].into_iter().flatten().collect();
    if names.iter().any(|name| policy.denied_targets.contains(*name)) {
        return Ok(false);
    }
    if let Some(allowed) = &policy.allowed_targets {
        return Ok(names.iter().any(|name| allowed.contains(*name)));
    }
    Ok(task.is_some_and(|task| {
        let parties = [task.requester_agent.as_deref(), task.assignee_agent.as_deref()];
        parties.contains(&Some(from_agent)) && parties.contains(&Some(to_agent))
    }))
}

/// What a tree may use (tasks made and recoveries spent) where the operator has set nothing.
pub(crate) const DEFAULT_ROOT_BUDGET: i64 = 20;
/// The largest ceiling an operator can set: a tree is always finite.
pub(crate) const MAX_ROOT_BUDGET: i64 = 10_000;
pub(crate) const ROOT_BUDGET_SETTING: &str = "a2a_root_budget_ceiling";

/// The operator's ceiling on every tree. Only Core's own API writes it, never a role or an agent.
pub(crate) fn root_budget_ceiling(tx: &Transaction<'_>) -> rusqlite::Result<i64> {
    // A database that never had the settings table has nothing set.
    let kept: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'grimoire_tool_settings')",
        [],
        |r| r.get(0),
    )?;
    if !kept {
        return Ok(DEFAULT_ROOT_BUDGET);
    }
    let set: Option<String> = tx
        .query_row("SELECT value FROM grimoire_tool_settings WHERE name = ?1", [ROOT_BUDGET_SETTING], |r| r.get(0))
        .optional()?;
    Ok(set.and_then(|value| value.parse().ok()).map_or(DEFAULT_ROOT_BUDGET, |n: i64| n.clamp(1, MAX_ROOT_BUDGET)))
}

/// The recovery limits that bind a task's assignee: the defaults, lowered (never raised) by the
/// role's `max_stall_resumes`, `max_recovery_total` and `root_budget`. These three are the only
/// `execution` limits a role may state in this build (`policy::unsupported`).
pub(crate) fn recovery_limits_for(
    tx: &Transaction<'_>,
    assignee: Option<&str>,
) -> rusqlite::Result<super::manager::RecoveryLimits> {
    let policy = policy_for(tx, assignee)?;
    let mut limits = super::manager::RecoveryLimits::default();
    if let Some(n) = policy.limit("max_stall_resumes") {
        limits.max_consecutive = limits.max_consecutive.min(n);
    }
    if let Some(n) = policy.limit("max_recovery_total") {
        limits.max_total = limits.max_total.min(n);
    }
    if let Some(n) = policy.limit("root_budget") {
        // The role's own, to be held under the operator's ceiling.
        limits.root_budget = Some(n);
    }
    Ok(limits)
}
