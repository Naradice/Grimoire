//! The one interface local and remote agents are reached through (ADR-003).
//!
//! `LocalEndpoint` calls the manager inside a single transaction: no
//! serialization of its own, no socket, no server. A remote endpoint arrives in
//! Phase 4 and implements the same trait.

use super::manager::{
    A2aError, ApplyStatus, Ctx, Decider, NewTask, NoDecider, Remote, StatusOutcome, TaskFilter, TaskPage,
};
use super::model::{Message, Task, TaskState};
use super::resolver::{self, ResolvedAgent};
use super::{manager, waits};
use crate::events::DurableEvent;
use crate::runs::Runs;
use tokio::sync::broadcast;

/// What a sender asks for. With `new_task` the message starts a task (the server makes
/// the task id, as A2A requires); with `task_id` it goes to that task.
pub(crate) struct SendRequest {
    pub task_id: Option<String>,
    pub new_task: Option<NewTask>,
    pub message: Message,
    pub source: String,
    pub remote: Remote,
}

pub(crate) struct StatusReport {
    pub task_id: String,
    pub to: TaskState,
    pub message: Option<Message>,
    pub source: String,
    pub event_id: Option<String>,
    pub failure_reason: Option<String>,
}

pub(crate) trait AgentEndpoint {
    fn send_message(&self, request: SendRequest) -> Result<Task, A2aError>;
    fn report_status(&self, report: StatusReport) -> Result<Task, A2aError>;
    fn get_task(&self, task_id: &str, history_length: Option<i64>) -> Result<Task, A2aError>;
    fn list_tasks(&self, filter: &TaskFilter) -> Result<TaskPage, A2aError>;
    fn cancel_task(&self, task_id: &str, source: &str) -> Result<Task, A2aError>;
    fn subscribe(&self) -> broadcast::Receiver<DurableEvent>;
    /// Who an agent is and where it runs; `None` for an agent this endpoint does not know.
    fn resolve_agent(&self, agent_id: &str) -> Result<Option<ResolvedAgent>, A2aError>;
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub(crate) struct LocalEndpoint<'a> {
    pub runs: &'a Runs,
    pub decider: &'a dyn Decider,
    pub clock: fn() -> i64,
}

impl<'a> LocalEndpoint<'a> {
    pub(crate) fn new(runs: &'a Runs) -> Self {
        static NONE: NoDecider = NoDecider;
        Self { runs, decider: &NONE, clock: now_ms }
    }
}

impl AgentEndpoint for LocalEndpoint<'_> {
    fn send_message(&self, request: SendRequest) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let id = match (request.task_id, request.new_task) {
                (Some(id), _) => {
                    // A registered agent may message only whom its policy allows; the default is
                    // the other party of the task. Other sources are not agents (Phase 2
                    // authenticates the caller) and are not checked here.
                    let task = manager::read_task(tx, &id)?;
                    if resolver::resolve_agent(tx, &request.source)?.is_some() {
                        let other = if task.requester_agent.as_deref() == Some(request.source.as_str()) {
                            task.assignee_agent.as_deref()
                        } else {
                            task.requester_agent.as_deref()
                        };
                        if let Some(other) = other {
                            if !resolver::can_message(tx, &request.source, other, Some(&task))? {
                                return Err(A2aError::Invalid("communication is not permitted by policy"));
                            }
                        }
                    }
                    manager::send_message(tx, &mut ctx, &id, request.message, &request.source, &request.remote)?;
                    id
                }
                (None, Some(mut new)) => {
                    new.message = Some(request.message);
                    manager::create_task(tx, &mut ctx, new)?.task_id
                }
                (None, None) => return Err(A2aError::Invalid("a message needs a taskId or a new task")),
            };
            let task = manager::get_task(tx, &id, None, true)?;
            Ok((task, ctx.feed))
        })
    }

    fn report_status(&self, report: StatusReport) -> Result<Task, A2aError> {
        let result = self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let outcome = manager::apply_status(
                tx,
                &mut ctx,
                ApplyStatus {
                    task_id: &report.task_id,
                    to: report.to,
                    message: report.message,
                    source: &report.source,
                    event_id: report.event_id,
                    failure_reason: report.failure_reason.as_deref(),
                },
            )?;
            let task = manager::get_task(tx, &report.task_id, Some(0), true)?;
            // A rejection is recorded as an event, so the transaction commits; the caller is
            // then told it was refused.
            let result = match outcome {
                StatusOutcome::Rejected { .. } => Err(A2aError::Invalid("transition not allowed")),
                _ => Ok(task),
            };
            Ok::<_, A2aError>((result, ctx.feed))
        })?;
        result
    }

    fn get_task(&self, task_id: &str, history_length: Option<i64>) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| Ok((manager::get_task(tx, task_id, history_length, true)?, Vec::new())))
    }

    fn list_tasks(&self, filter: &TaskFilter) -> Result<TaskPage, A2aError> {
        self.runs.with_transaction(|tx| Ok((manager::list_tasks(tx, filter, false)?, Vec::new())))
    }

    fn cancel_task(&self, task_id: &str, source: &str) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            manager::cancel_task(tx, &mut ctx, task_id, source)?;
            Ok((manager::get_task(tx, task_id, Some(0), true)?, ctx.feed))
        })
    }

    fn subscribe(&self) -> broadcast::Receiver<DurableEvent> {
        self.runs.subscribe()
    }

    fn resolve_agent(&self, agent_id: &str) -> Result<Option<ResolvedAgent>, A2aError> {
        self.runs.with_transaction(|tx| Ok((resolver::resolve_agent(tx, agent_id)?, Vec::new())))
    }
}

/// Registers a wait for the calling agent. Not part of A2A; an internal operation.
pub(crate) fn register_wait(
    runs: &Runs,
    decider: &dyn Decider,
    request: waits::RegisterWait,
) -> Result<String, A2aError> {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now_ms(), decider);
        let id = waits::register(tx, &mut ctx, request, waits::WaitCaps::default())?;
        Ok((id, ctx.feed))
    })
}
