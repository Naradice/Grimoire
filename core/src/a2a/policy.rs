//! Role policy documents: validation, resolution and versioned snapshots
//! (ADR-008, ADR-009; docs/a2a/06, section 3).
//!
//! The vault role note is where a person writes policy; Core is where it is
//! enforced. The plugin parses a note into a JSON document and publishes it;
//! Core validates it again, keeps each accepted version as an immutable
//! snapshot, and resolves the layers. Resolution is a set of pure functions.

use super::ids::stable_id;
use crate::profiles::{GLOBAL_MAX_CHILDREN, GLOBAL_MAX_SPAWN_DEPTH};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const TOP_LEVEL: [&str; 9] = [
    "delegation",
    "communication",
    "execution",
    "notification",
    "wake",
    "synchronization",
    "routing",
    "escalation",
    "human_wait",
];
const LIMITS: [&str; 10] = [
    "max_parallel_tasks",
    "max_retries",
    "spawn_budget",
    "max_usage",
    "task_deadline_ms",
    "max_wait_ms",
    "max_stall_resumes",
    "max_recovery_total",
    "root_budget",
    "max_children",
];
const SYNC_MODES: [&str; 4] = ["immediate", "any", "all", "manual"];
const WAKE_VALUES: [&str; 2] = ["wake", "no_wake"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AllowedRole {
    pub role: String,
    pub max: Option<i64>,
}

/// One layer's document. `None` is "no opinion"; `Some(empty)` is a statement.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct PolicyDocument {
    pub allowed_roles: Option<Vec<AllowedRole>>,
    pub denied_roles: Option<Vec<String>>,
    pub allowed_targets: Option<Vec<String>>,
    pub denied_targets: Option<Vec<String>>,
    pub limits: BTreeMap<String, i64>,
    /// Flattened: `notification.completed`, `synchronization.default`, `human_wait`, ...
    pub defaults: BTreeMap<String, Value>,
}

#[derive(Debug, PartialEq)]
pub(crate) struct Parsed {
    pub document: PolicyDocument,
    pub warnings: Vec<String>,
}

fn as_limit(value: &Value, name: &str, errors: &mut Vec<String>) -> Option<i64> {
    match value.as_i64() {
        Some(number) if number >= 0 => Some(number),
        _ => {
            errors.push(format!("{name} must be a whole number of at least 0"));
            None
        }
    }
}

fn string_list(value: &Value, name: &str, errors: &mut Vec<String>) -> Option<Vec<String>> {
    let Some(items) = value.as_array() else {
        errors.push(format!("{name} must be a list"));
        return None;
    };
    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    for item in items {
        match item.as_str().map(str::trim) {
            Some(text) if !text.is_empty() => {
                if !seen.insert(text.to_owned()) {
                    errors.push(format!("{name} lists \"{text}\" twice"));
                }
                list.push(text.to_owned());
            }
            _ => errors.push(format!("{name} holds an entry that is not a non-empty string")),
        }
    }
    Some(list)
}

fn section<'a>(root: &'a Map<String, Value>, name: &str, warnings: &mut Vec<String>) -> Option<&'a Map<String, Value>> {
    match root.get(name) {
        None => None,
        Some(Value::Null) => {
            warnings.push(format!("{name} is null and is read as missing"));
            None
        }
        Some(Value::Object(map)) => Some(map),
        Some(_) => None,
    }
}

/// Validates a published document. Errors reject the whole document; warnings do not.
pub(crate) fn parse(document: &Value) -> Result<Parsed, Vec<String>> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    let Some(root) = document.as_object() else {
        return Err(vec!["a policy document must be an object".to_owned()]);
    };
    let mut parsed = PolicyDocument::default();
    for key in root.keys() {
        if key.starts_with("security") {
            errors.push("security constraints are set by Core and cannot be set in a role".to_owned());
        } else if !TOP_LEVEL.contains(&key.as_str()) {
            warnings.push(format!("unknown key \"{key}\" is kept and ignored"));
        }
    }
    for name in TOP_LEVEL {
        if matches!(root.get(name), Some(value) if !value.is_object() && !value.is_null() && name != "human_wait") {
            errors.push(format!("{name} must be an object"));
        }
    }
    if let Some(delegation) = section(root, "delegation", &mut warnings) {
        if let Some(value) = delegation.get("allowed_roles").filter(|v| !v.is_null()) {
            match value.as_array() {
                None => errors.push("delegation.allowed_roles must be a list".to_owned()),
                Some(items) => {
                    let mut seen = BTreeSet::new();
                    let mut list = Vec::new();
                    for item in items {
                        let (role, max) = match item {
                            Value::String(role) => (role.trim().to_owned(), None),
                            Value::Object(entry) => (
                                entry.get("role").and_then(Value::as_str).unwrap_or("").trim().to_owned(),
                                entry.get("max").and_then(|m| as_limit(m, "delegation.allowed_roles.max", &mut errors)),
                            ),
                            _ => (String::new(), None),
                        };
                        if role.is_empty() {
                            errors.push("delegation.allowed_roles holds an entry without a role".to_owned());
                        } else if !seen.insert(role.clone()) {
                            errors.push(format!("delegation.allowed_roles lists \"{role}\" twice"));
                        } else {
                            list.push(AllowedRole { role, max });
                        }
                    }
                    parsed.allowed_roles = Some(list);
                }
            }
        }
        if let Some(value) = delegation.get("denied_roles").filter(|v| !v.is_null()) {
            parsed.denied_roles = string_list(value, "delegation.denied_roles", &mut errors);
        }
        if let Some(value) = delegation.get("max_delegation_depth").filter(|v| !v.is_null()) {
            if let Some(limit) = as_limit(value, "delegation.max_delegation_depth", &mut errors) {
                parsed.limits.insert("max_delegation_depth".to_owned(), limit);
            }
        }
    }
    if let Some(communication) = section(root, "communication", &mut warnings) {
        if let Some(value) = communication.get("allowed_targets").filter(|v| !v.is_null()) {
            parsed.allowed_targets = string_list(value, "communication.allowed_targets", &mut errors);
        }
        if let Some(value) = communication.get("denied_targets").filter(|v| !v.is_null()) {
            parsed.denied_targets = string_list(value, "communication.denied_targets", &mut errors);
        }
    }
    if let Some(execution) = section(root, "execution", &mut warnings) {
        for (key, value) in execution {
            if value.is_null() {
                warnings.push(format!("execution.{key} is null and is read as missing"));
            } else if LIMITS.contains(&key.as_str()) {
                if let Some(limit) = as_limit(value, &format!("execution.{key}"), &mut errors) {
                    if key == "max_usage" && limit > 100 {
                        errors.push("execution.max_usage is a percentage from 0 to 100".to_owned());
                    }
                    parsed.limits.insert(key.clone(), limit);
                }
            } else {
                warnings.push(format!("unknown key \"execution.{key}\" is kept and ignored"));
            }
        }
    }
    for name in ["notification", "wake", "routing", "escalation"] {
        let Some(map) = section(root, name, &mut warnings) else { continue };
        for (key, value) in map {
            if value.is_null() {
                warnings.push(format!("{name}.{key} is null and is read as missing"));
                continue;
            }
            if name == "wake" && !value.as_str().is_some_and(|v| WAKE_VALUES.contains(&v)) && key != "debounce_ms" {
                errors.push(format!("wake.{key} must be \"wake\" or \"no_wake\""));
            }
            if name == "wake" && key == "debounce_ms" {
                as_limit(value, "wake.debounce_ms", &mut errors);
            }
            parsed.defaults.insert(format!("{name}.{key}"), value.clone());
        }
    }
    if let Some(map) = section(root, "synchronization", &mut warnings) {
        for (key, value) in map {
            match key.as_str() {
                "default" if !value.as_str().is_some_and(|mode| SYNC_MODES.contains(&mode)) => {
                    errors.push("synchronization.default must be immediate, any, all or manual".to_owned());
                }
                "priority_events" => {
                    string_list(value, "synchronization.priority_events", &mut errors);
                }
                _ if value.is_null() => warnings.push(format!("synchronization.{key} is null and is read as missing")),
                _ => {}
            }
            if !value.is_null() {
                parsed.defaults.insert(format!("synchronization.{key}"), value.clone());
            }
        }
    }
    if let Some(value) = root.get("human_wait").filter(|v| !v.is_null()) {
        if value.as_str().is_some_and(|mode| matches!(mode, "bounded" | "no_expiry")) {
            parsed.defaults.insert("human_wait".to_owned(), value.clone());
        } else {
            errors.push("human_wait must be \"bounded\" or \"no_expiry\"".to_owned());
        }
    }
    if errors.is_empty() { Ok(Parsed { document: parsed, warnings }) } else { Err(errors) }
}

/// Policy features a document may state and Core does not act on yet. Accepting them silently
/// would let a role believe it was constrained or configured when nothing happens, so `publish`
/// rejects them by name, with the phase that will implement them (P1-05).
pub(crate) fn unsupported(document: &PolicyDocument) -> Vec<String> {
    // `spawn_budget` and `max_usage` are held by `a2a_spawn::admit`.
    const ENFORCED_LIMITS: [&str; 9] = [
        "max_stall_resumes", "max_recovery_total", "root_budget", "spawn_budget", "max_usage", "max_parallel_tasks",
        "max_retries", "task_deadline_ms", "max_wait_ms",
    ];
    let mut problems = Vec::new();
    for name in document.limits.keys() {
        if !ENFORCED_LIMITS.contains(&name.as_str()) {
            let phase = match name.as_str() {
                "max_parallel_tasks" | "task_deadline_ms" | "max_wait_ms" => "Phase 2",
                _ => "Phase 2, with spawn policy moving into Core",
            };
            problems.push(format!("{name} is not enforced by this Core yet ({phase})"));
        }
    }
    for (key, value) in &document.defaults {
        let supported = match key.as_str() {
            "notification.completed" | "notification.failed" | "notification.input_required"
            | "notification.canceled" | "notification.thread_closed" => value
                .as_str()
                .is_some_and(|v| matches!(v, "notify:requester" | "notify:workflow_owner" | "none" | "escalate")
                    || v.strip_prefix("notify:agent:").is_some_and(|agent| !agent.is_empty())),
            "escalation.on_failed" => value.as_str().is_some_and(|v| matches!(v, "person" | "none")),
            "synchronization.default" => value.as_str().and_then(super::groups::Sync::parse).is_some(),
            "wake.debounce_ms" => value.as_i64().is_some_and(|ms| (0..=60_000).contains(&ms)),
            "human_wait" => value.as_str().is_some_and(|v| matches!(v, "bounded" | "no_expiry")),
            "human_wait.fail_after_ms" => value.as_i64().is_some_and(|ms| ms > 0),
            "routing.on_complete" => value.as_object().is_some_and(|rule| {
                rule.keys().all(|k| matches!(k.as_str(), "assigneeAgent" | "assigneeRole" | "instruction"))
                    && rule.values().all(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                    && rule.contains_key("assigneeAgent") != rule.contains_key("assigneeRole")
            }),
            key if key.starts_with("wake.") => true,
            _ => false,
        };
        if !supported {
            let phase = if key.starts_with("synchronization") || key.starts_with("routing") { "Phase 3, with task groups" } else { "a later phase" };
            problems.push(format!("{key} = {value} is not supported by this Core yet ({phase})"));
        }
    }
    problems
}

/// The layers, least to most specific, as docs/a2a/06 section 2 names them.
pub(crate) struct Layer {
    pub name: &'static str,
    pub document: Option<PolicyDocument>,
}

/// Core's own constraints. Never read from a vault.
pub(crate) fn core_security_layer() -> Layer {
    let mut document = PolicyDocument::default();
    document.limits.insert("max_children".to_owned(), GLOBAL_MAX_CHILDREN);
    document.limits.insert("max_delegation_depth".to_owned(), GLOBAL_MAX_SPAWN_DEPTH);
    document.limits.insert("max_wait_ms".to_owned(), 24 * 60 * 60 * 1000);
    Layer { name: "security", document: Some(document) }
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Resolved {
    /// `None`: no layer said anything; the closed default of the field applies.
    pub allowed_roles: Option<Vec<AllowedRole>>,
    pub denied_roles: BTreeSet<String>,
    pub allowed_targets: Option<BTreeSet<String>>,
    pub denied_targets: BTreeSet<String>,
    pub limits: BTreeMap<String, i64>,
    pub defaults: BTreeMap<String, Value>,
}

impl Resolved {
    /// Delegation is closed by default, as a role with no `spawn` list is today.
    pub(crate) fn may_delegate_to(&self, role: &str) -> bool {
        !self.denied_roles.contains(role)
            && self.allowed_roles.as_ref().is_some_and(|roles| roles.iter().any(|r| r.role == role))
    }

    /// `None` when communication is not constrained by any layer (the caller then
    /// applies "own requester and own children only").
    pub(crate) fn may_message(&self, target: &str) -> Option<bool> {
        if self.denied_targets.contains(target) {
            return Some(false);
        }
        self.allowed_targets.as_ref().map(|allowed| allowed.contains(target))
    }

    pub(crate) fn limit(&self, name: &str) -> Option<i64> {
        self.limits.get(name).copied()
    }

    pub(crate) fn delegation_max(&self, role: &str) -> Option<i64> {
        self.allowed_roles.as_ref()?.iter().find(|r| r.role == role)?.max
    }
}

/// Resolves layers given least to most specific. Rules (doc 06 section 3):
/// allow-lists intersect, deny-lists union, limits take the minimum, defaults
/// take the most specific layer's value key by key.
pub(crate) fn resolve(layers: &[Layer]) -> Resolved {
    let mut resolved = Resolved::default();
    for layer in layers {
        let Some(document) = &layer.document else { continue };
        if let Some(list) = &document.allowed_roles {
            resolved.allowed_roles = Some(match resolved.allowed_roles.take() {
                None => list.clone(),
                Some(current) => current
                    .into_iter()
                    .filter_map(|existing| {
                        let other = list.iter().find(|r| r.role == existing.role)?;
                        Some(AllowedRole {
                            max: match (existing.max, other.max) {
                                (Some(a), Some(b)) => Some(a.min(b)),
                                (a, b) => a.or(b),
                            },
                            role: existing.role,
                        })
                    })
                    .collect(),
            });
        }
        if let Some(list) = &document.denied_roles {
            resolved.denied_roles.extend(list.iter().cloned());
        }
        if let Some(list) = &document.allowed_targets {
            let set: BTreeSet<String> = list.iter().cloned().collect();
            resolved.allowed_targets = Some(match resolved.allowed_targets.take() {
                None => set,
                Some(current) => current.intersection(&set).cloned().collect(),
            });
        }
        if let Some(list) = &document.denied_targets {
            resolved.denied_targets.extend(list.iter().cloned());
        }
        for (name, value) in &document.limits {
            resolved
                .limits
                .entry(name.clone())
                .and_modify(|current| *current = (*current).min(*value))
                .or_insert(*value);
        }
        for (key, value) in &document.defaults {
            resolved.defaults.insert(key.clone(), value.clone());
        }
    }
    resolved
}

#[derive(Debug)]
pub(crate) enum PublishError {
    RoleNotFound,
    Invalid(Vec<String>),
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for PublishError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Published {
    pub role_version: i64,
    /// False when the same `source_hash` was already the latest accepted version.
    pub changed: bool,
    pub warnings: Vec<String>,
}

/// Accepts a document as a role's next version, or leaves the previous version in
/// force. One transaction: a crash keeps what was there.
pub(crate) fn publish(
    tx: &Transaction<'_>,
    role_id: &str,
    document: &Value,
    source_hash: &str,
    source_path: Option<&str>,
    now: i64,
) -> Result<Published, PublishError> {
    let version: Option<i64> =
        tx.query_row("SELECT version FROM roles WHERE id = ?1", [role_id], |r| r.get(0)).optional()?;
    let Some(version) = version else { return Err(PublishError::RoleNotFound) };
    let latest: Option<(String, i64)> = tx
        .query_row(
            "SELECT source_hash, role_version FROM policy_snapshots WHERE role_id = ?1
              ORDER BY role_version DESC LIMIT 1",
            [role_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((hash, role_version)) = &latest {
        if hash == source_hash {
            return Ok(Published { role_version: *role_version, changed: false, warnings: Vec::new() });
        }
    }
    let parsed = parse(document).map_err(PublishError::Invalid)?;
    let unsupported = unsupported(&parsed.document);
    if !unsupported.is_empty() {
        return Err(PublishError::Invalid(unsupported));
    }
    let next = version + 1;
    tx.execute("UPDATE roles SET version = ?2, updated_at_ms = ?3 WHERE id = ?1", params![role_id, next, now])?;
    tx.execute(
        "INSERT INTO policy_snapshots (snapshot_id, role_id, role_version, source_hash, source_path, document_json, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            stable_id("pol", &[role_id, &next.to_string()]),
            role_id,
            next,
            source_hash,
            source_path,
            document.to_string(),
            now
        ],
    )?;
    Ok(Published { role_version: next, changed: true, warnings: parsed.warnings })
}

/// The latest accepted document of a role, with its version.
pub(crate) fn current(tx: &Transaction<'_>, role_id: &str) -> rusqlite::Result<Option<(i64, PolicyDocument)>> {
    let row: Option<(i64, String)> = tx
        .query_row(
            "SELECT role_version, document_json FROM policy_snapshots WHERE role_id = ?1
              ORDER BY role_version DESC LIMIT 1",
            [role_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(version, text)| {
        let value: Value = serde_json::from_str(&text).ok()?;
        Some((version, parse(&value).ok()?.document))
    }))
}

/// One specific version of a role's document: what a task bound to that version sees.
pub(crate) fn at_version(tx: &Transaction<'_>, role_id: &str, version: i64) -> rusqlite::Result<Option<PolicyDocument>> {
    let text: Option<String> = tx
        .query_row(
            "SELECT document_json FROM policy_snapshots WHERE role_id = ?1 AND role_version = ?2",
            params![role_id, version],
            |r| r.get(0),
        )
        .optional()?;
    Ok(text.and_then(|text| parse(&serde_json::from_str::<Value>(&text).ok()?).ok().map(|p| p.document)))
}

impl PolicyDocument {
    /// The part of a document that restricts what may happen (who may be delegated to and messaged,
    /// limits), without the part that only chooses defaults (notification, wake, routing, ...).
    pub(crate) fn constraints_only(&self) -> Self {
        Self { defaults: BTreeMap::new(), ..self.clone() }
    }
}
