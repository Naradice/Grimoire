//! A task whose run waits for a person to allow an operation is `AUTH_REQUIRED`.
//!
//! The approval itself stays where it is (`local_inbox`). Each request and its end are recorded on the
//! task in the transaction that opens, answers or closes it, and the task's state is then brought into
//! line by `reconcile`. Where the state cannot move yet, the records stay and the worker tries again.
//! A waiting period runs from the first open request of a task to the moment it has none; the person
//! gets one notice for each. Nothing here allows, denies or retries an operation.
//! What is kept and told of the operation is the kind and the program or tool name, never the request
//! itself: that can hold secrets, and the person reads it where they answer it.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::decider::PolicyDecider;
use super::endpoint::now_ms;
use super::ids::stable_id;
use super::lineage;
use super::manager::{self, ApplyStatus, Ctx, Remote, TaskRow};
use super::outbox::{self, ActionKind, ActionPurpose, NewAction};
use super::model::{Message, Part, Role, TaskState, rfc3339};
use crate::events::DurableEvent;
use crate::runs::Runs;

/// The source of the changes made here.
pub(crate) const SOURCE: &str = "core:approval";

/// The thread key of the person's notice for a request, which no real thread has.
pub(crate) const NOTICE_THREAD: &str = "a2a-notice:approval:";

/// Whether the task `t` is in a state set here: an agent can declare `AUTH_REQUIRED` itself, and that is
/// not this module's to take back.
macro_rules! set_here {
    () => {
        "(SELECT s.source FROM task_events s WHERE s.task_id = t.task_id AND s.kind = 'status_update'
            ORDER BY s.seq DESC LIMIT 1) = 'core:approval'"
    };
}

/// The open requests, each with the `approval_wait` record that put it on a task. From the requests'
/// side, of which there are few.
macro_rules! open_waits {
    () => {
        "local_inbox q CROSS JOIN task_events e
            ON e.kind = 'approval_wait' AND json_extract(e.payload_json, '$.questionId') = q.external_id
          WHERE q.kind = 'approval' AND q.status = 'open' AND q.closed = 0"
    };
}

/// Whether a task is still being worked on: `WORKING`, or held up by one of these requests. An external
/// agent's `AUTH_REQUIRED` is not. `t` names the tasks table.
pub(crate) const BUSY: &str = concat!(
    "(t.state = 'TASK_STATE_WORKING' OR (t.state = 'TASK_STATE_AUTH_REQUIRED' AND ",
    set_here!(),
    "))"
);

/// The requests of a task that are still open, oldest first, as their `approval_wait` records.
fn open_requests(tx: &Connection, task_id: &str) -> rusqlite::Result<Vec<Value>> {
    let asked: Vec<String> = tx
        .prepare(concat!("SELECT e.payload_json FROM ", open_waits!(), " AND e.task_id = ?1 ORDER BY e.seq"))?
        .query_map([task_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(asked.iter().filter_map(|text| serde_json::from_str(text).ok()).collect())
}

pub(crate) fn waiting(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    Ok(!open_requests(tx, task_id)?.is_empty())
}

/// Whether the task is `AUTH_REQUIRED` because of a request, answered since or not.
pub(crate) fn held(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        concat!(
            "SELECT EXISTS (SELECT 1 FROM tasks t WHERE t.task_id = ?1 AND t.state = 'TASK_STATE_AUTH_REQUIRED' AND ",
            set_here!(),
            ")"
        ),
        [task_id],
        |r| r.get(0),
    )
}

/// Whether an open request is what keeps the task from working.
pub(crate) fn holds(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    Ok(held(tx, task_id)? && waiting(tx, task_id)?)
}

/// The tasks whose state is out of line with their requests.
const OUT_OF_LINE: &str = concat!(
    "SELECT e.task_id FROM ", open_waits!(), " AND EXISTS (SELECT 1 FROM tasks t WHERE t.task_id = e.task_id
        AND t.state = 'TASK_STATE_WORKING')
     UNION SELECT t.task_id FROM tasks t WHERE t.state = 'TASK_STATE_AUTH_REQUIRED' AND ", set_here!(), "
        AND NOT EXISTS (SELECT 1 FROM ", open_waits!(), " AND e.task_id = t.task_id)"
);

pub(crate) fn has_work(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    let out_of_line: bool = tx.query_row(&format!("SELECT EXISTS ({OUT_OF_LINE})"), [], |r| r.get(0))?;
    Ok(out_of_line || !left_denied(tx)?.is_empty())
}

/// The tasks a refusal stands on that nothing is left to judge: still `WORKING` with no run, wake or
/// delegated piece of their own to come, after a turn of the assignee was already judged. A turn that
/// was not a wake, such as a chat on the same thread, ends like this. Read from the database, so a
/// restart loses nothing.
pub(crate) fn left_denied(tx: &Transaction<'_>) -> rusqlite::Result<Vec<String>> {
    let idle: Vec<String> = tx
        .prepare(
            "WITH asked AS (SELECT task_id, json_extract(payload_json, '$.threadId') AS thread FROM task_events
                  WHERE kind = 'approval_wait')
             SELECT t.task_id FROM tasks t
              WHERE t.state = 'TASK_STATE_WORKING' AND t.mechanism = 'managed'
                AND EXISTS (SELECT 1 FROM task_events e WHERE e.task_id = t.task_id AND e.kind = 'approval_resolved'
                      AND json_extract(e.payload_json, '$.outcome') = 'denied')
                AND EXISTS (SELECT 1 FROM wake_dispatches d WHERE d.task_id = t.task_id AND d.agent_id = t.assignee_agent
                      AND d.settled_ms IS NOT NULL)
                AND NOT EXISTS (SELECT 1 FROM wake_dispatches d WHERE d.task_id = t.task_id AND d.agent_id = t.assignee_agent
                      AND d.settled_ms IS NULL AND d.status IN ('created', 'attempted', 'started', 'completed'))
                AND NOT EXISTS (SELECT 1 FROM scheduler_actions a WHERE a.task_id = t.task_id
                      AND a.status IN ('pending', 'claimed', 'executing') AND a.purpose != 'stall_resume'
                      AND json_extract(a.target_json, '$.agent') = t.assignee_agent)
                AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.status IN ('queued', 'running')
                      AND (r.thread_id = t.serving_thread OR r.thread_id IN (SELECT thread FROM asked WHERE asked.task_id = t.task_id)))
                AND NOT EXISTS (SELECT 1 FROM background_tasks b JOIN provider_sessions p ON p.id = b.session_id
                      WHERE b.status = 'running'
                        AND p.thread_id IN (SELECT thread FROM asked WHERE asked.task_id = t.task_id))
                AND NOT EXISTS (SELECT 1 FROM a2a_resumed x WHERE x.task_id = t.task_id)
                AND NOT EXISTS (SELECT 1 FROM a2a_background x WHERE x.task_id = t.task_id)
                AND NOT EXISTS (SELECT 1 FROM tasks c WHERE c.requester_agent = t.assignee_agent
                      AND c.root_task_id = t.root_task_id AND c.task_id != t.task_id
                      AND c.state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED'))",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut left = Vec::new();
    for task_id in idle {
        if denied(tx, &task_id)?
            && !super::waits::has_active(tx, &task_id)?
            && !super::human::has_open(tx, &task_id)?
            && !crate::task_waits::turn_is_waiting(tx, &task_id)?
        {
            left.push(task_id);
        }
    }
    Ok(left)
}

/// Brings into line what could not be moved when its request opened or closed, or has moved since: a
/// reply took a task back to work while a request was still open.
pub(crate) fn sweep(runs: &Runs) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        let tasks: Vec<String> = tx
            .prepare(OUT_OF_LINE)?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut feed = Vec::new();
        for task_id in tasks {
            feed.extend(apart(tx, |ctx| reconcile(tx, ctx, &task_id))?);
        }
        Ok::<_, rusqlite::Error>(((), feed))
    })
}

/// `WORKING` with a request open is `AUTH_REQUIRED`; `AUTH_REQUIRED` set here with none is `WORKING`.
fn reconcile(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str) -> Result<(), manager::A2aError> {
    let task = manager::read_task(tx, task_id)?;
    let open = open_requests(tx, task_id)?;
    match open.first() {
        Some(request) if task.state == TaskState::Working => {
            // What the task last said, to be said again once nothing is waited for.
            manager::record_event(
                tx,
                ctx,
                task_id,
                "approval_held",
                json!({ "period": request["period"], "previous": task.status_message }),
                SOURCE,
                None,
                &Remote::default(),
            )?;
            change(tx, ctx, task_id, TaskState::AuthRequired, Some(describe(request)))?;
        }
        Some(request) if held(tx, task_id)? => set_message(tx, task_id, &describe(request))?,
        None if held(tx, task_id)? => release(tx, ctx, &task)?,
        _ => {}
    }
    Ok(())
}

/// The period's notice, while it lasts: the thread that asked, and what to say.
pub(crate) fn notice(tx: &Connection, task_id: &str, period: &str) -> rusqlite::Result<Option<(String, String)>> {
    let open = open_requests(tx, task_id)?;
    let Some(request) = open.iter().find(|request| request["period"] == period) else { return Ok(None) };
    let said = describe(request).parts.first().and_then(|part| serde_json::to_value(part).ok());
    Ok(Some((
        request["threadId"].as_str().unwrap_or_default().to_owned(),
        said.and_then(|part| part["text"].as_str().map(str::to_owned)).unwrap_or_default(),
    )))
}

/// Whether a request of the waiting period `period` is still open.
pub(crate) fn period_open(tx: &Connection, period: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        concat!("SELECT EXISTS (SELECT 1 FROM ", open_waits!(), " AND json_extract(e.payload_json, '$.period') = ?1)"),
        [period],
        |r| r.get(0),
    )
}

/// Whether a message from `source`, not the assignee, gives the work anew: an instruction or a request to
/// revise, or whatever a person says without calling it something else (an answer included).
pub(crate) fn gives_new_work(message: &Message, source: &str) -> bool {
    let intent = message.metadata.as_ref().and_then(|metadata| metadata.get("grimoire.intent")).and_then(Value::as_str);
    match intent {
        Some("instruction" | "revision_request") => true,
        None | Some("answer") => source == "human",
        _ => false,
    }
}

/// Whether a person's refusal still stands. Three things lift one, each recorded after it:
/// a message that gives the work anew, another agent becoming the assignee, and the person allowing the
/// same request when it is asked again, by the run that was refused or one the task was woken for.
/// Nothing else does: not a change of state, a report, a chat on the thread, or another operation allowed.
pub(crate) fn refusal_stands(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_events d
          WHERE d.task_id = ?1 AND d.kind = 'approval_resolved' AND json_extract(d.payload_json, '$.outcome') = 'denied'
            AND NOT EXISTS (SELECT 1 FROM task_events e WHERE e.task_id = ?1 AND e.seq > d.seq AND (
                (e.kind = 'message' AND json_extract(e.payload_json, '$.newWork'))
                OR (e.kind = 'reassigned' AND json_extract(e.payload_json, '$.assignee') IS NOT NULL
                    AND json_extract(e.payload_json, '$.assignee') IS NOT json_extract(e.payload_json, '$.previousAssignee'))
                OR (e.kind = 'approval_resolved' AND json_extract(e.payload_json, '$.outcome') IN ('allowed', 'answered')
                    AND EXISTS (SELECT 1 FROM task_events w
                          JOIN local_inbox again ON again.external_id = json_extract(w.payload_json, '$.questionId')
                          JOIN local_inbox refused ON refused.external_id = json_extract(d.payload_json, '$.questionId')
                         WHERE w.task_id = ?1 AND w.kind = 'approval_wait' AND w.seq > d.seq
                           AND again.external_id = json_extract(e.payload_json, '$.questionId')
                           AND again.question = refused.question
                           -- Not one an ordinary chat on the thread asked.
                           AND (again.run_id = refused.run_id OR EXISTS (SELECT 1 FROM wake_dispatches x
                                 JOIN workflow_operations o ON o.operation_id = x.dispatch_id AND o.action = 'start_run'
                                WHERE x.task_id = ?1 AND o.subject_id = again.run_id)))))))",
        [task_id],
        |r| r.get(0),
    )
}

/// Whether a refusal stands and no request is open.
pub(crate) fn denied(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    Ok(refusal_stands(tx, task_id)? && !waiting(tx, task_id)?)
}

/// Whether the task waits for input because a denied turn was stopped, and not for a question. Stays so
/// whatever else runs meanwhile, until the task moves or its assignee asks something itself.
pub(crate) fn stopped_by_denial(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    let source: Option<String> = tx
        .query_row(
            "SELECT e.source FROM task_events e JOIN tasks t ON t.task_id = e.task_id
              WHERE e.task_id = ?1 AND e.kind = 'status_update' AND t.state = 'TASK_STATE_INPUT_REQUIRED'
                AND json_extract(e.payload_json, '$.to') = 'TASK_STATE_INPUT_REQUIRED'
              ORDER BY e.seq DESC LIMIT 1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(source.as_deref() == Some(SOURCE))
}

/// The turn that was denied ended without a report. Resuming it would give the same brief and so
/// ask the same again: the task waits for whoever asked for it to decide.
pub(crate) fn stop_after_denial(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str) -> Result<(), manager::A2aError> {
    let said = "A person denied a permission request of this task. The assignee ended its turn without a report and \
                is not resumed automatically. Do not retry the same operation or work around it.";
    let message = Message {
        message_id: stable_id("msg", &["approval_denied", task_id, &ctx.now.to_string()]),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts: vec![Part::text(said)],
        metadata: None,
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    };
    // A resume decided before the refusal would ask the same again.
    outbox::drop_stall_resume(tx, task_id, "denied", ctx.now)?;
    change(tx, ctx, task_id, TaskState::InputRequired, Some(message))
}

/// How the last request of a task to end did so.
pub(crate) fn last_outcome(tx: &Connection, task_id: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT json_extract(payload_json, '$.outcome') FROM task_events
          WHERE task_id = ?1 AND kind = 'approval_resolved' ORDER BY seq DESC LIMIT 1",
        [task_id],
        |r| r.get(0),
    )
    .optional()
}

fn describe(request: &Value) -> Message {
    let text = |name: &str| request[name].as_str().unwrap_or("unknown");
    let question = text("questionId");
    let said = format!(
        "Waiting for a person's permission approval (auth required): {}. Requested {} by run {} (request {question}). \
         An agent cannot approve this. A person allows or denies it in the chat of thread {}; \
         answering a task notice does not approve it.",
        text("subject"),
        rfc3339(request["requestedAtMs"].as_i64().unwrap_or(0)),
        text("runId"),
        text("threadId"),
    );
    Message {
        message_id: stable_id("msg", &["approval", question]),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts: vec![Part::text(&said)],
        metadata: None,
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    }
}

fn set_message(tx: &Transaction<'_>, task_id: &str, message: &Message) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE tasks SET status_message_json = ?2 WHERE task_id = ?1",
        params![task_id, serde_json::to_string(message).unwrap_or_default()],
    )
    .map(drop)
}

fn change(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str, to: TaskState, message: Option<Message>,
) -> Result<(), manager::A2aError> {
    manager::apply_status(
        tx,
        ctx,
        ApplyStatus { task_id, to, message, source: SOURCE, event_id: None, failure_reason: None },
    )
    .map(drop)
}

/// Runs `step` so that its failure loses nothing but its own changes: the request the person has to
/// see, or their answer to it, is kept whatever becomes of the task.
fn apart(
    tx: &Transaction<'_>,
    step: impl FnOnce(&mut Ctx<'_>) -> Result<(), manager::A2aError>,
) -> rusqlite::Result<Vec<DurableEvent>> {
    let mut ctx = Ctx::new(now_ms(), &PolicyDecider);
    tx.execute_batch("SAVEPOINT approval")?;
    let done = step(&mut ctx);
    if let Err(error) = &done {
        // A thread busy with another task is waited for; the next pass tries again.
        if !matches!(error, manager::A2aError::ThreadBusy) {
            eprintln!("Could not show a permission request on its task: {error:?}");
        }
        tx.execute_batch("ROLLBACK TO approval")?;
    }
    tx.execute_batch("RELEASE approval")?;
    Ok(if done.is_ok() { ctx.feed } else { Vec::new() })
}

/// The run `run_id` has just asked for permission, as `question`.
pub(crate) fn opened(
    tx: &Transaction<'_>, run_id: &str, question: &str, subject: Option<&str>,
) -> rusqlite::Result<Vec<DurableEvent>> {
    let task = match lineage::worked_by_run(tx, run_id) {
        Ok(Some(task)) if !crate::attempts::is_attempt(tx, &task.task_id)? => task,
        _ => return Ok(Vec::new()),
    };
    let mut feed = apart(tx, |ctx| crate::a2a_service::note_started(tx, ctx, &task))?;
    // Recorded and told whatever state the task is in: a person has to answer either way.
    feed.extend(apart(tx, |ctx| record_request(tx, ctx, &task.task_id, run_id, question, subject))?);
    feed.extend(apart(tx, |ctx| reconcile(tx, ctx, &task.task_id))?);
    Ok(feed)
}

fn record_request(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task_id: &str, run_id: &str, question: &str, subject: Option<&str>,
) -> Result<(), manager::A2aError> {
    let current = open_requests(tx, task_id)?.first().and_then(|request| request["period"].as_str().map(str::to_owned));
    let period = current.clone().unwrap_or_else(|| question.to_owned());
    let thread: String = tx.query_row("SELECT thread_id FROM runs WHERE id = ?1", [run_id], |r| r.get(0))?;
    let event = manager::record_event(
        tx,
        ctx,
        task_id,
        "approval_wait",
        json!({
            "questionId": question,
            "runId": run_id,
            "threadId": thread,
            "subject": subject.unwrap_or("an operation (see the request for what it is)"),
            "requestedAtMs": ctx.now,
            "period": period,
        }),
        SOURCE,
        Some(stable_id("evt", &["approval_wait", question])),
        &Remote::default(),
    )?;
    if let Some(event) = event.filter(|_| current.is_none()) {
        let mut told = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, task_id);
        told.trigger_event_id = event.event_id;
        told.effect_key = format!("escalate:{task_id}:approval:{period}");
        told.target = json!({ "to": "person", "reason": "auth_required", "detail": { "approval": period } });
        outbox::enqueue(tx, ctx.now, &told)?;
    }
    Ok(())
}

/// `question` was answered (`outcome` is what was chosen), or its run ended without an answer.
pub(crate) fn closed(tx: &Transaction<'_>, question: &str, outcome: &str) -> rusqlite::Result<Vec<DurableEvent>> {
    let asked: Option<(String, String)> = tx
        .query_row(
            "SELECT task_id, payload_json FROM task_events WHERE event_id = ?1",
            [stable_id("evt", &["approval_wait", question])],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((task_id, request)) = asked else { return Ok(Vec::new()) };
    let request: Value = serde_json::from_str(&request).unwrap_or(Value::Null);
    let mut feed = apart(tx, |ctx| {
        let waited = ctx.now - request["requestedAtMs"].as_i64().unwrap_or(ctx.now);
        manager::record_event(
            tx,
            ctx,
            &task_id,
            "approval_resolved",
            json!({ "questionId": question, "runId": request["runId"], "outcome": outcome, "waitedMs": waited }),
            SOURCE,
            Some(stable_id("evt", &["approval_resolved", question])),
            &Remote::default(),
        )?;
        Ok(())
    })?;
    feed.extend(apart(tx, |ctx| reconcile(tx, ctx, &task_id))?);
    Ok(feed)
}

/// Takes a task that waits here back to work: nothing is open any more, or the assignee itself has
/// reported on it, so it is not held up.
pub(crate) fn release(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &TaskRow) -> Result<(), manager::A2aError> {
    let previous: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.previous') FROM task_events
              WHERE task_id = ?1 AND kind = 'approval_held'
              ORDER BY seq DESC LIMIT 1",
            [&task.task_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let previous = previous.and_then(|text| serde_json::from_str::<Message>(&text).ok());
    change(tx, ctx, &task.task_id, TaskState::Working, previous)
}

/// What a canceled task that had asked for permission says: who canceled it, and what became of the
/// last request. No reason is passed to Core with a cancellation, and none is made up.
pub(crate) fn canceled_note(tx: &Transaction<'_>, task_id: &str, source: &str) -> rusqlite::Result<Option<Message>> {
    let last: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.questionId') FROM task_events
              WHERE task_id = ?1 AND kind = 'approval_wait' ORDER BY seq DESC LIMIT 1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(question) = last else { return Ok(None) };
    let outcome: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.outcome') FROM task_events WHERE event_id = ?1",
            [stable_id("evt", &["approval_resolved", &question])],
            |r| r.get(0),
        )
        .optional()?;
    let by = match source {
        "" => "unknown".to_owned(),
        "person" | "human" => "a person".to_owned(),
        other => other.to_owned(),
    };
    let request = match outcome.as_deref() {
        Some("allowed") => "was allowed".to_owned(),
        Some("denied") => "was denied".to_owned(),
        Some("answered") => "was answered".to_owned(),
        _ => "was not answered".to_owned(),
    };
    let mut message = describe(&json!({ "questionId": question }));
    message.message_id = stable_id("msg", &["approval_canceled", task_id]);
    message.parts = vec![Part::text(&format!(
        "Canceled. Requested by: {by}. Reason: not recorded. Its last permission request ({question}) {request}."
    ))];
    Ok(Some(message))
}
