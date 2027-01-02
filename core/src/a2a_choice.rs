//! The provider, model and reasoning a delegation may name, as `start_thread` may.
//!
//! Core knows no provider's model list or the permission mode the person set for it, so the plugin
//! publishes both with the role: what may be named, and how a thread on each provider is run. An
//! agent picks among those and cannot say anything about how it is run.

use rusqlite::{OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::a2a_spawn::{self, LaunchRequest};
use crate::events::DurableEvent;
use crate::thread_execution::Execution;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Published {
    /// The name the agent gives, which is the plugin's.
    provider: String,
    execution: LaunchRequest,
    models: Vec<Model>,
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Model {
    /// The id the agent gives.
    id: String,
    /// The id the CLI takes.
    model: String,
    /// Another id the model is listed under.
    #[serde(default)]
    alias: Option<String>,
    #[serde(default)]
    reasoning: Vec<String>,
    /// The one a thread on this provider starts with where none is named.
    #[serde(default)]
    usual: bool,
}

#[derive(Deserialize, Serialize)]
struct Offered {
    provider: String,
    provider_id: String,
    models: Vec<Model>,
}

/// What an agent asked for.
#[derive(Default, Clone)]
pub(crate) struct Asked {
    pub(crate) provider: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
}

impl Asked {
    pub(crate) fn any(&self) -> bool {
        self.provider.is_some() || self.model.is_some() || self.reasoning.is_some()
    }
}

/// What a task was given, checked against what the plugin published.
pub(crate) struct Picked {
    pub(crate) provider: String,
    /// The provider as Core names it.
    pub(crate) provider_id: String,
    /// The model as the agent named it, for the surface that shows the task.
    model_id: Option<String>,
    pub(crate) model: Option<String>,
    reasoning: Option<String>,
    pub(crate) permission_mode: String,
}

fn offered_key(role: &str) -> String {
    format!("role_choices:{role}")
}

fn execution_key(role: &str, provider: &str) -> String {
    format!("{}@{provider}", a2a_spawn::role_execution_key(role))
}

pub(crate) fn publish(state: &AppState, role: &str, published: Vec<Published>) -> rusqlite::Result<bool> {
    let mut offered = Vec::new();
    for one in published {
        let Some(execution) = one.execution.execution(state) else { return Ok(false) };
        offered.push(Offered { provider: one.provider, provider_id: execution.provider_id.clone(), models: one.models });
        let name = &offered[offered.len() - 1].provider;
        state.launch_secrets.remember(&state.runs, &execution_key(role, name), &execution)?;
    }
    let kept = serde_json::to_string(&offered).map_err(|_| rusqlite::Error::InvalidQuery)?;
    state.runs.keep_setting(&offered_key(role), &kept)?;
    Ok(true)
}

/// What may be named for a task of `role`, by the names it is asked for with.
pub(crate) fn offered(runs: &crate::runs::Runs, role: &str) -> rusqlite::Result<Vec<serde_json::Value>> {
    let kept: Vec<Offered> =
        runs.setting(&offered_key(role))?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
    Ok(kept
        .into_iter()
        .map(|one| {
            let models: Vec<_> =
                one.models.into_iter().map(|m| serde_json::json!({ "id": m.id, "reasoning": m.reasoning, "usual": m.usual })).collect();
            serde_json::json!({ "provider": one.provider, "models": models })
        })
        .collect())
}

/// The choice an agent asked for a task of `role`, or why it cannot be had.
pub(crate) fn pick(state: &AppState, role: Option<&str>, asked: &Asked) -> rusqlite::Result<Result<Picked, String>> {
    let Some(role) = role else { return Ok(Err("That agent has no role, so nothing can be chosen for it.".to_owned())) };
    let offered: Vec<Offered> = state
        .runs
        .setting(&offered_key(role))?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let names = offered.iter().map(|o| o.provider.as_str()).collect::<Vec<_>>().join(", ");
    let found = match &asked.provider {
        Some(name) => offered.iter().find(|o| &o.provider == name),
        // Where none is named: the provider a task of this role runs on anyway.
        None => {
            let usual = match state.launch_secrets.recall(&state.runs, &a2a_spawn::role_execution_key(role))? {
                Some(Ok(execution)) => Some(execution.provider_id),
                _ => None,
            };
            offered.iter().find(|o| Some(&o.provider_id) == usual.as_ref())
        }
    };
    let Some(found) = found else {
        return Ok(Err(if names.is_empty() {
            "No provider can be chosen for this role. Leave provider, model and reasoning out.".to_owned()
        } else {
            format!("That provider cannot be chosen. Choose one of: {names}.")
        }));
    };
    let model = match &asked.model {
        Some(id) => match found.models.iter().find(|m| &m.id == id || m.alias.as_ref() == Some(id)) {
            Some(model) => Some(model),
            None => {
                let ids = found.models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(", ");
                return Ok(Err(format!("Provider {} has no model \"{id}\". Its models: {ids}.", found.provider)));
            }
        },
        None => found.models.iter().find(|m| m.usual),
    };
    if let Some(level) = &asked.reasoning
        && !model.is_some_and(|m| m.reasoning.contains(level))
    {
        let levels = model.map(|m| m.reasoning.join(", ")).unwrap_or_default();
        return Ok(Err(if levels.is_empty() {
            "That model takes no reasoning level.".to_owned()
        } else {
            format!("That model has no reasoning level \"{level}\". Its levels: {levels}.")
        }));
    }
    let permission_mode = match state.launch_secrets.recall(&state.runs, &execution_key(role, &found.provider))? {
        Some(Ok(execution)) => execution.permission_mode,
        _ => return Ok(Err("That provider's settings are not available. Try again after writing in this chat.".to_owned())),
    };
    Ok(Ok(Picked {
        provider: found.provider.clone(),
        provider_id: found.provider_id.clone(),
        model_id: model.map(|m| m.id.clone()),
        model: model.map(|m| m.model.clone()),
        reasoning: asked.reasoning.clone(),
        permission_mode,
    }))
}

pub(crate) fn keep(tx: &Transaction<'_>, task: &str, picked: &Picked) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO a2a_choice (task_id, provider, model_id, model, reasoning) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![task, picked.provider, picked.model_id, picked.model, picked.reasoning],
    )
    .map(drop)
}

/// How the assignee of `task` is run, where its delegation chose.
pub(crate) fn chosen(
    state: &AppState, agent: &str, task: &str,
) -> rusqlite::Result<Option<Result<Execution, &'static str>>> {
    type Row = (String, Option<String>, Option<String>, String);
    let row: Option<Row> = state.runs.with_transaction(|tx| {
        let row = tx
            .query_row(
                "SELECT c.provider, c.model, c.reasoning, a.role_id FROM a2a_choice c
                   JOIN tasks t ON t.task_id = c.task_id AND t.assignee_agent = ?2
                   JOIN agents a ON a.id = t.assignee_agent
                  WHERE c.task_id = ?1",
                [task, agent],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        Ok::<_, rusqlite::Error>((row, Vec::<DurableEvent>::new()))
    })?;
    let Some((provider, model, reasoning, role)) = row else { return Ok(None) };
    Ok(state.launch_secrets.recall(&state.runs, &execution_key(&role, &provider))?.map(|found| {
        found.map(|kept| Execution { model: model.or(kept.model), reasoning, ..kept })
    }))
}
