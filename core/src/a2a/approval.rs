//! A task whose run waits for a person to allow an operation is `AUTH_REQUIRED`.
//!
//! The approval itself stays where it is (`local_inbox`); this only mirrors it onto the task, in the
//! same transaction that opens, answers or closes it. Nothing here allows, denies or retries anything.
//! What is kept and told of the operation is the kind and the program or tool name, never the request
//! itself: that can hold secrets, and the person reads it where they answer it.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};

use super::decider::PolicyDecider;
use super::endpoint::now_ms;
use super::ids::stable_id;
use super::lineage;
use super::manager::{self, ApplyStatus, Ctx, Remote, TaskRow};
use super::model::{Message, Part, Role, TaskState, rfc3339};
use crate::events::DurableEvent;

/// The source of the changes made here.
pub(crate) const SOURCE: &str = "core:approval";

/// The thread key of the person's notice for a request, which no real thread has.
pub(crate) const NOTICE_THREAD: &str = "a2a-notice:approval:";

/// Whether a task is still being worked on: `WORKING`, or held up by one of these requests. An external
/// agent's `AUTH_REQUIRED` is not. `t` names the tasks table.
pub(crate) const BUSY: &str = "(t.state = 'TASK_STATE_WORKING' OR (t.state = 'TASK_STATE_AUTH_REQUIRED'
    AND EXISTS (SELECT 1 FROM task_events e WHERE e.task_id = t.task_id AND e.kind = 'approval_wait')))";

/// The requests of a task that are still open, oldest first, as their `approval_wait` payloads.
fn open_requests(tx: &Connection, task_id: &str) -> rusqlite::Result<Vec<Value>> {
    let asked: Vec<String> = tx
        .prepare("SELECT payload_json FROM task_events WHERE task_id = ?1 AND kind = 'approval_wait' ORDER BY seq")?
        .query_map([task_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut open = Vec::new();
    for payload in asked.iter().filter_map(|text| serde_json::from_str::<Value>(text).ok()) {
        let still: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM local_inbox WHERE external_id = ?1 AND status = 'open' AND closed = 0)",
            [payload["questionId"].as_str().unwrap_or_default()],
            |r| r.get(0),
        )?;
        if still {
            open.push(payload);
        }
    }
    Ok(open)
}

/// Whether the state the task is in was set here. An agent can declare `AUTH_REQUIRED` itself, and that
/// is not this module's to take back.
fn ours(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    let source: Option<String> = tx
        .query_row(
            "SELECT source FROM task_events WHERE task_id = ?1 AND kind = 'status_update' ORDER BY seq DESC LIMIT 1",
            [task_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(source.as_deref() == Some(SOURCE))
}

pub(crate) fn waiting(tx: &Connection, task_id: &str) -> rusqlite::Result<bool> {
    Ok(!open_requests(tx, task_id)?.is_empty())
}

/// Whether the run of `question` still has a request open: its notice is still wanted.
pub(crate) fn notice_wanted(tx: &Connection, question: &str) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM local_inbox q JOIN local_inbox o ON o.run_id = q.run_id
          WHERE q.external_id = ?1 AND o.kind = 'approval' AND o.status = 'open' AND o.closed = 0)",
        [question],
        |r| r.get(0),
    )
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
        eprintln!("Could not show a permission request on its task: {error:?}");
        tx.execute_batch("ROLLBACK TO approval")?;
    }
    tx.execute_batch("RELEASE approval")?;
    Ok(if done.is_ok() { ctx.feed } else { Vec::new() })
}

/// The run `run_id` has just asked for permission, as `question`.
pub(crate) fn opened(
    tx: &Transaction<'_>, run_id: &str, question: &str, subject: Option<&str>,
) -> rusqlite::Result<Vec<DurableEvent>> {
    apart(tx, |ctx| {
        let Some(task) = lineage::worked_by_run(tx, run_id)? else { return Ok(()) };
        if crate::attempts::is_attempt(tx, &task.task_id)? {
            return Ok(());
        }
        crate::a2a_service::note_started(tx, ctx, &task)?;
        let task = manager::read_task(tx, &task.task_id)?;
        // A task waiting for something else already stays as it is.
        let entered = task.state == TaskState::Working;
        if !entered && !(task.state == TaskState::AuthRequired && ours(tx, &task.task_id)?) {
            return Ok(());
        }
        let thread: String = tx.query_row("SELECT thread_id FROM runs WHERE id = ?1", [run_id], |r| r.get(0))?;
        let request = json!({
            "questionId": question,
            "runId": run_id,
            "threadId": thread,
            "subject": subject.unwrap_or("an operation (see the request for what it is)"),
            "requestedAtMs": ctx.now,
            "entered": entered,
            // What the task last said, to be said again once nothing is waited for.
            "previous": if entered { serde_json::to_value(&task.status_message).unwrap_or(Value::Null) } else { Value::Null },
        });
        manager::record_event(
            tx,
            ctx,
            &task.task_id,
            "approval_wait",
            request.clone(),
            SOURCE,
            Some(stable_id("evt", &["approval_wait", question])),
            &Remote::default(),
        )?;
        if entered {
            change(tx, ctx, &task.task_id, TaskState::AuthRequired, Some(describe(&request)))?;
        }
        Ok(())
    })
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
    apart(tx, |ctx| {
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
        let task = manager::read_task(tx, &task_id)?;
        if task.state != TaskState::AuthRequired || !ours(tx, &task_id)? {
            return Ok(());
        }
        match open_requests(tx, &task_id)?.first() {
            Some(next) => set_message(tx, &task_id, &describe(next))?,
            None => release(tx, ctx, &task)?,
        }
        Ok(())
    })
}

/// Takes a task that waits here back to work: nothing is open any more, or the assignee itself has
/// reported on it, so it is not held up.
pub(crate) fn release(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &TaskRow) -> Result<(), manager::A2aError> {
    let previous: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.previous') FROM task_events
              WHERE task_id = ?1 AND kind = 'approval_wait' AND json_extract(payload_json, '$.entered')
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
    let answer: Option<String> = tx
        .query_row("SELECT answer FROM local_inbox WHERE external_id = ?1", [&question], |r| r.get(0))
        .optional()?
        .flatten();
    let by = match source {
        "" => "unknown".to_owned(),
        "person" | "human" => "a person".to_owned(),
        other => other.to_owned(),
    };
    let request = match answer.as_deref() {
        Some("allow") => "was allowed".to_owned(),
        Some("deny") => "was denied".to_owned(),
        Some(other) => format!("was answered '{}'", other.chars().take(40).collect::<String>()),
        None => "was not answered".to_owned(),
    };
    let mut message = describe(&json!({ "questionId": question }));
    message.message_id = stable_id("msg", &["approval_canceled", task_id]);
    message.parts = vec![Part::text(&format!(
        "Canceled. Requested by: {by}. Reason: not recorded. Its last permission request ({question}) {request}."
    ))];
    Ok(Some(message))
}
