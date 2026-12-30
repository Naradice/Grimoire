use super::ids::{random_id, stable_id};
use super::model::{Artifact, Message, Task, TaskState, TaskStatus, rfc3339};
use super::outbox::{self, ActionKind, ActionPurpose, EffectMode, NewAction};
use super::state;
use super::waits;
use crate::events::{self, DurableEvent};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde_json::{Value, json};

#[derive(Debug)]
pub(crate) enum A2aError {
    NotFound,
    /// A message or artifact sent to a task that has ended (A2A `UnsupportedOperationError`).
    Unsupported(&'static str),
    /// `cancel_task` on a task that ended another way (A2A `TaskNotCancelableError`).
    NotCancelable,
    /// Another task already works on that thread; a thread serves one at a time.
    ThreadBusy,
    /// The task is held for a dependency and cannot start yet.
    Held,
    Invalid(&'static str),
    /// The caller is not who it needs to be for this operation (R3-02).
    Denied,
    Database(rusqlite::Error),
}

impl From<rusqlite::Error> for A2aError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error)
    }
}

pub(crate) type Result<T> = std::result::Result<T, A2aError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mechanism {
    Shadow,
    Managed,
    Legacy,
}

impl Mechanism {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Shadow => "shadow",
            Self::Managed => "managed",
            Self::Legacy => "legacy",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        [Self::Shadow, Self::Managed, Self::Legacy].into_iter().find(|m| m.as_str() == text)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TaskRow {
    pub task_id: String,
    pub context_id: String,
    pub root_task_id: String,
    pub workflow_id: Option<String>,
    pub workflow_owner: Option<String>,
    pub requester_agent: Option<String>,
    pub requester_thread: Option<String>,
    pub assignee_agent: Option<String>,
    pub serving_thread: Option<String>,
    pub state: TaskState,
    pub state_changed_ms: i64,
    pub status_message: Option<Message>,
    pub mechanism: Mechanism,
    pub mechanism_epoch: i64,
    pub mechanism_state: String,
    pub hold_reason: Option<String>,
    pub policy_ref: Option<String>,
    pub routed_from_task_id: Option<String>,
    pub routing_rule_id: Option<String>,
    pub depth: i64,
    pub deadline_at_ms: Option<i64>,
    pub stall_consecutive: i64,
    pub recovery_total: i64,
    pub inbox_ref: Option<String>,
    pub failure_reason: Option<String>,
    pub created_ms: i64,
    pub parent_task_id: Option<String>,
}

const TASK_COLUMNS: &str = "task_id, context_id, root_task_id, workflow_id, workflow_owner, \
    requester_agent, requester_thread, assignee_agent, serving_thread, state, state_changed_ms, \
    status_message_json, mechanism, mechanism_epoch, mechanism_state, hold_reason, policy_ref, \
    routed_from_task_id, routing_rule_id, depth, deadline_at_ms, stall_consecutive, recovery_total, \
    inbox_ref, failure_reason, created_ms, parent_task_id";

fn task_row(row: &Row<'_>) -> rusqlite::Result<TaskRow> {
    let bad = |what: &str| rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        what.to_owned().into(),
    );
    let state: String = row.get(9)?;
    let mechanism: String = row.get(12)?;
    let message: Option<String> = row.get(11)?;
    Ok(TaskRow {
        task_id: row.get(0)?,
        context_id: row.get(1)?,
        root_task_id: row.get(2)?,
        workflow_id: row.get(3)?,
        workflow_owner: row.get(4)?,
        requester_agent: row.get(5)?,
        requester_thread: row.get(6)?,
        assignee_agent: row.get(7)?,
        serving_thread: row.get(8)?,
        state: TaskState::parse(&state).ok_or_else(|| bad("task state"))?,
        state_changed_ms: row.get(10)?,
        status_message: message.and_then(|text| serde_json::from_str(&text).ok()),
        mechanism: Mechanism::parse(&mechanism).ok_or_else(|| bad("mechanism"))?,
        mechanism_epoch: row.get(13)?,
        mechanism_state: row.get(14)?,
        hold_reason: row.get(15)?,
        policy_ref: row.get(16)?,
        routed_from_task_id: row.get(17)?,
        routing_rule_id: row.get(18)?,
        depth: row.get(19)?,
        deadline_at_ms: row.get(20)?,
        stall_consecutive: row.get(21)?,
        recovery_total: row.get(22)?,
        inbox_ref: row.get(23)?,
        failure_reason: row.get(24)?,
        created_ms: row.get(25)?,
        parent_task_id: row.get(26)?,
    })
}

pub(crate) fn read_task(tx: &Transaction<'_>, task_id: &str) -> Result<TaskRow> {
    tx.query_row(
        &format!("SELECT {TASK_COLUMNS} FROM tasks WHERE task_id = ?1"),
        [task_id],
        task_row,
    )
    .optional()?
    .ok_or(A2aError::NotFound)
}

#[derive(Clone, Debug)]
pub(crate) struct EventRow {
    pub event_id: String,
    pub task_id: String,
    pub seq: i64,
    pub kind: String,
    pub payload: Value,
    pub source: String,
    pub created_ms: i64,
}

/// What a scheduler decides from a committed event. Pure over the rows it is
/// shown: the manager writes what it returns in the same transaction as the
/// event (ADR-013), so a decision can neither be lost nor made twice.
pub(crate) trait Decider {
    fn decide(&self, tx: &Transaction<'_>, task: &TaskRow, event: &EventRow) -> rusqlite::Result<Vec<NewAction>>;
}

/// Phase 1: no policy runs yet. Every event is stored and nothing is woken.
pub(crate) struct NoDecider;

impl Decider for NoDecider {
    fn decide(&self, _: &Transaction<'_>, _: &TaskRow, _: &EventRow) -> rusqlite::Result<Vec<NewAction>> {
        Ok(Vec::new())
    }
}

/// One change's clock, scheduler and the client-feed events it produced.
pub(crate) struct Ctx<'a> {
    pub now: i64,
    pub decider: &'a dyn Decider,
    pub feed: Vec<DurableEvent>,
    /// Set only while a hold is being released, which is what may move a held task.
    pub releasing_hold: bool,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(now: i64, decider: &'a dyn Decider) -> Self {
        Self { now, decider, feed: Vec::new(), releasing_hold: false }
    }
}

/// Where a remote event came from. None of it is the event's identity (ADR-016).
#[derive(Clone, Debug, Default)]
pub(crate) struct Remote {
    pub peer: Option<String>,
    pub message_id: Option<String>,
    pub hint: Option<String>,
    pub transport_meta: Option<Value>,
}

fn next_seq(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<i64> {
    tx.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM task_events WHERE task_id = ?1", [task_id], |row| row.get(0))
}

/// Writes one event and its client-feed entry. `None` when `event_id` is already
/// recorded: the caller has seen this event before and must do nothing more.
pub(crate) fn record_event(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task_id: &str,
    kind: &str,
    payload: Value,
    source: &str,
    event_id: Option<String>,
    remote: &Remote,
) -> Result<Option<EventRow>> {
    let event_id = match event_id {
        Some(id) => id,
        None => random_id(tx, "evt")?,
    };
    let known: bool =
        tx.query_row("SELECT EXISTS (SELECT 1 FROM task_events WHERE event_id = ?1)", [&event_id], |row| row.get(0))?;
    if known {
        return Ok(None);
    }
    let seq = next_seq(tx, task_id)?;
    tx.execute(
        "INSERT INTO task_events
           (event_id, task_id, seq, kind, payload_json, source, created_ms,
            remote_peer, remote_message_id, remote_hint, transport_meta_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            event_id,
            task_id,
            seq,
            kind,
            payload.to_string(),
            source,
            ctx.now,
            remote.peer,
            remote.message_id,
            remote.hint,
            remote.transport_meta.as_ref().map(Value::to_string),
        ],
    )?;
    let thread: Option<String> = tx.query_row(
        "SELECT COALESCE(serving_thread, requester_thread) FROM tasks WHERE task_id = ?1",
        [task_id],
        |row| row.get(0),
    )?;
    let feed = events::append(
        tx,
        "task_event",
        thread.as_deref().unwrap_or(""),
        "",
        json!({ "taskId": task_id, "kind": kind, "seq": seq, "eventId": event_id }),
    )?;
    ctx.feed.push(feed);
    Ok(Some(EventRow {
        event_id,
        task_id: task_id.to_owned(),
        seq,
        kind: kind.to_owned(),
        payload,
        source: source.to_owned(),
        created_ms: ctx.now,
    }))
}

/// After an event is stored: wait satisfaction, then the scheduler's decision,
/// whose actions are enqueued in this same transaction.
pub(crate) fn after_event(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, event: &EventRow) -> Result<()> {
    waits::on_event(tx, ctx, event)?;
    let task = read_task(tx, &event.task_id)?;
    let actions = ctx.decider.decide(tx, &task, event)?;
    for (ordinal, mut action) in actions.into_iter().enumerate() {
        action.trigger_event_id = event.event_id.clone();
        action.ordinal = i64::try_from(ordinal).unwrap_or(0);
        if let Some(wait) = action.target.get("debounceMs").and_then(serde_json::Value::as_i64) {
            action.run_after_ms = ctx.now + wait;
        }
        outbox::enqueue(tx, ctx.now, &action)?;
    }
    super::groups::on_event(tx, ctx, event)?;
    Ok(())
}

pub(crate) struct NewTask {
    pub task_id: Option<String>,
    pub context_id: Option<String>,
    pub root_task_id: Option<String>,
    pub workflow_id: Option<String>,
    pub workflow_owner: Option<String>,
    pub requester_agent: Option<String>,
    pub requester_thread: Option<String>,
    pub assignee_agent: Option<String>,
    pub serving_thread: Option<String>,
    pub mechanism: Mechanism,
    pub hold_reason: Option<String>,
    pub routed_from_task_id: Option<String>,
    pub routing_rule_id: Option<String>,
    pub depth: i64,
    pub parent_task_id: Option<String>,
    pub deadline_at_ms: Option<i64>,
    pub policy_ref: Option<String>,
    pub message: Option<Message>,
}

impl NewTask {
    pub(crate) fn new(mechanism: Mechanism) -> Self {
        Self {
            task_id: None,
            context_id: None,
            root_task_id: None,
            workflow_id: None,
            workflow_owner: None,
            requester_agent: None,
            requester_thread: None,
            assignee_agent: None,
            serving_thread: None,
            mechanism,
            hold_reason: None,
            routed_from_task_id: None,
            routing_rule_id: None,
            depth: 0,
            parent_task_id: None,
            deadline_at_ms: None,
            policy_ref: None,
            message: None,
        }
    }
}

pub(crate) fn create_task(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, new: NewTask) -> Result<TaskRow> {
    if let Some(message) = &new.message {
        if !message.is_valid() {
            return Err(A2aError::Invalid("message"));
        }
    }
    let task_id = match new.task_id {
        Some(id) => id,
        None => random_id(tx, "task")?,
    };
    let context_id = match new.context_id.or_else(|| new.message.as_ref().and_then(|m| m.context_id.clone())) {
        Some(id) => id,
        None => random_id(tx, "ctx")?,
    };
    let root = new.root_task_id.unwrap_or_else(|| task_id.clone());
    let parties = [new.requester_agent.as_deref(), new.assignee_agent.as_deref()];
    // A tree is bounded by what was made in it and what was recovered in it together. Both are counted
    // from the rows, inside the transaction that adds one, and nothing gives a tree a new count.
    if root != task_id {
        let owner: Option<String> = tx
            .query_row("SELECT requester_agent FROM tasks WHERE task_id = ?1", [&root], |r| r.get(0))
            .optional()?
            .flatten();
        let budget = root_budget(tx, &[new.requester_agent.as_deref(), owner.as_deref()])?;
        if tree_used(tx, &root)? + 1 > budget {
            return Err(A2aError::Invalid("root_budget"));
        }
    }
    let mut deadline_at_ms = new.deadline_at_ms;
    for agent in parties.into_iter().flatten() {
        if let Some(limit) = super::resolver::policy_for(tx, Some(agent))?.limit("task_deadline_ms") {
            deadline_at_ms = Some(deadline_at_ms.map_or(ctx.now + limit, |at| at.min(ctx.now + limit)));
        }
    }
    tx.execute(
        "INSERT INTO tasks
           (task_id, context_id, root_task_id, workflow_id, workflow_owner, requester_agent,
            requester_thread, assignee_agent, serving_thread, state, state_changed_ms,
            mechanism, hold_reason, policy_ref, routed_from_task_id, routing_rule_id, depth,
            deadline_at_ms, created_ms, updated_ms, parent_task_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'TASK_STATE_SUBMITTED', ?10,
                 ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?10, ?10, ?18)",
        params![
            task_id,
            context_id,
            root,
            new.workflow_id,
            new.workflow_owner,
            new.requester_agent,
            new.requester_thread,
            new.assignee_agent,
            new.serving_thread,
            ctx.now,
            new.mechanism.as_str(),
            new.hold_reason,
            new.policy_ref,
            new.routed_from_task_id,
            new.routing_rule_id,
            new.depth,
            deadline_at_ms,
            new.parent_task_id,
        ],
    )?;
    for party in [&new.requester_agent, &new.assignee_agent, &new.workflow_owner].into_iter().flatten() {
        super::resolver::bind_task_policy(tx, &task_id, party, ctx.now)?;
    }
    // The parent now waits for this piece of it: a resume decided while it waited for nothing no
    // longer applies. The end of the last piece brings its assignee back.
    if let Some(parent) = new.parent_task_id.as_deref()
        && new.requester_agent.is_some()
        && read_task(tx, parent)?.assignee_agent == new.requester_agent
    {
        outbox::drop_stall_resume(tx, parent, "delegated", ctx.now)?;
    }
    let source = new.requester_agent.clone().unwrap_or_else(|| "system".to_owned());
    let created = record_event(
        tx,
        ctx,
        &task_id,
        "task_created",
        json!({ "state": TaskState::Submitted.as_str(), "mechanism": new.mechanism.as_str() }),
        &source,
        Some(stable_id("evt", &[&task_id, "task_created"])),
        &Remote::default(),
    )?;
    if let Some(event) = created {
        after_event(tx, ctx, &event)?;
    }
    if let Some(message) = new.message {
        let payload = json!({ "message": message, "intent": message.intent() });
        let event = record_event(
            tx,
            ctx,
            &task_id,
            "message",
            payload,
            &source,
            Some(stable_id("evt", &[&task_id, "message", &message.message_id, &source])),
            &Remote::default(),
        )?;
        if let Some(event) = event {
            after_event(tx, ctx, &event)?;
        }
    }
    read_task(tx, &task_id)
}

pub(crate) struct ApplyStatus<'a> {
    pub task_id: &'a str,
    pub to: TaskState,
    pub message: Option<Message>,
    pub source: &'a str,
    /// Idempotency key of the report; the same key twice changes nothing.
    pub event_id: Option<String>,
    pub failure_reason: Option<&'a str>,
}

#[derive(Debug)]
pub(crate) enum StatusOutcome {
    Applied(TaskRow),
    /// The same event was seen before.
    Replayed(TaskRow),
    /// A repeat of the terminal state the task is already in.
    NoOp(TaskRow),
    /// Not allowed from where the task is. Recorded as an event, not applied;
    /// the caller commits so the audit record survives.
    Rejected { from: TaskState, to: TaskState },
}

pub(crate) fn apply_status(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, change: ApplyStatus<'_>) -> Result<StatusOutcome> {
    let row = read_task(tx, change.task_id)?;
    if let Some(id) = &change.event_id {
        let known: bool =
            tx.query_row("SELECT EXISTS (SELECT 1 FROM task_events WHERE event_id = ?1)", [id], |r| r.get(0))?;
        if known {
            return Ok(StatusOutcome::Replayed(row));
        }
    }
    let (from, to) = (row.state, change.to);
    if from == to && to.is_terminal() {
        return Ok(StatusOutcome::NoOp(row));
    }
    if !state::allowed(from, to) {
        record_event(
            tx,
            ctx,
            change.task_id,
            "rejected_transition",
            json!({ "from": from.as_str(), "to": to.as_str(), "source": change.source }),
            change.source,
            None,
            &Remote::default(),
        )?;
        return Ok(StatusOutcome::Rejected { from, to });
    }
    // A wait holds the task in `INPUT_REQUIRED`: only its release takes it on.
    if to == TaskState::Working && !ctx.releasing_hold && crate::task_waits::held(tx, change.task_id)? {
        return Ok(StatusOutcome::Rejected { from, to });
    }
    // A request nobody has answered holds the task too, whatever is said to or by it.
    if (from, to) == (TaskState::AuthRequired, TaskState::Working)
        && change.source != super::approval::SOURCE
        && super::approval::holds(tx, change.task_id)?
    {
        return Ok(StatusOutcome::Rejected { from, to });
    }
    if to == TaskState::Working {
        if row.hold_reason.is_some() {
            return Err(A2aError::Held);
        }
        if let Some(thread) = &row.serving_thread {
            // A task held by a permission request still has the thread. Its own way back only has to
            // yield to one that is working.
            let taken = if change.source == super::approval::SOURCE {
                "t.state = 'TASK_STATE_WORKING'"
            } else {
                super::approval::BUSY
            };
            let busy: bool = tx.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM tasks t WHERE t.serving_thread = ?1 AND {taken} AND t.task_id != ?2)"),
                params![thread, row.task_id],
                |r| r.get(0),
            )?;
            if busy {
                return Err(A2aError::ThreadBusy);
            }
        }
    }
    let message = match change.message {
        None if to == TaskState::Canceled => super::approval::canceled_note(tx, change.task_id, change.source)?,
        message => message,
    };
    // Only a change of state is progress; "still working" is not (ADR-015, R2-03).
    let progressed = from != to;
    tx.execute(
        "UPDATE tasks SET state = ?2, state_changed_ms = CASE WHEN ?3 THEN ?4 ELSE state_changed_ms END,
                status_message_json = ?5,
                stall_consecutive = CASE WHEN ?7 THEN 0 ELSE stall_consecutive END,
                failure_reason = COALESCE(?6, failure_reason), updated_ms = ?4
         WHERE task_id = ?1",
        params![
            row.task_id,
            to.as_str(),
            progressed,
            ctx.now,
            message.as_ref().map(|m| serde_json::to_string(m).unwrap_or_default()),
            change.failure_reason,
            // Waiting for a permission and coming back is not progress of the agent's: it must not
            // renew the resumes left to it.
            progressed && change.source != super::approval::SOURCE,
        ],
    )?;
    let event = record_event(
        tx,
        ctx,
        change.task_id,
        "status_update",
        json!({
            "from": from.as_str(),
            "to": to.as_str(),
            "message": message,
            "failureReason": change.failure_reason,
        }),
        change.source,
        change.event_id,
        &Remote::default(),
    )?;
    if to.is_terminal() {
        // What only mattered while the task ran goes; what happens because it ended stays (R2-01).
        outbox::abandon_obsolete_for_task(tx, &row.task_id, ctx.now)?;
        waits::cancel_for_task(tx, &row.task_id, ctx.now)?;
        super::human::close_for_task(tx, &row.task_id, to, ctx.now)?;
    }
    if let Some(event) = event {
        after_event(tx, ctx, &event)?;
    }
    Ok(StatusOutcome::Applied(read_task(tx, change.task_id)?))
}

#[derive(Debug)]
pub(crate) enum MessageOutcome {
    Recorded { task: TaskRow, resumed: bool },
    Replayed(TaskRow),
}

/// The intent of a message that tells the assignee to do nothing until it hears more. It is the one
/// message that neither wakes the assignee nor takes a waiting task up again.
pub(crate) const STAND_BY: &str = "stand_by";

/// Whether the last thing the assignee was told is to stand by.
pub(crate) fn standing_by(tx: &Transaction<'_>, task: &TaskRow) -> rusqlite::Result<bool> {
    let last: Option<Option<String>> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.intent') FROM task_events
              WHERE task_id = ?1 AND kind = 'message' AND source IS NOT ?2 ORDER BY seq DESC LIMIT 1",
            params![task.task_id, task.assignee_agent],
            |r| r.get(0),
        )
        .optional()?;
    Ok(last.flatten().as_deref() == Some(STAND_BY))
}

/// Leaves a working task waiting for its requester, keeping what it last said.
fn park(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &TaskRow) -> Result<()> {
    apply_status(
        tx,
        ctx,
        ApplyStatus {
            task_id: &task.task_id,
            to: TaskState::InputRequired,
            message: task.status_message.clone(),
            source: "scheduler",
            event_id: None,
            failure_reason: None,
        },
    )?;
    Ok(())
}

fn message_event_id(task_id: &str, message_id: &str, source: &str) -> String {
    stable_id("evt", &[task_id, "message", message_id, source])
}

/// Whether `send_message` already recorded this message, so that sending it again adds nothing.
pub(crate) fn has_message(tx: &Transaction<'_>, task_id: &str, message_id: &str, source: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_events WHERE event_id = ?1)",
        [message_event_id(task_id, message_id, source)],
        |r| r.get(0),
    )
}

/// An ordinary message on a task. Terminal tasks refuse it (A2A 3.1.1); a message
/// from the requester side resumes an interrupted task, as 3.4.3 describes.
pub(crate) fn send_message(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task_id: &str,
    message: Message,
    source: &str,
    remote: &Remote,
) -> Result<MessageOutcome> {
    if !message.is_valid() {
        return Err(A2aError::Invalid("message"));
    }
    let row = read_task(tx, task_id)?;
    if message.task_id.as_deref().is_some_and(|id| id != task_id) {
        return Err(A2aError::Invalid("taskId does not match"));
    }
    if message.context_id.as_deref().is_some_and(|id| id != row.context_id) {
        return Err(A2aError::Invalid("contextId does not match"));
    }
    if row.state.is_terminal() {
        return Err(A2aError::Unsupported("the task has ended; start a new task that references it (delegate_task with followsTaskId)"));
    }
    if let (Some(peer), Some(id)) = (&remote.peer, &remote.message_id) {
        let known: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM task_events
              WHERE task_id = ?1 AND remote_peer = ?2 AND remote_message_id = ?3)",
            params![task_id, peer, id],
            |r| r.get(0),
        )?;
        if known {
            return Ok(MessageOutcome::Replayed(row));
        }
    }
    let event_id = message_event_id(task_id, &message.message_id, source);
    let intent = message.intent().to_owned();
    let from_assignee = row.assignee_agent.as_deref() == Some(source);
    let stand_by = intent == STAND_BY;
    if stand_by {
        if from_assignee {
            return Err(A2aError::Invalid("stand_by is said to the assignee; report your own state with report_task"));
        }
        // Neither can be told to wait: one has not begun, the other works where Core cannot hold it.
        let remote_assignee = match row.assignee_agent.as_deref() {
            Some(agent) => crate::a2a_remote::is_remote(tx, agent)?,
            None => false,
        };
        if row.state == TaskState::Submitted || remote_assignee {
            return Err(A2aError::Unsupported("this task cannot stand by; use cancel_task to stop it"));
        }
    }
    // While a refusal stands, only what gives the work anew starts the assignee. An answer to a
    // question the task is really waiting on is heard all the same; it lifts nothing.
    let new_work = !from_assignee && super::approval::gives_new_work(&message, source);
    let refused = !from_assignee && super::approval::refusal_stands(tx, task_id)?;
    let answers_question = message.intent() == "answer"
        && row.state == TaskState::InputRequired
        && !super::approval::stopped_by_denial(tx, task_id)?;
    let frozen = refused && !new_work && !answers_question;
    let resumes = row.state.is_interrupted()
        && !from_assignee
        && !frozen
        && !stand_by
        && !(row.state == TaskState::AuthRequired && super::approval::holds(tx, task_id)?);
    let event = record_event(
        tx,
        ctx,
        task_id,
        "message",
        // `resumes`: said to a task that was waiting for somebody, by somebody other than its assignee.
        json!({
            "message": message, "intent": intent, "resumes": resumes,
            "newWork": new_work, "frozen": frozen, "lifts": refused && new_work,
        }),
        source,
        Some(event_id),
        remote,
    )?;
    let Some(event) = event else {
        return Ok(MessageOutcome::Replayed(row));
    };
    // A resume decided before the refusal is not what carries the new work: the message is.
    if refused && new_work {
        outbox::drop_stall_resume(tx, task_id, "denied", ctx.now)?;
    }
    let mut resumed = false;
    // A turn still running may yet report a result, so its end parks the task (`turn_ended`). Between
    // turns, only a resume is to come: it is dropped, and the task parked now.
    if stand_by && row.state == TaskState::Working && outbox::drop_stall_resume(tx, task_id, STAND_BY, ctx.now)? {
        park(tx, ctx, &row)?;
    }
    if resumes {
        let outcome = apply_status(
            tx,
            ctx,
            ApplyStatus {
                task_id,
                to: TaskState::Working,
                message: None,
                source,
                event_id: Some(stable_id("evt", &[task_id, "resume", &message.message_id])),
                failure_reason: None,
            },
        )?;
        resumed = matches!(outcome, StatusOutcome::Applied(_));
    }
    after_event(tx, ctx, &event)?;
    Ok(MessageOutcome::Recorded { task: read_task(tx, task_id)?, resumed })
}

/// Adds or extends an artifact. Identical appended data is legitimate, so the
/// event gets a fresh identity every time (R2-05); only an explicit key repeats.
pub(crate) fn add_artifact(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task_id: &str,
    artifact: Artifact,
    append: bool,
    last_chunk: bool,
    source: &str,
    event_id: Option<String>,
) -> Result<()> {
    if artifact.artifact_id.is_empty() || artifact.parts.is_empty() || !artifact.parts.iter().all(|p| p.is_valid()) {
        return Err(A2aError::Invalid("artifact"));
    }
    let row = read_task(tx, task_id)?;
    if row.state.is_terminal() {
        return Err(A2aError::Unsupported("the task has ended"));
    }
    let Some(event) = record_event(
        tx,
        ctx,
        task_id,
        "artifact_update",
        json!({ "artifactId": artifact.artifact_id, "append": append, "lastChunk": last_chunk }),
        source,
        event_id,
        &Remote::default(),
    )?
    else {
        return Ok(());
    };
    let existing: Option<String> = tx
        .query_row(
            "SELECT parts_json FROM task_artifacts WHERE task_id = ?1 AND artifact_id = ?2",
            params![task_id, artifact.artifact_id],
            |r| r.get(0),
        )
        .optional()?;
    let parts = match (existing, append) {
        (Some(old), true) => {
            let mut parts: Vec<Value> = serde_json::from_str(&old).unwrap_or_default();
            parts.extend(artifact.parts.iter().map(|p| json!(p)));
            parts
        }
        _ => artifact.parts.iter().map(|p| json!(p)).collect(),
    };
    tx.execute(
        "INSERT INTO task_artifacts
           (task_id, artifact_id, name, description, parts_json, metadata_json, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
         ON CONFLICT (task_id, artifact_id) DO UPDATE SET
           name = COALESCE(excluded.name, name), description = COALESCE(excluded.description, description),
           parts_json = excluded.parts_json, metadata_json = COALESCE(excluded.metadata_json, metadata_json),
           updated_ms = excluded.updated_ms",
        params![
            task_id,
            artifact.artifact_id,
            artifact.name,
            artifact.description,
            Value::Array(parts).to_string(),
            artifact.metadata.as_ref().map(Value::to_string),
            ctx.now,
        ],
    )?;
    // An artifact is real progress; a repeated "still working" is not.
    tx.execute("UPDATE tasks SET stall_consecutive = 0, updated_ms = ?2 WHERE task_id = ?1", params![task_id, ctx.now])?;
    after_event(tx, ctx, &event)
}

/// The only cancellation. Closing a thread never reaches here (ADR-005).
pub(crate) fn cancel_task(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str, source: &str) -> Result<TaskRow> {
    let row = read_task(tx, task_id)?;
    match row.state {
        TaskState::Canceled => Ok(row),
        // A stage that is done, of work that is not: what is cancelled is the rest of it.
        state if state.is_terminal() => {
            if super::chains::outcome(tx, task_id)?.is_some() {
                return Err(A2aError::NotCancelable);
            }
            super::chains::cancel(tx, ctx, task_id, source, None, "cancel")?;
            read_task(tx, task_id)
        }
        _ => {
            apply_status(
                tx,
                ctx,
                ApplyStatus {
                    task_id,
                    to: TaskState::Canceled,
                    message: None,
                    source,
                    event_id: None,
                    failure_reason: None,
                },
            )?;
            read_task(tx, task_id)
        }
    }
}

/// Binds another thread or agent to a task that is not over.
pub(crate) fn reassign_task(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task_id: &str,
    serving_thread: Option<&str>,
    assignee_agent: Option<&str>,
    source: &str,
) -> Result<TaskRow> {
    let row = read_task(tx, task_id)?;
    if row.state.is_terminal() {
        return Err(A2aError::Unsupported("the task has ended"));
    }
    // One held for a permission still has its thread, and takes another only if that one is free.
    if row.state == TaskState::Working || super::approval::held(tx, task_id)? {
        if let Some(thread) = serving_thread {
            let busy: bool = tx.query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM tasks t WHERE t.serving_thread = ?1 AND {} AND t.task_id != ?2)",
                    super::approval::BUSY
                ),
                params![thread, task_id],
                |r| r.get(0),
            )?;
            if busy {
                return Err(A2aError::ThreadBusy);
            }
        }
    }
    let previous = row.assignee_agent.as_deref();
    if assignee_agent.is_some_and(|agent| Some(agent) != previous) && super::approval::refusal_stands(tx, task_id)? {
        // The resume to come would wake the one who is no longer the assignee.
        outbox::drop_stall_resume(tx, task_id, "denied", ctx.now)?;
    }
    tx.execute(
        "UPDATE tasks SET serving_thread = COALESCE(?2, serving_thread),
                assignee_agent = COALESCE(?3, assignee_agent), updated_ms = ?4 WHERE task_id = ?1",
        params![task_id, serving_thread, assignee_agent, ctx.now],
    )?;
    if let Some(agent) = assignee_agent {
        // A new assignee is bound to the policy in force now; the others keep theirs.
        super::resolver::bind_task_policy(tx, task_id, agent, ctx.now)?;
    }
    if let Some(event) = record_event(
        tx,
        ctx,
        task_id,
        "reassigned",
        json!({ "servingThread": serving_thread, "assignee": assignee_agent, "previousAssignee": previous }),
        source,
        None,
        &Remote::default(),
    )? {
        after_event(tx, ctx, &event)?;
    }
    read_task(tx, task_id)
}

/// A thread was closed. Its tasks are not cancelled: they become unserved and the
/// requester is told through an event (docs/a2a/05, section 3).
pub(crate) fn thread_closed(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, thread_id: &str, source: &str) -> Result<Vec<String>> {
    let ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT task_id FROM tasks WHERE serving_thread = ?1
               AND state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
             ORDER BY task_id",
        )?;
        let rows = stmt.query_map([thread_id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        rows
    };
    for id in &ids {
        tx.execute("UPDATE tasks SET serving_thread = NULL, updated_ms = ?2 WHERE task_id = ?1", params![id, ctx.now])?;
        if let Some(event) = record_event(
            tx,
            ctx,
            id,
            "serving_thread_closed",
            json!({ "thread": thread_id }),
            source,
            Some(stable_id("evt", &[id, "serving_thread_closed", thread_id, &ctx.now.to_string()])),
            &Remote::default(),
        )? {
            after_event(tx, ctx, &event)?;
        }
    }
    Ok(ids)
}

// ---- Recovery (R2-03) -------------------------------------------------------------

/// Limits on automatic recovery. `max_consecutive` bounds resumes with no
/// progress in between; `max_total` and `root_budget` bound them for the whole
/// life of the task and its tree, and nothing an agent reports resets them.
#[derive(Clone, Debug)]
pub(crate) struct RecoveryLimits {
    pub max_consecutive: i64,
    pub max_total: i64,
    pub root_budget: Option<i64>,
    pub backoff_ms: Vec<i64>,
}

impl Default for RecoveryLimits {
    fn default() -> Self {
        // `root_budget` here only tightens: the ceiling and the roles' limits are read with the tree.
        Self { max_consecutive: 2, max_total: 6, root_budget: None, backoff_ms: vec![30_000, 300_000] }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    NotNeeded,
    Resumed,
    Failed(&'static str),
}

/// Charges one automatic recovery against the task's cumulative budgets.
/// `Some(reason)` when a limit is hit and the task has been failed instead.
pub(crate) fn charge_recovery(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task: &TaskRow,
    limits: &RecoveryLimits,
) -> Result<Option<&'static str>> {
    let role = super::resolver::recovery_limits_for(tx, task.assignee_agent.as_deref())?;
    let owner: Option<String> = tx
        .query_row("SELECT requester_agent FROM tasks WHERE task_id = ?1", [&task.root_task_id], |r| r.get(0))
        .optional()?
        .flatten();
    let parties = [owner.as_deref(), task.requester_agent.as_deref(), task.assignee_agent.as_deref()];
    let mut budget = root_budget(tx, &parties)?;
    budget = limits.root_budget.map_or(budget, |limit| budget.min(limit));
    let reason = if task.deadline_at_ms.is_some_and(|deadline| ctx.now >= deadline) {
        Some("deadline")
    } else if task.recovery_total + 1 > limits.max_total.min(role.max_total) {
        Some("recovery_budget")
    } else {
        (tree_used(tx, &task.root_task_id)? + 1 > budget).then_some("root_budget")
    };
    if let Some(reason) = reason {
        fail_for(tx, ctx, task, reason)?;
        return Ok(Some(reason));
    }
    tx.execute("UPDATE tasks SET recovery_total = recovery_total + 1 WHERE task_id = ?1", [&task.task_id])?;
    Ok(None)
}

/// The budget of a tree these agents take part in: the operator's ceiling, lowered by any of their roles.
fn root_budget(tx: &Transaction<'_>, agents: &[Option<&str>]) -> rusqlite::Result<i64> {
    let mut budget = super::resolver::root_budget_ceiling(tx)?;
    for agent in agents.iter().flatten() {
        if let Some(limit) = super::resolver::recovery_limits_for(tx, Some(agent))?.root_budget {
            budget = budget.min(limit);
        }
    }
    Ok(budget)
}

/// Tasks made below a root and recoveries spent anywhere in its tree.
fn tree_used(tx: &Transaction<'_>, root: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "SELECT COALESCE(SUM(recovery_total), 0) + COUNT(*) FILTER (WHERE task_id != ?1) FROM tasks WHERE root_task_id = ?1",
        [root],
        |r| r.get(0),
    )
}

/// Ends the tasks past their deadline. The limit a role states now applies to a task made before it.
pub(crate) fn enforce_deadlines(tx: &Transaction<'_>, ctx: &mut Ctx<'_>) -> Result<()> {
    let open: Vec<String> = tx
        .prepare(
            "SELECT task_id FROM tasks WHERE mechanism = 'managed' AND state NOT IN
                ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for id in open {
        let task = read_task(tx, &id)?;
        let created: i64 = tx.query_row("SELECT created_ms FROM tasks WHERE task_id = ?1", [&id], |r| r.get(0))?;
        let mut at = task.deadline_at_ms;
        for agent in [task.requester_agent.as_deref(), task.assignee_agent.as_deref()].into_iter().flatten() {
            if let Some(limit) = super::resolver::policy_for_task(tx, &id, Some(agent))?.limit("task_deadline_ms") {
                at = Some(at.map_or(created + limit, |at| at.min(created + limit)));
            }
        }
        if at.is_some_and(|at| ctx.now >= at) {
            fail_for(tx, ctx, &task, "deadline")?;
        }
    }
    Ok(())
}

/// Whether there is a task a deadline could end.
pub(crate) fn has_deadlines(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM tasks WHERE mechanism = 'managed' AND state NOT IN
              ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
            AND (deadline_at_ms IS NOT NULL
                 OR EXISTS (SELECT 1 FROM policy_snapshots WHERE instr(document_json, 'task_deadline_ms') > 0)))",
        [],
        |r| r.get(0),
    )
}

fn fail_for(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &TaskRow, reason: &'static str) -> Result<()> {
    apply_status(
        tx,
        ctx,
        ApplyStatus {
            task_id: &task.task_id,
            to: TaskState::Failed,
            message: None,
            source: "scheduler",
            event_id: Some(stable_id("evt", &[&task.task_id, "fail", reason])),
            failure_reason: Some(reason),
        },
    )?;
    Ok(())
}

/// A turn ended on a task still `WORKING`. A registered wait makes that valid; without
/// one the task is stalled and gets a bounded, backed-off resume, or fails.
pub(crate) fn turn_ended(
    tx: &Transaction<'_>,
    ctx: &mut Ctx<'_>,
    task_id: &str,
    limits: &RecoveryLimits,
) -> Result<Recovery> {
    let task = read_task(tx, task_id)?;
    if task.state != TaskState::Working || task.mechanism != Mechanism::Managed {
        return Ok(Recovery::NotNeeded);
    }
    if waits::has_active(tx, task_id)? {
        return Ok(Recovery::NotNeeded);
    }
    if standing_by(tx, &task)? {
        park(tx, ctx, &task)?;
        return Ok(Recovery::NotNeeded);
    }
    if super::approval::denied(tx, task_id)? {
        super::approval::stop_after_denial(tx, ctx, task_id)?;
        return Ok(Recovery::NotNeeded);
    }
    let role = super::resolver::recovery_limits_for(tx, task.assignee_agent.as_deref())?;
    if task.stall_consecutive + 1 > limits.max_consecutive.min(role.max_consecutive) {
        fail_for(tx, ctx, &task, "stalled")?;
        return Ok(Recovery::Failed("stalled"));
    }
    if let Some(reason) = charge_recovery(tx, ctx, &task, limits)? {
        return Ok(Recovery::Failed(reason));
    }
    tx.execute("UPDATE tasks SET stall_consecutive = stall_consecutive + 1 WHERE task_id = ?1", [task_id])?;
    let attempt = usize::try_from(task.stall_consecutive).unwrap_or(0);
    let backoff = limits.backoff_ms.get(attempt).or(limits.backoff_ms.last()).copied().unwrap_or(0);
    let counter = task.recovery_total + 1;
    let decision = record_event(
        tx,
        ctx,
        task_id,
        "policy_decision",
        json!({ "decision": "stall_resume", "consecutive": task.stall_consecutive + 1, "total": counter }),
        "scheduler",
        Some(stable_id("evt", &[task_id, "stall_resume", &counter.to_string()])),
        &Remote::default(),
    )?;
    if let Some(event) = decision {
        let mut action = NewAction::new(ActionKind::Wake, ActionPurpose::StallResume, task_id);
        action.trigger_event_id = event.event_id;
        action.effect_key = format!("wake:{task_id}:stall_resume");
        action.effect_mode = EffectMode::Coalesce;
        action.run_after_ms = ctx.now + backoff;
        action.target = json!({ "agent": task.assignee_agent, "thread": task.serving_thread });
        outbox::enqueue(tx, ctx.now, &action)?;
    }
    Ok(Recovery::Resumed)
}

// ---- Reading ---------------------------------------------------------------------

fn history(tx: &Transaction<'_>, task_id: &str, limit: Option<i64>) -> rusqlite::Result<Vec<Message>> {
    let mut stmt = tx.prepare(
        "SELECT payload_json FROM (
            SELECT payload_json, seq FROM task_events WHERE task_id = ?1 AND kind = 'message'
            ORDER BY seq DESC LIMIT ?2) ORDER BY seq",
    )?;
    let rows = stmt
        .query_map(params![task_id, limit.unwrap_or(i64::MAX)], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .filter_map(|payload| serde_json::from_value(payload.get("message")?.clone()).ok())
        .collect())
}

fn artifacts(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<Vec<Artifact>> {
    let mut stmt = tx.prepare(
        "SELECT artifact_id, name, description, parts_json, metadata_json
         FROM task_artifacts WHERE task_id = ?1 ORDER BY created_ms, artifact_id",
    )?;
    let rows = stmt
        .query_map([task_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .map(|(artifact_id, name, description, parts, metadata)| Artifact {
            artifact_id,
            name,
            description,
            parts: serde_json::from_str(&parts).unwrap_or_default(),
            metadata: metadata.and_then(|text| serde_json::from_str(&text).ok()),
            extensions: Vec::new(),
        })
        .collect())
}

pub(crate) fn get_task(
    tx: &Transaction<'_>,
    task_id: &str,
    history_length: Option<i64>,
    include_artifacts: bool,
) -> Result<Task> {
    let row = read_task(tx, task_id)?;
    Ok(to_task(tx, &row, history_length, include_artifacts)?)
}

fn to_task(tx: &Transaction<'_>, row: &TaskRow, history_length: Option<i64>, include_artifacts: bool) -> rusqlite::Result<Task> {
    // Only where the work goes, or should have gone, beyond this task.
    let chain = super::chains::outcome(tx, &row.task_id)?
        .filter(|found| found.tail != row.task_id || found.reason.as_deref().is_some_and(|why| why.starts_with("routing:")))
        .map(|found| json!({ "state": found.state.as_str(), "lastTaskId": found.tail, "reason": found.reason }));
    Ok(Task {
        id: row.task_id.clone(),
        context_id: row.context_id.clone(),
        status: TaskStatus {
            state: row.state,
            message: row.status_message.clone(),
            timestamp: rfc3339(row.state_changed_ms),
        },
        artifacts: if include_artifacts { artifacts(tx, &row.task_id)? } else { Vec::new() },
        history: match history_length {
            Some(0) => Vec::new(),
            other => history(tx, &row.task_id, other)?,
        },
        metadata: json!({
            "grimoire.mechanism": row.mechanism.as_str(),
            "grimoire.servingThread": row.serving_thread,
            "grimoire.requesterThread": row.requester_thread,
            "grimoire.requester": row.requester_agent,
            "grimoire.assignee": row.assignee_agent,
            "grimoire.rootTaskId": row.root_task_id,
            "grimoire.workflowId": row.workflow_id,
            "grimoire.failureReason": row.failure_reason,
            "grimoire.held": row.hold_reason,
            "grimoire.chain": chain,
        }),
    })
}

#[derive(Default)]
pub(crate) struct TaskFilter {
    pub context_id: Option<String>,
    pub state: Option<TaskState>,
    pub requester_agent: Option<String>,
    pub assignee_agent: Option<String>,
    pub serving_thread: Option<String>,
    /// Limit to what this agent may see: tasks it is party to, and the trees under tasks it owns.
    pub visible_to: Option<String>,
    pub page_size: Option<i64>,
    pub page_token: Option<String>,
}

pub(crate) struct TaskPage {
    pub tasks: Vec<Task>,
    pub next_page_token: String,
}

/// A2A `ListTasks`: newest status first, cursor pages of 1..=100 (default 50).
pub(crate) fn list_tasks(tx: &Transaction<'_>, filter: &TaskFilter, include_artifacts: bool) -> Result<TaskPage> {
    let size = filter.page_size.unwrap_or(50).clamp(1, 100);
    let (cursor_ms, cursor_id) = match filter.page_token.as_deref() {
        None | Some("") => (i64::MAX, String::from("\u{10FFFF}")),
        Some(token) => {
            let (ms, id) = token.split_once(':').ok_or(A2aError::Invalid("pageToken"))?;
            (ms.parse::<i64>().map_err(|_| A2aError::Invalid("pageToken"))?, id.to_owned())
        }
    };
    let mut stmt = tx.prepare(&format!(
        "SELECT {TASK_COLUMNS} FROM tasks
         WHERE (?1 IS NULL OR context_id = ?1) AND (?2 IS NULL OR state = ?2)
           AND (?3 IS NULL OR requester_agent = ?3) AND (?4 IS NULL OR assignee_agent = ?4)
           AND (?5 IS NULL OR serving_thread = ?5)
           AND (state_changed_ms < ?6 OR (state_changed_ms = ?6 AND task_id < ?7))
           AND (?9 IS NULL OR requester_agent = ?9 OR assignee_agent = ?9 OR workflow_owner = ?9
                OR root_task_id IN (SELECT task_id FROM tasks
                                     WHERE requester_agent = ?9 OR assignee_agent = ?9 OR workflow_owner = ?9))
         ORDER BY state_changed_ms DESC, task_id DESC LIMIT ?8"
    ))?;
    let mut rows = stmt
        .query_map(
            params![
                filter.context_id,
                filter.state.map(TaskState::as_str),
                filter.requester_agent,
                filter.assignee_agent,
                filter.serving_thread,
                cursor_ms,
                cursor_id,
                size + 1,
                filter.visible_to,
            ],
            task_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = i64::try_from(rows.len()).unwrap_or(0) > size;
    rows.truncate(usize::try_from(size).unwrap_or(50));
    let next_page_token = match (more, rows.last()) {
        (true, Some(last)) => format!("{}:{}", last.state_changed_ms, last.task_id),
        _ => String::new(),
    };
    let tasks = rows
        .iter()
        .map(|row| to_task(tx, row, Some(0), include_artifacts))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(TaskPage { tasks, next_page_token })
}
