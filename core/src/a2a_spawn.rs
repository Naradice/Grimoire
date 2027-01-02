//! What the plugin's thread tools need of Core once Core runs the threads:
//!
//! * `start_thread`: a child thread is a task delegated to an agent made for that thread. Core
//!   starts its run; a surface only watches it.
//! * The role note's limits (`spawn:` max, `spawn_budget`, `spawn_max_usage`), enforced here for
//!   every way of delegating.
//! * What a surface needs to draw a run Core began, and the end of a turn that nobody reported.
//! * The words a thread needs when its provider session is gone.

use crate::a2a::authz::{self, Caller};
use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, ApplyStatus, Ctx, Mechanism, NewTask};
use crate::a2a::model::{Message, Part, Role, TaskState};
use crate::a2a::resolver;
use crate::events::DurableEvent;
use crate::plan_limits::{Short, Verdict};
use crate::project_launch::ProjectInput;
use crate::provider::McpServer;
use crate::runs::Runs;
use crate::thread_execution::Execution;
use crate::{AppState, a2a_service};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};

/// Messages given back to a session that has lost its own, as the plugin's replay does.
const HISTORY_WINDOW: usize = 12;
const KEPT_CHARS: usize = 4_000;

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS a2a_spawned (
            task_id TEXT PRIMARY KEY NOT NULL,
            display TEXT
         );
         CREATE TABLE IF NOT EXISTS a2a_runs (
            run_id TEXT PRIMARY KEY NOT NULL,
            display TEXT NOT NULL,
            owns_completion INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS a2a_resumed (
            run_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            operation_id TEXT NOT NULL,
            PRIMARY KEY (run_id, task_id)
         );
         CREATE TABLE IF NOT EXISTS a2a_follows (
            task_id TEXT PRIMARY KEY NOT NULL,
            first_task TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS a2a_choice (
            task_id TEXT PRIMARY KEY NOT NULL,
            provider TEXT NOT NULL,
            model_id TEXT,
            model TEXT,
            reasoning TEXT
         );
         CREATE TABLE IF NOT EXISTS a2a_background (
            task_id TEXT PRIMARY KEY NOT NULL,
            operation_id TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS thread_said (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            run_id TEXT UNIQUE NOT NULL,
            thread_id TEXT NOT NULL,
            said TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS a2a_shadow (
            task_id TEXT PRIMARY KEY NOT NULL,
            child_thread TEXT NOT NULL,
            legacy_notified INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS a2a_blocked (
            task_id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL,
            reason TEXT NOT NULL
         );",
    )?;
    let found: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('a2a_runs') WHERE name = 'external_json')",
        [],
        |r| r.get(0),
    )?;
    if !found {
        tx.execute("ALTER TABLE a2a_runs ADD COLUMN external_json TEXT", [])?;
    }
    Ok(())
}

fn clip(text: &str, max: usize) -> String {
    let mut clipped: String = text.chars().take(max).collect();
    if clipped.len() < text.len() {
        clipped.push('…');
    }
    clipped
}

fn exec<T>(runs: &Runs, call: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>) -> rusqlite::Result<T> {
    runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((call(tx)?, Vec::<DurableEvent>::new())))
}

// ---- Limits -------------------------------------------------------------------------------

/// A refusal in the agent's words.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

fn refusal(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal { code, message: message.into() }
}

/// Said when work is asked for, not only when it would start: a task nothing can run is not made.
pub(crate) fn full_access_refusal() -> Refusal {
    refusal(
        "not-allowed",
        "Core does not run managed work without approvals here. Tell the person: they can switch this \
         chat to Safe, or allow it in Grimoire's settings (Advanced).",
    )
}

/// Said to new work where this Core runs no scheduler: a task nothing will ever start is not made.
pub(crate) fn scheduler_refusal(state: &AppState) -> Option<Refusal> {
    (!state.scheduler).then(|| {
        refusal(
            "unavailable",
            "Nothing was started: Core's scheduler is off, so no thread or task would run. Do not try again. Tell \
             the person: Grimoire Core was started with GRIMOIRE_CORE_A2A=0 and has to be restarted without it.",
        )
    })
}

fn budget_key(agent: &str) -> String {
    format!("a2a_spawned_since_human:{agent}")
}

/// How many threads this agent has started since a person last wrote to it.
fn started_since_human(tx: &Transaction<'_>, agent: &str) -> rusqlite::Result<i64> {
    let kept: Option<String> = tx
        .query_row("SELECT value FROM grimoire_tool_settings WHERE name = ?1", [budget_key(agent)], |r| r.get(0))
        .optional()?;
    Ok(kept.and_then(|n| n.parse().ok()).unwrap_or(0))
}

/// The limits a role note puts on its thread, checked for one more task for `role`.
///
/// `usage_checked` is whether whoever asks has looked at the provider's plan usage. Core cannot: it
/// keeps the provider's own words and leaves reading them to the plugin. A role that caps usage is
/// therefore served only where the plugin asks, and is refused otherwise rather than ignored.
pub(crate) fn admit(runs: &Runs, agent: &str, role: &str, usage_checked: bool) -> rusqlite::Result<Result<(), Refusal>> {
    exec(runs, |tx| admit_in(tx, agent, role, usage_checked))
}

/// The same, inside the transaction that creates the task, so delegations asked at once cannot pass it together.
pub(crate) fn admit_in(
    tx: &Transaction<'_>, agent: &str, role: &str, usage_checked: bool,
) -> rusqlite::Result<Result<(), Refusal>> {
    let policy = resolver::policy_for(tx, Some(agent))?;
    if !policy.may_delegate_to(role) {
        return Ok(Err(refusal("not-allowed", "This thread's role does not allow that role.")));
    }
    if let Some(max) = policy.delegation_max(role) {
        let working: i64 = tx.query_row(
            &format!("SELECT COUNT(*) FROM tasks t JOIN agents a ON a.id = t.assignee_agent
              WHERE t.requester_agent = ?1 AND a.role_id = ?2
                AND (t.state = 'TASK_STATE_SUBMITTED' OR {})", crate::a2a::approval::BUSY),
            [agent, role],
            |r| r.get(0),
        )?;
        if working >= max {
            return Ok(Err(refusal(
                "limit",
                format!("{working} thread(s) with this role are already working (at most {max}). Start it after one finishes."),
            )));
        }
    }
    if let Some(max) = policy.limit("max_parallel_tasks") {
        let open: i64 = tx.query_row(
            "SELECT COUNT(*) FROM tasks WHERE requester_agent = ?1 AND state NOT IN
                ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
            [agent],
            |r| r.get(0),
        )?;
        if open >= max {
            return Ok(Err(refusal("limit", format!("{open} task(s) you asked for are still open (at most {max}). Wait for one to end."))));
        }
    }
    if let Some(budget) = policy.limit("spawn_budget")
        && budget > 0
        && started_since_human(tx, agent)? >= budget
    {
        let started = started_since_human(tx, agent)?;
        return Ok(Err(refusal(
            "budget",
            format!("{started} thread(s) have been started since the person last wrote to this thread (at most {budget}). Stop starting threads and tell the person where things stand."),
        )));
    }
    if !usage_checked && policy.limit("max_usage").is_some_and(|max| max > 0) {
        return Ok(Err(refusal(
            "usage",
            "This role caps plan usage, which only Grimoire can read. Use start_thread while Obsidian is open.",
        )));
    }
    Ok(Ok(()))
}

/// Whether the provider's plan has room for new work. A refusal in the agent's words, or what
/// to warn the agent of, where it is started all the same.
pub(crate) fn plan_gate(state: &AppState, provider: &str, model: Option<&str>) -> Result<Option<String>, Refusal> {
    match state.usage.gate(provider, model) {
        Verdict::Clear => Ok(None),
        Verdict::Warn(short) => {
            let until = match short {
                Short::Below(_) => "until the plan resets",
                Short::Unknown(_) => "until the plan can be read",
            };
            let what = short.what();
            eprintln!("Plan warning: {what}.");
            Ok(Some(format!("Plan warning: {what}. The work was started all the same; tell the person, \
                and prefer another provider {until}.")))
        }
        Verdict::Refuse(short) => {
            let (heading, instead) = match short {
                Short::Below(_) => ("Over budget", "wait for the reset"),
                Short::Unknown(_) => ("Plan not readable", "ask again once the plan can be read"),
            };
            Err(refusal(
                "usage",
                format!("{heading}: {}. Nothing new was started; running work goes on. Do not ask for the \
                    same again at once: name another provider, or {instead}.", short.what()),
            ))
        }
    }
}

pub(crate) fn record_refusal(runs: &Runs, agent: &str, refused: &Refusal) -> rusqlite::Result<()> {
    exec(runs, |tx| {
        tx.execute(
            "INSERT INTO a2a_refusals (agent_id, code, message, at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![agent, refused.code, refused.message, crate::a2a::endpoint::now_ms()],
        )
        .map(drop)
    })
}

pub(crate) fn count_start(tx: &Transaction<'_>, agent: &str) -> rusqlite::Result<()> {
    let next = started_since_human(tx, agent)? + 1;
    tx.execute(
        "INSERT INTO grimoire_tool_settings (name, value) VALUES (?1, ?2) ON CONFLICT (name) DO UPDATE SET value = ?2",
        params![budget_key(agent), next.to_string()],
    )
    .map(drop)
}

/// What an agent is told where the tree it works in does not let it delegate.
pub(crate) fn lineage_refusal(error: &manager::A2aError) -> Option<Refusal> {
    let manager::A2aError::Invalid(why) = error else { return None };
    Some(match *why {
        "delegation_depth" => refusal("limit", "Delegation is already as deep as it may go. Do this yourself, or report back."),
        "delegation_cycle" => refusal("not-allowed", "That agent or role is already further up this delegation. Send it a message instead."),
        "ambiguous_task" => refusal("unavailable", "Core cannot tell which of your tasks this is part of. Delegate from a turn about one task."),
        "root_budget" => refusal("budget", "This work has used up its budget of tasks and retries. Finish with what you have and report."),
        "group_sealed" => refusal("not-allowed", "That group is sealed. Use a new groupId."),
        "dependency_ended" => refusal("unavailable", "A task this one depends on did not complete."),
        "dependency_cycle" => refusal("not-allowed", "A task cannot wait for itself or for the work it is part of."),
        _ => return None,
    })
}

/// A person wrote to the thread: what it has started so far no longer counts.
pub(crate) fn person_wrote(runs: &Runs, thread: &str) -> rusqlite::Result<()> {
    match runs.thread_agent(thread)? {
        Some(agent) => runs.keep_setting(&budget_key(&agent), "0"),
        None => Ok(()),
    }
}

// ---- Starting a child thread --------------------------------------------------------------

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LaunchRequest {
    pub(crate) provider_id: String,
    pub(crate) permission_mode: String,
    pub(crate) model: Option<String>,
    pub(crate) reasoning: Option<String>,
    pub(crate) auto_compact_tokens: Option<u64>,
    pub(crate) project: Option<ProjectInput>,
    #[serde(default)]
    pub(crate) mcp_servers: Vec<McpServer>,
}

impl LaunchRequest {
    /// Settings as a thread keeps them, or nothing where they name what Core cannot run.
    pub(crate) fn execution(self, state: &AppState) -> Option<Execution> {
        let known = state.providers.get_adapter(&self.provider_id).is_some();
        let mode = ["read_only", "approval_required", "full_access", "plan"].contains(&self.permission_mode.as_str());
        let plain = |text: &str| !text.is_empty() && text.len() <= 200 && !text.starts_with('-') && !text.chars().any(char::is_control);
        let settings = self.model.as_deref().is_none_or(plain) && self.reasoning.as_deref().is_none_or(plain);
        // A work place reaches a thread through an attempt only: never published for a role, nor
        // given to a thread an agent starts.
        let outside = self.project.as_ref().is_some_and(|project| {
            std::iter::once(&project.working_folder)
                .chain(&project.additional_folders)
                .any(|folder| crate::work_places::is_place_folder(folder))
        });
        (known && mode && settings && !outside).then_some(Execution {
            provider_id: self.provider_id,
            permission_mode: self.permission_mode,
            model: self.model,
            reasoning: self.reasoning,
            auto_compact_tokens: self.auto_compact_tokens,
            profile_id: None,
            memory_refs: Vec::new(),
            project: self.project,
            mcp_servers: self.mcp_servers,
        })
    }
}

/// The key under which a role's own launch settings are kept, beside the threads'.
pub(crate) fn role_execution_key(role: &str) -> String {
    format!("role:{role}")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SpawnRequest {
    operation_id: String,
    parent_thread_id: String,
    child_thread_id: String,
    child_role_id: String,
    child_name: String,
    text: String,
    /// The first message as the asking agent wrote it, without what was appended for the child.
    display: Option<String>,
    execution: LaunchRequest,
}

fn id_like(text: &str) -> bool {
    !text.is_empty() && text.len() <= 128 && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}

/// `start_thread`, with Core as the one that runs it. The same operation asked twice is one task.
pub(crate) fn spawn(state: &AppState, request: SpawnRequest) -> rusqlite::Result<Result<Value, Refusal>> {
    let runs = &state.runs;
    let unavailable = |message: &str| Ok(Err(refusal("unavailable", message)));
    let text = request.text.trim().to_owned();
    if text.is_empty() || text.len() > 16_000 || text.contains(&state.token) {
        return unavailable("The first message is empty or too long.");
    }
    if !id_like(&request.operation_id) || !id_like(&request.child_thread_id) || !id_like(&request.child_role_id) {
        return unavailable("The request names an id Core does not accept.");
    }
    let settings = a2a_service::managed(runs)?;
    if !settings.enabled {
        return Ok(Err(refusal("managed-off", "Managed tasks are off.")));
    }
    let Some(parent) = runs.thread_agent(&request.parent_thread_id)? else {
        return unavailable("The calling thread is not registered with Core.");
    };
    if exec(runs, |tx| crate::attempts::thread_in_attempt(tx, &request.parent_thread_id))? {
        return Ok(Err(refusal("not-allowed", "A step of a plan does not delegate. Do it yourself, or report it blocked.")));
    }
    if exec(runs, |tx| Ok(crate::ceiling::of(tx, &request.parent_thread_id)?.is_some()))? {
        return Ok(Err(refusal("not-allowed", crate::ceiling::NO_DELEGATION)));
    }
    let task_id = stable_id("task", &[&parent, &request.operation_id]);
    let answer = |child: &str| json!({ "taskId": task_id, "threadId": request.child_thread_id, "agentId": child });
    if exec(runs, |tx| Ok(manager::get_task(tx, &task_id, Some(0), false).is_ok()))? {
        let child = runs.thread_agent(&request.child_thread_id)?.unwrap_or_default();
        return Ok(Ok(answer(&child)));
    }
    if let Some(refused) = scheduler_refusal(state) {
        record_refusal(runs, &parent, &refused)?;
        return Ok(Err(refused));
    }
    if let Err(refused) = admit(runs, &parent, &request.child_role_id, true)? {
        record_refusal(runs, &parent, &refused)?;
        return Ok(Err(refused));
    }
    if request.execution.permission_mode == "full_access" && !settings.allow_full_access
        && !crate::a2a_serve::secretary::running_exempt(state, &request.parent_thread_id)?
    {
        return Ok(Err(full_access_refusal()));
    }
    let Some(execution) = request.execution.execution(state) else {
        return unavailable("Core cannot run a thread with these settings.");
    };
    state.usage.refresh_for_gate();
    let warning = match plan_gate(state, &execution.provider_id, execution.model.as_deref()) {
        Ok(warning) => warning,
        Err(refused) => {
            record_refusal(runs, &parent, &refused)?;
            return Ok(Err(refused));
        }
    };
    let project: Option<String> = exec(runs, |tx| {
        tx.query_row("SELECT project_id FROM agents WHERE id = ?1", [&parent], |r| r.get(0)).optional()
    })?;
    let Some(project) = project else { return unavailable("The calling thread has no project.") };

    // One agent per child thread: a follow-up goes to the agent that did the work.
    let child = match runs.thread_agent(&request.child_thread_id)? {
        Some(child) => child,
        None => {
            let child = stable_id("agent", &[&request.child_thread_id]);
            let created = runs.create_agent(crate::agents::CreateAgentInput {
                id: Some(child.clone()),
                name: clip(&request.child_name, 100),
                project_id: project.clone(),
                role_id: Some(request.child_role_id.clone()),
                profile_id: None,
                memory_refs: Vec::new(),
                status: "active".to_owned(),
            });
            let exists = exec(runs, |tx| {
                tx.query_row("SELECT EXISTS (SELECT 1 FROM agents WHERE id = ?1)", [&child], |r| r.get::<_, bool>(0))
            })?;
            if created.is_err() && !exists {
                return unavailable("The child's agent could not be registered.");
            }
            // The thread may be there already, from an earlier turn of the plugin's.
            let _ = runs.create_thread_with_options(
                Some(&request.child_thread_id), None, None, None, Some(&project), Some(&child),
            );
            if runs.bind_thread_agent(&request.child_thread_id, &child).is_err() {
                return unavailable("The child's thread could not be registered.");
            }
            child
        }
    };
    state.launch_secrets.remember(runs, &request.child_thread_id, &execution)?;

    let message = Message {
        message_id: request.operation_id.clone(),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts: vec![Part::text(&text)],
        metadata: Some(json!({ "grimoire.intent": "instruction" })),
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    };
    let caller = Caller::agent(parent.clone());
    let mut limited = None;
    let made = runs.with_transaction(|tx| {
        if crate::ceiling::of(tx, &request.parent_thread_id)?.is_some() {
            limited = Some(refusal("not-allowed", crate::ceiling::NO_DELEGATION));
            return Err(manager::A2aError::Denied);
        }
        if let Err(refused) = admit_in(tx, &parent, &request.child_role_id, true)? {
            limited = Some(refused);
            return Err(manager::A2aError::Denied);
        }
        let mut new = NewTask::new(Mechanism::Managed);
        new.requester_agent = Some(parent.clone());
        new.requester_thread = Some(request.parent_thread_id.clone());
        new.assignee_agent = Some(child.clone());
        new.serving_thread = Some(request.child_thread_id.clone());
        authz::authorize_create(tx, &caller, &mut new, None)?;
        new.task_id = Some(task_id.clone());
        new.message = Some(message);
        let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
        manager::create_task(tx, &mut ctx, new)?;
        tx.execute(
            "INSERT OR IGNORE INTO a2a_spawned (task_id, display) VALUES (?1, ?2)",
            params![task_id, request.display.as_deref().map(|d| clip(d, 16_000))],
        )?;
        count_start(tx, &parent)?;
        Ok::<_, manager::A2aError>(((), ctx.feed))
    });
    if let Err(error) = made {
        let refused = limited
            .or_else(|| lineage_refusal(&error))
            .unwrap_or_else(|| refusal("unavailable", "Core did not accept the task."));
        record_refusal(runs, &parent, &refused)?;
        return Ok(Err(refused));
    }
    let mut started = answer(&child);
    if let Some(warning) = warning {
        started["warning"] = json!(warning);
    }
    Ok(Ok(started))
}

/// What a started thread's first run is shown as.
pub(crate) fn spawned_display(runs: &Runs, task: &str) -> rusqlite::Result<Option<String>> {
    exec(runs, |tx| {
        let found: Option<Option<String>> =
            tx.query_row("SELECT display FROM a2a_spawned WHERE task_id = ?1", [task], |r| r.get(0)).optional()?;
        Ok(found.flatten())
    })
}

/// A started thread's turn ending is its answer, as a child thread's last words were: where the
/// agent did not report, the run's outcome is the task's. Returns whether it decided anything.
pub(crate) fn finish_spawned(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str, dispatch_id: &str, run_status: &str,
) -> rusqlite::Result<bool> {
    let spawned: bool = tx.query_row("SELECT EXISTS (SELECT 1 FROM a2a_spawned WHERE task_id = ?1)", [task_id], |r| r.get(0))?;
    let spawned = spawned || crate::attempts::is_attempt(tx, task_id)?;
    let waiting: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_waits WHERE task_id = ?1 AND status = 'active')", [task_id], |r| r.get(0),
    )?;
    if !spawned || waiting {
        return Ok(false);
    }
    // The dispatched turn, or the last turn its background work woke after it.
    let said: Option<String> = tx
        .query_row(
            "SELECT CASE WHEN r.status = 'completed' THEN r.output_text ELSE r.error_message END
               FROM workflow_operations o
               JOIN runs d ON d.id = o.subject_id
               JOIN runs r ON r.thread_id = d.thread_id AND r.rowid >= d.rowid
               LEFT JOIN run_snapshots s ON s.run_id = r.id
              WHERE o.operation_id = ?1 AND o.action = 'start_run'
                AND (r.id = d.id OR s.spawn_source = 'background_task')
              ORDER BY r.rowid DESC LIMIT 1",
            [dispatch_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let to = match run_status {
        "completed" => TaskState::Completed,
        "cancelled" => TaskState::Canceled,
        _ => TaskState::Failed,
    };
    let message = said.filter(|text| !text.trim().is_empty()).map(|text| Message {
        message_id: format!("result-{dispatch_id}"),
        context_id: None,
        task_id: Some(task_id.to_owned()),
        role: Role::Agent,
        parts: vec![Part::text(&clip(&text, KEPT_CHARS))],
        metadata: None,
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    });
    let applied = manager::apply_status(
        tx,
        ctx,
        ApplyStatus {
            task_id,
            to,
            message,
            source: "scheduler",
            event_id: Some(format!("run-ended:{dispatch_id}")),
            failure_reason: (to == TaskState::Failed).then_some("run_failed"),
        },
    );
    Ok(applied.is_ok())
}

// ---- What a surface draws, and what a lost session is told ---------------------------------

/// What somebody said to start a run, kept for the threads Core runs: enough to give a new provider
/// session the recent conversation, and no more than the window of it.
pub(crate) fn keep_said(runs: &Runs, run_id: &str, thread: &str, said: &str) -> rusqlite::Result<()> {
    exec(runs, |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO thread_said (run_id, thread_id, said) VALUES (?1, ?2, ?3)",
            params![run_id, thread, clip(said, KEPT_CHARS)],
        )?;
        tx.execute(
            "DELETE FROM thread_said WHERE thread_id = ?1 AND id NOT IN
                (SELECT id FROM thread_said WHERE thread_id = ?1 ORDER BY id DESC LIMIT ?2)",
            params![thread, HISTORY_WINDOW as i64],
        )?;
        Ok(())
    })
}

/// The thread's recent exchanges, oldest first, in the form the plugin's own replay has.
pub(crate) fn recent_exchanges(runs: &Runs, thread: &str) -> rusqlite::Result<Option<String>> {
    let rows: Vec<(String, Option<String>)> = exec(runs, |tx| {
        tx.prepare(
            "SELECT s.said, r.output_text FROM thread_said s JOIN runs r ON r.id = s.run_id
              WHERE s.thread_id = ?1 ORDER BY s.id DESC LIMIT ?2",
        )?
        .query_map(params![thread, (HISTORY_WINDOW / 2) as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
    })?;
    let text: Vec<String> = rows
        .into_iter()
        .rev()
        .map(|(said, answer)| match answer.filter(|a| !a.trim().is_empty()) {
            Some(answer) => format!("User: {said}\n\nAssistant: {}", clip(answer.trim(), KEPT_CHARS)),
            None => format!("User: {said}"),
        })
        .collect();
    Ok((!text.is_empty()).then(|| text.join("\n\n")))
}

pub(crate) fn record_run(
    runs: &Runs, run_id: &str, display: &str, owns_completion: bool, external: Option<&str>,
) -> rusqlite::Result<()> {
    exec(runs, |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO a2a_runs (run_id, display, owns_completion, external_json) VALUES (?1, ?2, ?3, ?4)",
            params![run_id, display, owns_completion, external],
        )
        .map(drop)
    })
}

pub(crate) fn set_blocked(runs: &Runs, task: &str, thread: &str, reason: Option<&str>) -> rusqlite::Result<()> {
    exec(runs, |tx| {
        match reason {
            Some(reason) => tx.execute(
                "INSERT INTO a2a_blocked (task_id, thread_id, reason) VALUES (?1, ?2, ?3)
                 ON CONFLICT (task_id) DO UPDATE SET thread_id = ?2, reason = ?3",
                [task, thread, reason],
            )?,
            None => tx.execute("DELETE FROM a2a_blocked WHERE task_id = ?1", [task])?,
        };
        Ok(())
    })
}

/// Tasks that cannot start until a person does something, while they are still open.
pub(crate) fn blocked(runs: &Runs) -> rusqlite::Result<Vec<Value>> {
    exec(runs, |tx| {
        tx.prepare(
            "SELECT b.task_id, b.thread_id, b.reason FROM a2a_blocked b JOIN tasks t ON t.task_id = b.task_id
              WHERE t.state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
        )?
        .query_map([], |r| {
            Ok(json!({ "taskId": r.get::<_, String>(0)?, "threadId": r.get::<_, String>(1)?, "reason": r.get::<_, String>(2)? }))
        })?
        .collect()
    })
}

// ---- Shadow -------------------------------------------------------------------------------

/// What the plugin's own path just did, so that what the managed one would have done can be set
/// beside it. Nothing here runs or tells anybody anything: a shadow task's decisions are recorded as
/// decisions only.
#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum ShadowEvent {
    #[serde(rename_all = "camelCase")]
    Started { operation_id: String, parent_thread_id: String, child_thread_id: String },
    #[serde(rename_all = "camelCase")]
    Ended { child_thread_id: String, ok: bool },
    /// The plugin told the parent.
    #[serde(rename_all = "camelCase")]
    Notified { child_thread_id: String },
}

pub(crate) fn shadow(runs: &Runs, event: &ShadowEvent) -> rusqlite::Result<bool> {
    let latest = |tx: &Transaction<'_>, child: &str| -> rusqlite::Result<Option<String>> {
        tx.query_row(
            "SELECT task_id FROM a2a_shadow WHERE child_thread = ?1 ORDER BY rowid DESC LIMIT 1",
            [child],
            |r| r.get(0),
        )
        .optional()
    };
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &crate::a2a::decider::PolicyDecider);
        let done = match event {
            ShadowEvent::Started { operation_id, parent_thread_id, child_thread_id } => {
                let parent: Option<String> = tx
                    .query_row("SELECT agent_id FROM threads WHERE id = ?1", [parent_thread_id], |r| r.get(0))
                    .optional()?
                    .flatten();
                let task_id = stable_id("shadow", &[parent_thread_id, operation_id]);
                if manager::get_task(tx, &task_id, Some(0), false).is_ok() {
                    false
                } else {
                    let mut new = NewTask::new(Mechanism::Shadow);
                    new.task_id = Some(task_id.clone());
                    new.requester_agent = parent;
                    new.requester_thread = Some(parent_thread_id.clone());
                    manager::create_task(tx, &mut ctx, new).map_err(|_| rusqlite::Error::InvalidQuery)?;
                    tx.execute("INSERT INTO a2a_shadow (task_id, child_thread) VALUES (?1, ?2)", [&task_id, child_thread_id])?;
                    true
                }
            }
            ShadowEvent::Ended { child_thread_id, ok } => match latest(tx, child_thread_id)? {
                Some(task_id) => {
                    let to = if *ok { TaskState::Completed } else { TaskState::Failed };
                    for state in [TaskState::Working, to] {
                        manager::apply_status(tx, &mut ctx, ApplyStatus {
                            task_id: &task_id, to: state, message: None, source: "shadow",
                            event_id: None, failure_reason: (state == TaskState::Failed).then_some("run_failed"),
                        })
                        .map_err(|_| rusqlite::Error::InvalidQuery)?;
                    }
                    true
                }
                None => false,
            },
            ShadowEvent::Notified { child_thread_id } => match latest(tx, child_thread_id)? {
                Some(task_id) => tx.execute(
                    "UPDATE a2a_shadow SET legacy_notified = legacy_notified + 1 WHERE task_id = ?1", [&task_id],
                )? > 0,
                None => false,
            },
        };
        Ok::<_, rusqlite::Error>((done, ctx.feed))
    })
}

/// Per started thread: how often the managed path would have woken the parent, against how often the
/// plugin told it.
pub(crate) fn shadow_report(runs: &Runs) -> rusqlite::Result<Value> {
    let rows: Vec<(String, String, String, i64, i64)> = exec(runs, |tx| {
        tx.prepare(
            "SELECT s.task_id, s.child_thread, t.state, s.legacy_notified,
                    (SELECT COUNT(*) FROM scheduler_actions a
                      WHERE a.task_id = s.task_id AND a.status = 'shadow' AND a.kind = 'Wake')
               FROM a2a_shadow s JOIN tasks t ON t.task_id = s.task_id ORDER BY s.rowid",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect()
    })?;
    let differing = rows.iter().filter(|row| row.3 != row.4).count();
    let tasks: Vec<Value> = rows
        .iter()
        .map(|(task, child, state, legacy, managed)| {
            json!({ "taskId": task, "childThreadId": child, "state": state, "legacyNotices": legacy, "managedWakes": managed })
        })
        .collect();
    Ok(json!({ "compared": tasks.len(), "differing": differing, "tasks": tasks }))
}

#[cfg(test)]
mod external_column_tests {
    #[test]
    fn a_database_made_before_reports_gets_the_column_and_keeps_its_runs() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE a2a_runs (run_id TEXT PRIMARY KEY NOT NULL, display TEXT NOT NULL, owns_completion INTEGER NOT NULL);
             INSERT INTO a2a_runs VALUES ('old', 'words', 0);",
        )
        .unwrap();
        for _ in 0..2 {
            let tx = db.transaction().unwrap();
            super::initialize(&tx).unwrap();
            tx.commit().unwrap();
        }
        let kept: (String, Option<String>) = db
            .query_row("SELECT display, external_json FROM a2a_runs WHERE run_id = 'old'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(kept, ("words".to_owned(), None));
    }
}
