//! The one interface local and remote agents are reached through (ADR-003).
//!
//! `LocalEndpoint` calls the manager inside a single transaction: no serialization of its own, no
//! socket, no server. A remote endpoint arrives in Phase 4 and implements the same trait.
//!
//! **Authorization boundary (R3-02).** Every operation takes a `Caller` and checks it (`authz`).
//! The manager underneath is internal and unchecked; it is reachable only through this endpoint or
//! from Core's own code. `LocalEndpoint` must not be exposed to an untrusted caller except through a
//! transport that authenticates and builds the `Caller` itself (Phase 2).

use super::authz::{self, Caller, Op};
use super::decider::PolicyDecider;
use super::manager::{
    A2aError, ApplyStatus, Ctx, Decider, NewTask, Remote, StatusOutcome, TaskFilter, TaskPage,
};
use super::model::{Message, Task, TaskState};
use super::resolver::{self, ResolvedAgent};
use super::{manager, waits};
use crate::events::DurableEvent;
use crate::runs::Runs;
use tokio::sync::broadcast;

/// What a sender asks for. With `new_task` the message starts a task (the server makes the task
/// id, as A2A requires); with `task_id` it goes to that task.
pub(crate) struct SendRequest {
    pub task_id: Option<String>,
    pub new_task: Option<NewTask>,
    /// For an agent creating a task: the task it is doing this for. Ancestry is derived from it.
    pub parent_task_id: Option<String>,
    pub message: Message,
    pub remote: Remote,
}

pub(crate) struct StatusReport {
    pub task_id: String,
    pub to: TaskState,
    pub message: Option<Message>,
    pub event_id: Option<String>,
    pub failure_reason: Option<String>,
}

pub(crate) trait AgentEndpoint {
    fn send_message(&self, caller: &Caller, request: SendRequest) -> Result<Task, A2aError>;
    fn report_status(&self, caller: &Caller, report: StatusReport) -> Result<Task, A2aError>;
    fn get_task(&self, caller: &Caller, task_id: &str, history_length: Option<i64>) -> Result<Task, A2aError>;
    fn list_tasks(&self, caller: &Caller, filter: TaskFilter) -> Result<TaskPage, A2aError>;
    fn cancel_task(&self, caller: &Caller, task_id: &str) -> Result<Task, A2aError>;
    fn reassign_task(
        &self,
        caller: &Caller,
        task_id: &str,
        serving_thread: Option<&str>,
        assignee_agent: Option<&str>,
    ) -> Result<Task, A2aError>;
    /// Trusted callers only until subscriptions are filtered per agent.
    fn subscribe(&self, caller: &Caller) -> Result<broadcast::Receiver<DurableEvent>, A2aError>;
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
        static POLICY: PolicyDecider = PolicyDecider;
        Self { runs, decider: &POLICY, clock: now_ms }
    }
}

impl AgentEndpoint for LocalEndpoint<'_> {
    fn send_message(&self, caller: &Caller, request: SendRequest) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let source = caller.source();
            let id = match (request.task_id, request.new_task) {
                (Some(id), _) => {
                    let task = manager::read_task(tx, &id)?;
                    authz::authorize_task(tx, caller, &task, Op::Message)?;
                    manager::send_message(tx, &mut ctx, &id, request.message, &source, &request.remote)?;
                    id
                }
                (None, Some(mut new)) => {
                    authz::authorize_create(tx, caller, &mut new, request.parent_task_id.as_deref())?;
                    new.message = Some(request.message);
                    manager::create_task(tx, &mut ctx, new)?.task_id
                }
                (None, None) => return Err(A2aError::Invalid("a message needs a taskId or a new task")),
            };
            let task = manager::get_task(tx, &id, None, true)?;
            Ok((task, ctx.feed))
        })
    }

    fn report_status(&self, caller: &Caller, report: StatusReport) -> Result<Task, A2aError> {
        let result = self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let task = manager::read_task(tx, &report.task_id)?;
            authz::authorize_task(tx, caller, &task, Op::Report)?;
            // The same report sent again changes nothing: told before anything is moved for it.
            if let Some(event) = &report.event_id {
                let seen: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM task_events WHERE event_id = ?1 AND task_id = ?2)",
                    [event, &report.task_id],
                    |r| r.get(0),
                )?;
                if seen {
                    return Ok((Ok(manager::get_task(tx, &report.task_id, Some(0), true)?), ctx.feed));
                }
            }
            // What may be said of a task not yet begun, such as a rejection, is taken as it is.
            if !super::state::allowed(task.state, report.to) {
                crate::a2a_service::note_started(tx, &mut ctx, &task)?;
            }
            // An agent that reports is not held up by a request, so what it says is taken as it would
            // have been. Progress leaves a task with an open one waiting.
            let task = manager::read_task(tx, &report.task_id)?;
            let held = super::approval::held(tx, &task.task_id)?;
            if held && report.to == super::model::TaskState::Working && super::approval::waiting(tx, &task.task_id)? {
                // Kept so that, sent again later, it is still known.
                if report.event_id.is_some() {
                    manager::record_event(
                        tx,
                        &mut ctx,
                        &report.task_id,
                        "approval_progress",
                        serde_json::json!({}),
                        &caller.source(),
                        report.event_id,
                        &Remote::default(),
                    )?;
                }
                return Ok((Ok(manager::get_task(tx, &report.task_id, Some(0), true)?), ctx.feed));
            }
            if held && !super::state::allowed(task.state, report.to) {
                super::approval::release(tx, &mut ctx, &task)?;
            }
            let outcome = manager::apply_status(
                tx,
                &mut ctx,
                ApplyStatus {
                    task_id: &report.task_id,
                    to: report.to,
                    message: report.message,
                    source: &caller.source(),
                    event_id: report.event_id,
                    failure_reason: report.failure_reason.as_deref(),
                },
            )?;
            let task = manager::get_task(tx, &report.task_id, Some(0), true)?;
            // A rejection is recorded as an event, so the transaction commits; the caller is
            // then told it was refused.
            let result = match outcome {
                // A wait holds it: the agent cannot move it, and is told what to do instead.
                StatusOutcome::Rejected { .. } if crate::task_waits::held(tx, &report.task_id)? => {
                    Err(A2aError::Invalid("the task is held for a pending decision: end your turn and wait for the result"))
                }
                StatusOutcome::Rejected { .. } => Err(A2aError::Invalid("transition not allowed")),
                _ => Ok(task),
            };
            Ok::<_, A2aError>((result, ctx.feed))
        })?;
        result
    }

    fn get_task(&self, caller: &Caller, task_id: &str, history_length: Option<i64>) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let task = manager::read_task(tx, task_id)?;
            authz::authorize_task(tx, caller, &task, Op::Read)?;
            let mut task = manager::get_task(tx, task_id, history_length, true)?;
            super::metrics::attach(tx, &mut task, (self.clock)(), false)?;
            Ok((task, Vec::new()))
        })
    }

    fn list_tasks(&self, caller: &Caller, mut filter: TaskFilter) -> Result<TaskPage, A2aError> {
        self.runs.with_transaction(|tx| {
            // A caller cannot widen its own scope: the filter's `visible_to` is set here, not by it.
            filter.visible_to = authz::list_scope(tx, caller)?;
            let mut page = manager::list_tasks(tx, &filter, false)?;
            let now = (self.clock)();
            for task in &mut page.tasks {
                super::metrics::attach(tx, task, now, true)?;
            }
            Ok((page, Vec::new()))
        })
    }

    fn cancel_task(&self, caller: &Caller, task_id: &str) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let task = manager::read_task(tx, task_id)?;
            authz::authorize_task(tx, caller, &task, Op::Cancel)?;
            manager::cancel_task(tx, &mut ctx, task_id, &caller.source())?;
            Ok((manager::get_task(tx, task_id, Some(0), true)?, ctx.feed))
        })
    }

    fn reassign_task(
        &self,
        caller: &Caller,
        task_id: &str,
        serving_thread: Option<&str>,
        assignee_agent: Option<&str>,
    ) -> Result<Task, A2aError> {
        self.runs.with_transaction(|tx| {
            let mut ctx = Ctx::new((self.clock)(), self.decider);
            let task = manager::read_task(tx, task_id)?;
            authz::authorize_task(tx, caller, &task, Op::Reassign)?;
            if let Some(to) = assignee_agent {
                authz::assignable(tx, to)?;
            }
            if let (Some(thread), Some(agent)) = (serving_thread, assignee_agent.or(task.assignee_agent.as_deref())) {
                authz::thread_of(tx, thread, agent)?;
            }
            // Handing work to another agent is delegation, and is checked as such.
            if let (Caller::Agent(from), Some(to)) = (caller, assignee_agent) {
                let role = resolver::resolve_agent(tx, to)?.and_then(|a| a.role_id).ok_or(A2aError::Denied)?;
                if !resolver::can_delegate(tx, from, &role)? {
                    return Err(A2aError::Denied);
                }
            }
            manager::reassign_task(tx, &mut ctx, task_id, serving_thread, assignee_agent, &caller.source())?;
            Ok((manager::get_task(tx, task_id, Some(0), true)?, ctx.feed))
        })
    }

    fn subscribe(&self, caller: &Caller) -> Result<broadcast::Receiver<DurableEvent>, A2aError> {
        authz::authorize_subscribe(caller)?;
        Ok(self.runs.subscribe())
    }

    fn resolve_agent(&self, agent_id: &str) -> Result<Option<ResolvedAgent>, A2aError> {
        self.runs.with_transaction(|tx| Ok((resolver::resolve_agent(tx, agent_id)?, Vec::new())))
    }
}

/// Registers a wait for the calling agent: the assignee's (or Core's) operation, not A2A.
pub(crate) fn register_wait(
    runs: &Runs,
    decider: &dyn Decider,
    caller: &Caller,
    request: waits::RegisterWait,
) -> Result<String, A2aError> {
    runs.with_transaction(|tx| {
        let task = manager::read_task(tx, &request.task_id)?;
        authz::authorize_task(tx, caller, &task, Op::Report)?;
        let mut ctx = Ctx::new(now_ms(), decider);
        let id = waits::register(tx, &mut ctx, request, waits::WaitCaps::default())?;
        Ok((id, ctx.feed))
    })
}
