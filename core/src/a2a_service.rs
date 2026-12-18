//! Phase 2: the A2A module joined to the running Core.
//!
//! * `CoreRuntime` is the real `AgentRuntime`: a wake is a provider run on the agent's thread, with
//!   the dispatch id as the run's operation id, so asking twice starts once.
//! * `InboxSink` is the real `EscalationSink`: the existing inbox.
//! * `run_worker` is the one scheduler worker. It settles finished runs, then makes a `tick`.
//!
//! No database transaction is held while a provider runs or the inbox is spoken to.

use crate::a2a::dispatch::{self, AgentRuntime, DispatchRequest, Inspection, StartOutcome};
use crate::a2a::decider::PolicyDecider;
use crate::a2a::endpoint::now_ms;
use crate::a2a::escalation::{EscalationItem, EscalationSink, SinkError};
use crate::a2a::manager::{self, ApplyStatus, Ctx, RecoveryLimits};
use crate::a2a::model::TaskState;
use crate::a2a::{resolver, scheduler};
use crate::events::DurableEvent;
use crate::profiles::{ProfileError, ResolveRunInput};
use crate::provider::ProviderRunRequest;
use crate::{AppState, inbox_tools, provider_http};
use rusqlite::{OptionalExtension, Transaction};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

const SUMMARY_CHARS: usize = 600;
const ASKED_CHARS: usize = 160;

fn clip(text: &str, max: usize) -> String {
    let mut clipped: String = text.chars().take(max).collect();
    if clipped.len() < text.len() {
        clipped.push('…');
    }
    clipped
}

fn text_of(message: &crate::a2a::model::Message) -> String {
    message.parts.iter().filter_map(|part| serde_json::to_value(part).ok()?["text"].as_str().map(str::to_owned)).collect::<Vec<_>>().join("\n")
}

/// The compact context a woken agent gets: state, a summary, what is asked of it, and references.
/// Never the child's transcript; the agent reads more with `get_task` if it needs to.
pub(crate) fn wake_context(tx: &Transaction<'_>, request: &DispatchRequest) -> rusqlite::Result<String> {
    let task = manager::read_task(tx, &request.task_id).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let brief: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind IN ('task_created', 'message') AND json_extract(payload_json, '$.message') IS NOT NULL
              ORDER BY rowid LIMIT 1",
            [&request.task_id],
            |r| r.get(0),
        )
        .optional()?;
    let brief = brief
        .and_then(|text| serde_json::from_str::<crate::a2a::model::Message>(&text).ok())
        .map(|m| text_of(&m));
    let latest = task.status_message.as_ref().map(text_of);
    let artifacts: Vec<String> = tx
        .prepare("SELECT artifact_id FROM task_artifacts WHERE task_id = ?1 ORDER BY artifact_id LIMIT 10")?
        .query_map([&request.task_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let is_assignee = task.assignee_agent.as_deref() == Some(request.agent_id.as_str());
    let why: Vec<&str> = request.reasons.iter().filter_map(|r| r["purpose"].as_str()).collect();
    let mut out = format!(
        "[Grimoire task {}] You were woken: {}.\nState: {}.\n",
        request.task_id,
        if why.is_empty() { "work".to_owned() } else { why.join(", ") },
        task.state.as_str(),
    );
    // A wake is a fresh session, so the requester is reminded of what it asked, in short; the assignee
    // needs the whole brief.
    if let Some(brief) = brief.filter(|b| !b.is_empty()) {
        if is_assignee {
            out.push_str(&format!("Task: {}\n", clip(&brief, SUMMARY_CHARS)));
        } else {
            out.push_str(&format!("You asked: {}\n", clip(&brief, ASKED_CHARS)));
        }
    }
    if let Some(latest) = latest.filter(|l| !l.is_empty()) {
        out.push_str(&format!("Latest: {}\n", clip(&latest, SUMMARY_CHARS)));
    }
    if !artifacts.is_empty() {
        out.push_str(&format!("Artifacts: {}\n", artifacts.join(", ")));
    }
    out.push_str(if is_assignee {
        "Required: do the task. Report progress and the result with report_task."
    } else {
        "Required: read what you need with get_task, then decide the next step."
    });
    Ok(out)
}

/// The thread a wake runs on: the one asked for if it is the agent's, else the agent's own, which is
/// made the first time it is needed.
fn thread_for(state: &AppState, request: &DispatchRequest, project: &str) -> Result<String, String> {
    let bound = |thread: &str| -> rusqlite::Result<bool> {
        state.runs.with_transaction(|tx| {
            let found: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ?1 AND agent_id = ?2)",
                [thread, request.agent_id.as_str()],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
        })
    };
    if let Some(thread) = &request.thread_id
        && bound(thread).map_err(|e| e.to_string())?
    {
        return Ok(thread.clone());
    }
    let own = format!("a2a-{}", request.agent_id);
    if !bound(&own).map_err(|e| e.to_string())? {
        state
            .runs
            .create_thread_with_options(Some(&own), None, None, None, Some(project), Some(&request.agent_id))
            .map_err(|_| "could not make the agent's thread".to_owned())?;
    }
    Ok(own)
}

pub(crate) struct CoreRuntime {
    pub(crate) state: Arc<AppState>,
}

impl CoreRuntime {
    /// The run of a dispatch, if one was ever created: `(run id, status)`.
    fn run_of(&self, dispatch_id: &str) -> rusqlite::Result<Option<(String, String)>> {
        self.state.runs.with_transaction(|tx| {
            let found = tx
                .query_row(
                    "SELECT r.id, r.status FROM workflow_operations o JOIN runs r ON r.id = o.subject_id
                      WHERE o.operation_id = ?1 AND o.action = 'start_run'",
                    [dispatch_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
        })
    }
}

impl AgentRuntime for CoreRuntime {
    fn start(&self, request: &DispatchRequest) -> StartOutcome {
        let state = &self.state;
        let resolved = state.runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((resolver::resolve_agent(tx, &request.agent_id)?, Vec::<DurableEvent>::new()))
        });
        let agent = match resolved {
            Ok(Some(agent)) => agent,
            Ok(None) => return StartOutcome::Rejected("the agent is not registered".to_owned()),
            Err(error) => return StartOutcome::Unavailable(error.to_string()),
        };
        let thread = match thread_for(state, request, &agent.project_id) {
            Ok(thread) => thread,
            Err(error) => return StartOutcome::Unavailable(error),
        };
        let prompt = match state.runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((wake_context(tx, request)?, Vec::new()))) {
            Ok(prompt) => prompt,
            Err(error) => return StartOutcome::Unavailable(error.to_string()),
        };
        // The agent gets its task tools through the thread's own key.
        if let Err(error) = inbox_tools::describe_a2a_thread(&state.runs, &thread, &agent.name) {
            return StartOutcome::Unavailable(error.to_string());
        }
        let mcp_servers = match state.inbox_tools.server_for(&state.runs, &thread) {
            Ok(server) => server.into_iter().collect::<Vec<_>>(),
            Err(error) => return StartOutcome::Unavailable(error.to_string()),
        };
        let input = ResolveRunInput {
            thread_id: &thread,
            project_id: Some(&agent.project_id),
            agent_id: Some(&request.agent_id),
            memory_refs: &[],
            provider_id: request.provider_id.as_deref(),
            role_id: None,
            profile_id: None,
            permission_mode: None,
            resume_session_id: None,
            spawn_source: Some("a2a"),
        };
        let admit = |tx: &Transaction<'_>| dispatch::admission(tx, &request.dispatch_id, &thread);
        match state.runs.create_provider_run_admitted(&state.providers, &request.dispatch_id, &input, "a2a", &admit) {
            Ok((false, existing, _)) => StartOutcome::Started { runtime_ref: existing.run.id },
            Ok((true, created, Some(resolved))) => {
                let run_id = created.run.id.clone();
                provider_http::launch_run(
                    state,
                    resolved.adapter,
                    resolved.provider_id,
                    ProviderRunRequest {
                        run_id: run_id.clone(),
                        thread_id: thread,
                        prompt,
                        resume_session_id: None,
                        permission_mode: resolved.permission_mode,
                        mcp_servers,
                        model: None,
                        reasoning: None,
                        auto_compact_tokens: None,
                        project: None,
                        images: Vec::new(),
                    },
                );
                StartOutcome::Started { runtime_ref: run_id }
            }
            Ok((true, _, None)) => StartOutcome::Indeterminate("a run was created without an execution".to_owned()),
            // Refused before anything existed: safe to try again, and the dispatch's own state decides.
            Err(ProfileError::Conflict(code, message)) => StartOutcome::Unavailable(format!("{code}: {message}")),
            Err(ProfileError::Database) => StartOutcome::Unavailable("the run could not be recorded".to_owned()),
            Err(_) => StartOutcome::Rejected("the agent cannot be run with its current settings".to_owned()),
        }
    }

    /// The operation record and the run are written in one transaction, before any process starts, so
    /// having no record is proof that nothing was started: the only case `NotFound` is answered.
    fn inspect(&self, dispatch_id: &str) -> Inspection {
        match self.run_of(dispatch_id) {
            Ok(None) => Inspection::NotFound,
            Ok(Some((run, status))) => match status.as_str() {
                "queued" | "running" => Inspection::Running { runtime_ref: run },
                "completed" => Inspection::Finished { runtime_ref: run, ok: true },
                _ => Inspection::Finished { runtime_ref: run, ok: false },
            },
            Err(_) => Inspection::Unknown,
        }
    }

    fn cancel(&self, dispatch_id: &str) {
        if let Ok(Some((run, status))) = self.run_of(dispatch_id)
            && (status == "queued" || status == "running")
        {
            let _ = provider_http::stop_run(&self.state, &run);
        }
    }
}

pub(crate) struct InboxSink {
    pub(crate) state: Arc<AppState>,
}

impl EscalationSink for InboxSink {
    /// Idempotent by the escalation id: `register_notice` keeps one item per thread and operation.
    fn deliver(&self, item: &EscalationItem) -> Result<(), SinkError> {
        let thread = self
            .state
            .runs
            .with_transaction(|tx| {
                let thread: Option<String> = tx
                    .query_row(
                        "SELECT COALESCE(requester_thread, serving_thread) FROM tasks WHERE task_id = ?1",
                        [&item.task_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .flatten();
                Ok::<_, rusqlite::Error>((thread.unwrap_or_else(|| "a2a".to_owned()), Vec::<DurableEvent>::new()))
            })
            .map_err(|e| SinkError::Transient(e.to_string()))?;
        let key = format!("grimoire:{thread}:a2a-{}", item.escalation_id);
        let target = json!({ "conversationId": thread });
        let request = json!({
            "source": { "system": "grimoire", "key": key, "displayName": "Grimoire tasks", "ref": target },
            "deliverTo": { "mode": "adapter", "adapter": "grimoire", "target": target, "idempotencyGuarantee": "guaranteed" },
            "dangerLevel": "normal",
            "type": "task",
            "title": clip(&format!("Task needs a person: {}", item.reason), 200),
            "question": format!("Task {} needs you: {}.", item.task_id, item.reason),
            "detail": clip(&item.detail.to_string(), 2000),
        });
        match inbox_tools::register_notice(&self.state, &thread, &item.escalation_id, &key, &request) {
            Ok(true) => Ok(()),
            Ok(false) => Err(SinkError::Transient("no inbox is configured".to_owned())),
            Err(error) => Err(SinkError::Transient(error.to_string())),
        }
    }
}

struct Settled {
    dispatch_id: String,
    task_id: String,
    agent_id: String,
    run_status: String,
}

/// What a run's progress means for its task, in one transaction:
/// * the assignee's run exists, so the task is `WORKING` (if the agent has not said otherwise);
/// * the run ended, so the dispatch is complete, and a task still `WORKING` with nothing it is
///   waiting for is handled by `turn_ended` (resume, then fail, within the recovery limits). A task
///   whose assignee has open delegated tasks is waiting for them, not stalled.
pub(crate) fn settle(runs: &crate::runs::Runs, now: i64, limits: &RecoveryLimits) -> rusqlite::Result<usize> {
    runs.with_transaction(|tx| {
        let rows: Vec<Settled> = tx
            .prepare(
                "SELECT d.dispatch_id, d.task_id, d.agent_id, r.status
                   FROM wake_dispatches d
                   JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                   JOIN runs r ON r.id = o.subject_id
                  WHERE d.settled_ms IS NULL AND d.status IN ('attempted', 'started', 'completed')",
            )?
            .query_map([], |r| {
                Ok(Settled { dispatch_id: r.get(0)?, task_id: r.get(1)?, agent_id: r.get(2)?, run_status: r.get(3)? })
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut ctx = Ctx::new(now, &PolicyDecider);
        let mut settled = 0;
        for row in rows {
            let finished = !matches!(row.run_status.as_str(), "queued" | "running");
            let task = manager::read_task(tx, &row.task_id).map_err(|_| rusqlite::Error::InvalidQuery)?;
            let assignee = task.assignee_agent.as_deref() == Some(row.agent_id.as_str());
            if assignee && task.state == TaskState::Submitted {
                // Refused (for example, the thread already works on another task) is not an error.
                let _ = manager::apply_status(
                    tx,
                    &mut ctx,
                    ApplyStatus {
                        task_id: &row.task_id,
                        to: TaskState::Working,
                        message: None,
                        source: "scheduler",
                        event_id: Some(format!("run-started:{}", row.dispatch_id)),
                        failure_reason: None,
                    },
                );
            }
            if !finished {
                continue;
            }
            dispatch::record_completion(tx, now, &row.dispatch_id, row.run_status == "completed")?;
            tx.execute("UPDATE wake_dispatches SET settled_ms = ?2 WHERE dispatch_id = ?1", rusqlite::params![row.dispatch_id, now])?;
            settled += 1;
            if !assignee {
                continue;
            }
            let waiting: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM tasks WHERE requester_agent = ?1 AND root_task_id = ?2 AND task_id != ?3
                    AND state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED'))",
                rusqlite::params![row.agent_id, task.root_task_id, row.task_id],
                |r| r.get(0),
            )?;
            if !waiting {
                manager::turn_ended(tx, &mut ctx, &row.task_id, limits).map_err(|_| rusqlite::Error::InvalidQuery)?;
            }
        }
        Ok::<_, rusqlite::Error>((settled, ctx.feed))
    })
}

/// One pass of the worker.
pub(crate) fn pass(state: &Arc<AppState>) -> rusqlite::Result<()> {
    let limits = RecoveryLimits::default();
    let runtime = CoreRuntime { state: state.clone() };
    let sink = InboxSink { state: state.clone() };
    let services = scheduler::Services { runtime: &runtime, sink: &sink, decider: &PolicyDecider };
    settle(&state.runs, now_ms(), &limits)?;
    scheduler::tick(&state.runs, &services, now_ms(), &limits)?;
    Ok(())
}

/// Whether there is anything a pass could do; an idle Core does no writes and no work.
fn has_work(state: &AppState) -> rusqlite::Result<bool> {
    state.runs.with_transaction(|tx| {
        let found: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM scheduler_actions WHERE status IN ('pending', 'claimed'))
                 OR EXISTS (SELECT 1 FROM wake_dispatches WHERE status IN ('created', 'attempted', 'started') OR (status = 'completed' AND settled_ms IS NULL))
                 OR EXISTS (SELECT 1 FROM escalations WHERE status IN ('pending', 'delivering'))
                 OR EXISTS (SELECT 1 FROM task_waits WHERE status = 'active')",
            [],
            |r| r.get(0),
        )?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })
}

/// The single scheduler worker. It wakes on Core's durable events (with a short pause, so a burst
/// makes one pass) and on a slow timer for deadlines and retries.
pub(crate) async fn run_worker(state: Arc<AppState>) {
    let mut stopping = state.shutdown.subscribe();
    let mut events = state.runs.subscribe();
    let mut interval = tokio::time::interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = async { let _ = stopping.wait_for(|stopping| *stopping).await; } => return,
            _ = events.recv() => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                while events.try_recv().is_ok() {}
            }
            _ = interval.tick() => {}
        }
        let worker_state = state.clone();
        let done = tokio::task::spawn_blocking(move || {
            if has_work(&worker_state)? {
                pass(&worker_state)?;
            }
            Ok::<_, rusqlite::Error>(())
        })
        .await;
        if !matches!(done, Ok(Ok(()))) {
            eprintln!("Could not run the task scheduler. Retrying.");
        }
    }
}
