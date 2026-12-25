//! Keeps each task given to a remote agent and the agent's own record of it in step.
//!
//! One task is handled by one thread at a time, in this order: cancel it over there if it ended
//! here; settle a send whose fate is unknown, by reading; send the next queued message; read the
//! task. Every answer is applied through the Task Manager, so notification, wake and routing are
//! the ones a local agent's reports get.

use super::client::{CallError, HttpRemote, Remote};
use super::{Peer, RemoteAgent, read};
use crate::a2a::decider::PolicyDecider;
use crate::a2a::ids::stable_id;
use crate::a2a::manager::{self, A2aError, ApplyStatus, Ctx, TaskRow};
use crate::a2a::model::{Artifact, Message, Part, Role, TaskState};
use crate::a2a::outbox::{self, ActionKind, ActionPurpose, NewAction};
use crate::a2a::state::allowed;
use crate::runs::Runs;
use crate::{AppState, a2a_service};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const FIRST_INTERVAL_MS: i64 = 1_000;
const MAX_INTERVAL_MS: i64 = 30_000;
/// How long after a send of unknown fate before the agent not having it means anything.
const UNKNOWN_GRACE_MS: i64 = 60_000;
/// Unreachable this long, a person is told; unreachable that long, the task fails.
const ALERT_AFTER_MS: i64 = 60 * 60 * 1000;
const GIVE_UP_AFTER_MS: i64 = 24 * 60 * 60 * 1000;
/// No remote task stays open longer, whatever the agent says about it.
const MAX_AGE_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_CANCEL_ATTEMPTS: i64 = 8;
const MAX_TEXT_CHARS: usize = 16_000;
const MAX_ARTIFACT_BYTES: usize = 1024 * 1024;
const MAX_ARTIFACTS: usize = 64;
const MAX_WORKERS: usize = 8;
const RESUBSCRIBE_AFTER: Duration = Duration::from_secs(15);

fn now_ms() -> i64 {
    crate::a2a::endpoint::now_ms()
}

#[derive(Clone, Debug)]
struct Row {
    task_id: String,
    agent_id: String,
    remote_task_id: Option<String>,
    context_id: Option<String>,
    remote_state: Option<String>,
    status_key: Option<String>,
    interval_ms: i64,
    next_poll_ms: i64,
    failing_since_ms: Option<i64>,
    alerted: bool,
    cancel_attempts: i64,
    created_ms: i64,
    peer_json: String,
    detached: Option<String>,
}

impl Row {
    /// Whom the task was given to.
    fn peer(&self) -> Result<Peer, A2aError> {
        serde_json::from_str(&self.peer_json).map_err(|_| A2aError::Invalid("peer"))
    }
}

#[derive(Clone, Debug)]
struct Send {
    event_id: String,
    message_id: String,
    state: String,
    attempts: i64,
    next_attempt_ms: i64,
    created_ms: i64,
    context_id: Option<String>,
    started_ms: Option<i64>,
}

fn tx<T>(runs: &Runs, change: impl FnOnce(&Transaction<'_>, &mut Ctx<'_>) -> Result<T, A2aError>) -> Result<T, A2aError> {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now_ms(), &PolicyDecider);
        let value = change(tx, &mut ctx)?;
        Ok((value, ctx.feed))
    })
}

fn row_of(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Option<Row>> {
    tx.query_row(
        "SELECT task_id, agent_id, remote_task_id, context_id, remote_state, status_key, interval_ms,
                next_poll_ms, failing_since_ms, alerted, cancel_attempts, created_ms, peer_json, detached
           FROM remote_tasks WHERE task_id = ?1 AND closed = 0",
        [task],
        |r| {
            Ok(Row {
                task_id: r.get(0)?,
                agent_id: r.get(1)?,
                remote_task_id: r.get(2)?,
                context_id: r.get(3)?,
                remote_state: r.get(4)?,
                status_key: r.get(5)?,
                interval_ms: r.get(6)?,
                next_poll_ms: r.get(7)?,
                failing_since_ms: r.get(8)?,
                alerted: r.get(9)?,
                cancel_attempts: r.get(10)?,
                created_ms: r.get(11)?,
                peer_json: r.get(12)?,
                detached: r.get(13)?,
            })
        },
    )
    .optional()
}

/// The sends not finished with, oldest first.
fn open_sends(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<Vec<Send>> {
    tx.prepare(
        "SELECT event_id, message_id, state, attempts, next_attempt_ms, created_ms, context_id, started_ms
           FROM remote_sends
          WHERE task_id = ?1 AND state IN ('pending', 'sending', 'unknown') ORDER BY rowid",
    )?
    .query_map([task], |r| {
        Ok(Send {
            event_id: r.get(0)?,
            message_id: r.get(1)?,
            state: r.get(2)?,
            attempts: r.get(3)?,
            next_attempt_ms: r.get(4)?,
            created_ms: r.get(5)?,
            context_id: r.get(6)?,
            started_ms: r.get(7)?,
        })
    })?
    .collect()
}

pub(crate) fn due(runs: &Runs, now: i64) -> rusqlite::Result<Vec<String>> {
    runs.with_transaction(|tx| {
        let ids = tx
            .prepare(
                "SELECT t.task_id FROM remote_tasks t WHERE t.closed = 0 AND (t.next_poll_ms <= ?1 OR EXISTS
                   (SELECT 1 FROM remote_sends s WHERE s.task_id = t.task_id AND s.state = 'pending' AND s.next_attempt_ms <= ?1)
                   -- Ended or detached here and not yet dealt with over there: at once.
                   OR (t.winding = 0 AND (t.detached IS NOT NULL OR EXISTS
                       (SELECT 1 FROM tasks k WHERE k.task_id = t.task_id AND k.state IN
                       ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')))))
                  ORDER BY t.next_poll_ms LIMIT 64",
            )?
            .query_map([now], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        Ok::<_, rusqlite::Error>((ids, Vec::new()))
    })
}

fn set_send(tx: &Transaction<'_>, event: &str, state: &str, error: Option<&str>) -> rusqlite::Result<()> {
    tx.execute("UPDATE remote_sends SET state = ?2, last_error = ?3 WHERE event_id = ?1", params![event, state, error])
        .map(drop)
}

fn close(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<()> {
    tx.execute("UPDATE remote_sends SET state = 'failed' WHERE task_id = ?1 AND state != 'sent'", [task])?;
    tx.execute("UPDATE remote_tasks SET closed = 1 WHERE task_id = ?1", [task]).map(drop)
}

fn later(tx: &Transaction<'_>, task: &str, at: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE remote_tasks SET next_poll_ms = ?2 WHERE task_id = ?1", params![task, at]).map(drop)
}

/// Tells a person, once for a task and reason.
fn alert(tx: &Transaction<'_>, now: i64, task: &str, reason: &str, detail: &str) -> rusqlite::Result<()> {
    let mut action = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, task);
    action.effect_key = format!("escalate:{task}:{reason}");
    action.trigger_event_id = stable_id("evt", &[task, "remote_alert", reason]);
    action.target = json!({ "to": "person", "reason": reason, "detail": { "why": detail } });
    outbox::enqueue(tx, now, &action).map(drop)
}

fn fail(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &TaskRow, reason: &str, detail: &str) -> Result<(), A2aError> {
    if !task.state.is_terminal() {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus {
                task_id: &task.task_id,
                to: TaskState::Failed,
                message: Some(said(&task.task_id, reason, vec![Part::text(detail)])),
                source: "scheduler",
                event_id: Some(stable_id("evt", &[&task.task_id, "fail", reason])),
                failure_reason: Some(reason),
            },
        )?;
    }
    Ok(())
}

fn said(task: &str, key: &str, parts: Vec<Part>) -> Message {
    Message {
        message_id: stable_id("msg", &[task, "remote", key]),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts,
        metadata: None,
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    }
}

/// Another system's parts, as Core keeps them: one content each, bounded, without its metadata.
fn parts_of(value: &Value, max_bytes: usize) -> Vec<Part> {
    let mut used = 0;
    let mut parts = Vec::new();
    let mut dropped = false;
    for part in value.as_array().into_iter().flatten().take(64) {
        let kept = Part {
            text: part["text"].as_str().map(str::to_owned),
            raw: part["raw"].as_str().map(str::to_owned),
            url: part["url"].as_str().map(str::to_owned),
            data: part.get("data").cloned(),
            media_type: part["mediaType"].as_str().map(|t| t.chars().take(128).collect()),
            filename: part["filename"].as_str().map(|t| t.chars().take(256).collect()),
            metadata: None,
        };
        if !kept.is_valid() {
            continue;
        }
        let size = serde_json::to_string(&kept).map_or(usize::MAX, |s| s.len());
        if used + size > max_bytes {
            dropped = true;
            continue;
        }
        used += size;
        parts.push(kept);
    }
    if dropped {
        parts.push(Part::text("[Grimoire left out content that was too large.]"));
    }
    parts
}

fn message_parts(value: &Value) -> Vec<Part> {
    parts_of(&value["parts"], MAX_TEXT_CHARS * 4)
}

/// What the agent said of the state it is in: the status message, else for a finished task the last
/// thing it said, else the text of its first artifact.
fn words(task: &Value, state: TaskState) -> Vec<Part> {
    let status = message_parts(&task["status"]["message"]);
    if !status.is_empty() || !state.is_terminal() {
        return status;
    }
    let last = task["history"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .find(|m| m["role"].as_str() == Some("ROLE_AGENT"))
        .map(message_parts)
        .unwrap_or_default();
    if !last.is_empty() {
        return last;
    }
    task["artifacts"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|a| a["parts"].as_array().into_iter().flatten())
        .find_map(|p| p["text"].as_str())
        .map(|text| vec![Part::text(&text.chars().take(MAX_TEXT_CHARS).collect::<String>())])
        .unwrap_or_default()
}

fn keep_artifacts(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, task: &str, source: &str, remote: &Value) -> Result<bool, A2aError> {
    let mut changed = false;
    for artifact in remote["artifacts"].as_array().into_iter().flatten().take(MAX_ARTIFACTS) {
        let Some(given) = artifact["artifactId"].as_str().filter(|id| !id.is_empty()) else { continue };
        let id = if given.len() <= 128 { given.to_owned() } else { stable_id("art", &[given]) };
        let parts = parts_of(&artifact["parts"], MAX_ARTIFACT_BYTES);
        if parts.is_empty() {
            continue;
        }
        let kept: Option<String> = tx
            .query_row("SELECT parts_json FROM task_artifacts WHERE task_id = ?1 AND artifact_id = ?2", [task, &id], |r| r.get(0))
            .optional()?;
        let next = json!(parts);
        if kept.and_then(|text| serde_json::from_str::<Value>(&text).ok()).as_ref() == Some(&next) {
            continue;
        }
        manager::add_artifact(
            tx,
            ctx,
            task,
            Artifact {
                artifact_id: id.clone(),
                name: artifact["name"].as_str().map(|t| t.chars().take(256).collect()),
                description: artifact["description"].as_str().map(|t| t.chars().take(1024).collect()),
                parts,
                metadata: None,
                extensions: Vec::new(),
            },
            false,
            true,
            source,
            None,
        )?;
        changed = true;
    }
    Ok(changed)
}

/// Applies the agent's record of a task. Returns whether anything here changed. A status already
/// applied is not applied again, so reading the same record twice tells nobody anything twice.
fn apply(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, row: &Row, remote: &Value) -> Result<bool, A2aError> {
    let task = manager::read_task(tx, &row.task_id)?;
    let remote_id = remote["id"].as_str().filter(|id| !id.is_empty() && id.len() <= 256);
    let context = remote["contextId"].as_str().filter(|id| id.len() <= 256);
    tx.execute(
        "UPDATE remote_tasks SET remote_task_id = COALESCE(remote_task_id, ?2), context_id = COALESCE(context_id, ?3),
                failing_since_ms = NULL, alerted = 0 WHERE task_id = ?1",
        params![row.task_id, remote_id, context],
    )?;
    if let Some(id) = remote_id {
        tx.execute(
            "UPDATE tasks SET remote_peer = COALESCE(remote_peer, ?2), remote_task_id = COALESCE(remote_task_id, ?3) WHERE task_id = ?1",
            params![row.task_id, row.agent_id, id],
        )?;
    }
    let Some(state) = remote["status"]["state"].as_str().and_then(TaskState::parse) else { return Ok(false) };
    if task.state.is_terminal() {
        tx.execute("UPDATE remote_tasks SET remote_state = ?2 WHERE task_id = ?1", params![row.task_id, state.as_str()])?;
        return Ok(false);
    }
    // Before the status: an ended task takes no artifact.
    let mut changed = keep_artifacts(tx, ctx, &row.task_id, &row.agent_id, remote)?;
    let parts = words(remote, state);
    let key = stable_id(
        "key",
        &[
            state.as_str(),
            remote["status"]["timestamp"].as_str().unwrap_or_default(),
            remote["status"]["message"]["messageId"].as_str().unwrap_or_default(),
            &json!(parts).to_string(),
        ],
    );
    tx.execute(
        "UPDATE remote_tasks SET remote_state = ?2, status_key = ?3 WHERE task_id = ?1",
        params![row.task_id, state.as_str(), key],
    )?;
    if row.status_key.as_deref() == Some(key.as_str()) || state == TaskState::Submitted {
        return Ok(changed);
    }
    if state == TaskState::Working && task.state == TaskState::Working && parts.is_empty() {
        return Ok(changed);
    }
    let message = (!parts.is_empty()).then(|| said(&row.task_id, &key, parts));
    // The table has no short cut (submitted or waiting to completed): through working.
    let mut from = task.state;
    if !allowed(from, state) && allowed(from, TaskState::Working) && allowed(TaskState::Working, state) {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus {
                task_id: &row.task_id,
                to: TaskState::Working,
                message: None,
                source: &row.agent_id,
                event_id: Some(stable_id("evt", &[&row.task_id, "remote", &key, "working"])),
                failure_reason: None,
            },
        )?;
        from = TaskState::Working;
    }
    if !allowed(from, state) {
        return Ok(changed);
    }
    manager::apply_status(
        tx,
        ctx,
        ApplyStatus {
            task_id: &row.task_id,
            to: state,
            message,
            source: &row.agent_id,
            event_id: Some(stable_id("evt", &[&row.task_id, "remote", &key])),
            failure_reason: (state == TaskState::Failed).then_some("remote_failed"),
        },
    )?;
    changed = true;
    Ok(changed)
}

/// Reading failed or a send did not leave: wait longer, tell a person after an hour, give up after a
/// day.
fn unreachable(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, row: &Row, task: &TaskRow, error: &CallError) -> Result<(), A2aError> {
    let since = row.failing_since_ms.unwrap_or(ctx.now);
    if ctx.now - since >= GIVE_UP_AFTER_MS {
        fail(tx, ctx, task, "remote_unreachable", &format!("The external agent could not be reached for a day ({}).", error.text()))?;
        return Ok(());
    }
    if ctx.now - since >= ALERT_AFTER_MS && !row.alerted {
        alert(tx, ctx.now, &row.task_id, "remote_unreachable", &error.text())?;
        tx.execute("UPDATE remote_tasks SET alerted = 1 WHERE task_id = ?1", [&row.task_id])?;
    }
    let interval = (row.interval_ms * 2).clamp(FIRST_INTERVAL_MS, MAX_INTERVAL_MS);
    tx.execute(
        "UPDATE remote_tasks SET failing_since_ms = ?2, interval_ms = ?3, next_poll_ms = ?4 WHERE task_id = ?1",
        params![row.task_id, since, interval, ctx.now + interval],
    )?;
    Ok(())
}

fn read_failed(runs: &Runs, row: &Row, error: CallError) -> Result<(), A2aError> {
    tx(runs, |tx, ctx| {
        let task = manager::read_task(tx, &row.task_id)?;
        match &error {
            found if found.not_found() => {
                fail(tx, ctx, &task, "remote_task_lost", "The external agent no longer knows this task.")
            }
            CallError::Refused { status: 401 | 403, .. } => {
                fail(tx, ctx, &task, "remote_auth", "The external agent refused Core's credential.")
            }
            _ => unreachable(tx, ctx, row, &task, &error),
        }
    })
}

/// The message as it goes out: ours in the client's role, without Grimoire's metadata, with our ids
/// of earlier tasks turned into the agent's.
fn outgoing(tx: &Transaction<'_>, row: &Row, send: &Send) -> Result<Value, A2aError> {
    let task = manager::read_task(tx, &row.task_id)?;
    let text: String = tx.query_row(
        "SELECT json_extract(payload_json, '$.message') FROM task_events WHERE event_id = ?1",
        [&send.event_id],
        |r| r.get(0),
    )?;
    let kept: Message = serde_json::from_str(&text).map_err(|_| A2aError::Invalid("message"))?;
    let mut references = Vec::new();
    let mut followed_context = None;
    for local in &kept.reference_task_ids {
        let found: Option<(String, Option<String>)> = tx
            .query_row(
                // The same peer only: another's task ids mean nothing to this one.
                "SELECT remote_task_id, context_id FROM remote_tasks
                  WHERE task_id = ?1 AND agent_id = ?2 AND peer_json = ?3 AND remote_task_id IS NOT NULL",
                [local, &row.agent_id, &row.peer_json],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((remote, context)) = found {
            references.push(remote);
            followed_context = followed_context.or(context);
        }
    }
    let parts: Vec<Value> = kept
        .parts
        .iter()
        .map(|part| {
            let mut value = json!(part);
            value.as_object_mut().map(|object| object.remove("metadata"));
            value
        })
        .collect();
    let mut message = json!({
        "messageId": send.message_id,
        "role": "ROLE_USER",
        "parts": parts,
        "contextId": row.context_id.clone().or(followed_context).unwrap_or(task.context_id),
    });
    if let Some(remote) = &row.remote_task_id {
        message["taskId"] = json!(remote);
    }
    if !references.is_empty() {
        message["referenceTaskIds"] = json!(references);
    }
    Ok(message)
}

fn send_next(runs: &Runs, remote: &dyn Remote, agent: &RemoteAgent, row: &Row, send: &Send) -> Result<(), A2aError> {
    // Committed before the call, so a stop during it leaves the fate to be read, not guessed.
    let message = tx(runs, |tx, _| {
        // Removed or registered again since the row was read: nothing leaves.
        let held: bool = tx.query_row(
            "SELECT detached IS NULL FROM remote_tasks WHERE task_id = ?1",
            [&row.task_id],
            |r| r.get(0),
        )?;
        if !held {
            return Ok(None);
        }
        let message = outgoing(tx, row, send)?;
        tx.execute(
            "UPDATE remote_sends SET state = 'sending', attempts = attempts + 1, context_id = ?2, started_ms = ?3
              WHERE event_id = ?1",
            params![send.event_id, message["contextId"].as_str(), now_ms()],
        )?;
        Ok(Some(message))
    })?;
    let Some(message) = message else { return Ok(()) };
    let answer = remote.send(agent, &message);
    tx(runs, |tx, ctx| {
        let task = manager::read_task(tx, &row.task_id)?;
        match answer {
            Ok(body) if body["task"]["id"].is_string() => {
                set_send(tx, &send.event_id, "sent", None)?;
                apply(tx, ctx, row, &body["task"])?;
                tx.execute(
                    "UPDATE remote_tasks SET interval_ms = ?2, next_poll_ms = ?3 WHERE task_id = ?1",
                    params![row.task_id, FIRST_INTERVAL_MS, ctx.now + FIRST_INTERVAL_MS],
                )?;
            }
            // An agent may answer with a message and no task: that is its result.
            Ok(body) if body["message"].is_object() => {
                set_send(tx, &send.event_id, "sent", None)?;
                let status = json!({ "status": { "state": "TASK_STATE_COMPLETED", "message": body["message"] } });
                apply(tx, ctx, row, &status)?;
                close(tx, &row.task_id)?;
            }
            Ok(_) => {
                set_send(tx, &send.event_id, "unknown", Some("answer without a task"))?;
                later(tx, &row.task_id, ctx.now + UNKNOWN_GRACE_MS)?;
            }
            Err(error @ CallError::NotSent(_)) => {
                set_send(tx, &send.event_id, "pending", Some(&error.text()))?;
                tx.execute(
                    "UPDATE remote_sends SET next_attempt_ms = ?2 WHERE event_id = ?1",
                    params![send.event_id, ctx.now + outbox::backoff_ms(send.attempts + 1)],
                )?;
                unreachable(tx, ctx, row, &task, &error)?;
            }
            Err(CallError::Refused { status, reason }) => {
                set_send(tx, &send.event_id, "failed", Some(&reason))?;
                if matches!(status, 401 | 403) {
                    fail(tx, ctx, &task, "remote_auth", "The external agent refused Core's credential.")?;
                } else if row.remote_task_id.is_none() {
                    let why = format!("The external agent refused the task (HTTP {status} {reason}).");
                    fail(tx, ctx, &task, "remote_refused", &why)?;
                } else {
                    // A follow-up it would not take, usually because the task has ended: read it.
                    later(tx, &row.task_id, ctx.now)?;
                }
            }
            Err(error @ CallError::Unknown(_)) => {
                set_send(tx, &send.event_id, "unknown", Some(&error.text()))?;
                later(tx, &row.task_id, ctx.now + UNKNOWN_GRACE_MS)?;
            }
        }
        Ok(())
    })
}

fn has_message(task: &Value, message_id: &str) -> bool {
    task["history"].as_array().into_iter().flatten().any(|m| m["messageId"].as_str() == Some(message_id))
        || task["status"]["message"]["messageId"].as_str() == Some(message_id)
}

/// The agent's record of the task a send belongs to, if it holds the message.
fn holding(runs: &Runs, remote: &dyn Remote, agent: &RemoteAgent, row: &Row, send: &Send) -> Result<Result<Option<Value>, CallError>, A2aError> {
    Ok(match &row.remote_task_id {
        Some(id) => remote.get(agent, id).map(|task| has_message(&task, &send.message_id).then_some(task)),
        None => {
            // Listed by the context the send named, which is not always this task's own.
            let context = match &send.context_id {
                Some(context) => context.clone(),
                None => tx(runs, |tx, _| Ok(manager::read_task(tx, &row.task_id)?.context_id))?,
            };
            remote.list(agent, &context).map(|page| {
                page["tasks"].as_array().into_iter().flatten().find(|t| has_message(t, &send.message_id)).cloned()
            })
        }
    })
}

/// A request that timed out may still be on its way: not having it means something only later,
/// counted from when the send began and not from when it was queued.
fn settled(send: &Send) -> bool {
    now_ms() - send.started_ms.unwrap_or(send.created_ms) >= UNKNOWN_GRACE_MS
}

/// A send whose fate is unknown is settled by what the agent has, and never by sending it again.
fn reconcile(runs: &Runs, remote: &dyn Remote, agent: &RemoteAgent, row: &Row, send: &Send) -> Result<(), A2aError> {
    let found = holding(runs, remote, agent, row, send)?;
    let now = now_ms();
    match found {
        Ok(Some(task)) => tx(runs, |tx, ctx| {
            set_send(tx, &send.event_id, "sent", None)?;
            apply(tx, ctx, row, &task)?;
            later(tx, &row.task_id, ctx.now + FIRST_INTERVAL_MS)?;
            Ok(())
        }),
        Ok(None) if !settled(send) => tx(runs, |tx, _| Ok(later(tx, &row.task_id, now + UNKNOWN_GRACE_MS)?)),
        Ok(None) | Err(CallError::Refused { .. }) => tx(runs, |tx, ctx| {
            set_send(tx, &send.event_id, "failed", Some("delivery unknown"))?;
            let task = manager::read_task(tx, &row.task_id)?;
            fail(
                tx,
                ctx,
                &task,
                "delivery_unknown",
                "Whether the external agent received the work cannot be told. It was not sent again; check with the agent before delegating it again.",
            )
        }),
        Err(error) => read_failed(runs, row, error),
    }
}

/// Closed with the person told that the work may still be going on over there.
fn give_up(runs: &Runs, row: &Row, reason: &str, detail: &str) -> Result<(), A2aError> {
    tx(runs, |tx, ctx| {
        alert(tx, ctx.now, &row.task_id, reason, detail)?;
        Ok(close(tx, &row.task_id)?)
    })
}

/// Another try later, or, after enough of them, the person is told.
fn again(runs: &Runs, row: &Row, detail: &str) -> Result<(), A2aError> {
    if row.cancel_attempts + 1 >= MAX_CANCEL_ATTEMPTS {
        return give_up(runs, row, "remote_cancel_unknown", detail);
    }
    tx(runs, |tx, ctx| {
        tx.execute(
            "UPDATE remote_tasks SET cancel_attempts = cancel_attempts + 1, next_poll_ms = ?2 WHERE task_id = ?1",
            params![row.task_id, ctx.now + outbox::backoff_ms(row.cancel_attempts + 1)],
        )?;
        Ok(())
    })
}

fn state_in(task: &Value) -> Option<TaskState> {
    task["status"]["state"].as_str().and_then(TaskState::parse)
}

/// What is left to do over there after the task ended here: find it if a send's fate is unknown,
/// cancel it, and be told it ended. Nothing is sent again, and what cannot be confirmed is said.
fn wind_down(
    runs: &Runs, remote: &dyn Remote, agent: &RemoteAgent, row: &Row, sends: &[Send], local: TaskState,
) -> Result<(), A2aError> {
    tx(runs, |tx, _| {
        tx.execute("UPDATE remote_tasks SET winding = 1 WHERE task_id = ?1", [&row.task_id])?;
        Ok(())
    })?;
    let ended_there = row.remote_state.as_deref().and_then(TaskState::parse).is_some_and(TaskState::is_terminal);
    if !matches!(local, TaskState::Canceled | TaskState::Failed) || ended_there {
        return tx(runs, |tx, _| Ok(close(tx, &row.task_id)?));
    }
    let Some(id) = row.remote_task_id.clone() else {
        // Sent, perhaps, and never answered: looked for, so that there is something to cancel.
        let Some(send) = sends.iter().find(|s| s.state != "pending") else {
            return tx(runs, |tx, _| Ok(close(tx, &row.task_id)?));
        };
        return match holding(runs, remote, agent, row, send)? {
            Ok(Some(found)) => tx(runs, |tx, ctx| {
                set_send(tx, &send.event_id, "sent", None)?;
                apply(tx, ctx, row, &found)?;
                Ok(later(tx, &row.task_id, ctx.now)?)
            }),
            Ok(None) if !settled(send) => tx(runs, |tx, ctx| Ok(later(tx, &row.task_id, ctx.now + UNKNOWN_GRACE_MS)?)),
            Ok(None) => give_up(runs, row, "remote_cancel_unknown", "The external agent may still be working on a canceled task."),
            Err(error) => again(runs, row, &error.text()),
        };
    };
    // After a try that was not confirmed, what the agent says comes before another cancel.
    if row.cancel_attempts > 0
        && let Ok(found) = remote.get(agent, &id)
        && state_in(&found).is_some_and(TaskState::is_terminal)
    {
        return tx(runs, |tx, _| Ok(close(tx, &row.task_id)?));
    }
    match remote.cancel(agent, &id) {
        Ok(found) if state_in(&found).is_some_and(TaskState::is_terminal) => {
            tx(runs, |tx, _| Ok(close(tx, &row.task_id)?))
        }
        // Taken, and not ended yet.
        Ok(_) => again(runs, row, "The external agent took the cancel and has not said the task ended."),
        // Only the agent's record of an ended task confirms it. "Not found" does not: it is also what a
        // changed permission or a lost record answers.
        Err(error @ CallError::Refused { .. }) => match remote.get(agent, &id) {
            Ok(found) if state_in(&found).is_some_and(TaskState::is_terminal) => {
                tx(runs, |tx, _| Ok(close(tx, &row.task_id)?))
            }
            _ => give_up(runs, row, "remote_cancel_refused", &error.text()),
        },
        Err(error) => again(runs, row, &error.text()),
    }
}

/// One step for one task.
pub(crate) fn step(runs: &Runs, remote: &dyn Remote, task_id: &str, paused: bool) -> Result<(), A2aError> {
    let found = tx(runs, |tx, _| {
        let Some(row) = row_of(tx, task_id)? else { return Ok(None) };
        let task = manager::read_task(tx, task_id)?;
        let sends = open_sends(tx, task_id)?;
        Ok(Some((read(tx, &row.agent_id)?, row, task, sends)))
    })?;
    let Some((agent, row, task, sends)) = found else { return Ok(()) };
    let Some(agent) = agent else { return Err(A2aError::NotFound) };
    let removed = (agent.status != "active").then(|| "remote_removed".to_owned());
    // Every call for this task goes to whom it was given, whatever is registered now.
    let agent = agent.at(row.peer()?);
    let detached = row.detached.clone().or(removed);
    if let Some(reason) = &detached
        && !task.state.is_terminal()
    {
        let detail = if reason == "remote_removed" {
            "The external agent was removed from Core."
        } else {
            "The external agent was registered again with another address or credential."
        };
        tx(runs, |tx, ctx| fail(tx, ctx, &task, reason, detail))?;
    }
    if detached.is_some() || task.state.is_terminal() {
        let local = tx(runs, |tx, _| Ok(manager::read_task(tx, task_id)?.state))?;
        return wind_down(runs, remote, &agent, &row, &sends, local);
    }
    let now = now_ms();
    if now - row.created_ms >= MAX_AGE_MS {
        return tx(runs, |tx, ctx| fail(tx, ctx, &task, "deadline", "The external agent did not finish within seven days."));
    }
    // One thread per task: a send still marked in flight is one a stop interrupted.
    if let Some(send) = sends.iter().find(|s| s.state != "pending") {
        if send.state == "sending" {
            return tx(runs, |tx, _| {
                set_send(tx, &send.event_id, "unknown", Some("interrupted"))?;
                Ok(later(tx, task_id, now)?)
            });
        }
        return reconcile(runs, remote, &agent, &row, send);
    }
    if let Some(send) = sends.first() {
        if !paused && send.next_attempt_ms <= now {
            return send_next(runs, remote, &agent, &row, send);
        }
    }
    let Some(id) = row.remote_task_id.clone() else {
        return tx(runs, |tx, _| Ok(later(tx, task_id, now + MAX_INTERVAL_MS)?));
    };
    if row.next_poll_ms > now {
        return Ok(());
    }
    match remote.get(&agent, &id) {
        Ok(found) => tx(runs, |tx, ctx| {
            let changed = apply(tx, ctx, &row, &found)?;
            let interval = if changed { FIRST_INTERVAL_MS } else { (row.interval_ms * 2).min(MAX_INTERVAL_MS) };
            tx.execute(
                "UPDATE remote_tasks SET interval_ms = ?2, next_poll_ms = ?3 WHERE task_id = ?1",
                params![task_id, interval, ctx.now + interval],
            )?;
            // Ended over there, and so here: nothing is left to ask.
            if manager::read_task(tx, task_id)?.state.is_terminal()
                && found["status"]["state"].as_str().and_then(TaskState::parse).is_some_and(TaskState::is_terminal)
            {
                close(tx, task_id)?;
            }
            Ok(())
        }),
        Err(error) => read_failed(runs, &row, error),
    }
}

/// Tasks worth a stream: going on at an agent that streams.
fn streamable(runs: &Runs) -> rusqlite::Result<Vec<(String, String, String)>> {
    runs.with_transaction(|tx| {
        let found = tx
            .prepare(
                "SELECT r.task_id, r.agent_id, r.remote_task_id FROM remote_tasks r
                   JOIN remote_agents a ON a.agent_id = r.agent_id AND a.status = 'active' AND a.streaming = 1
                  WHERE r.closed = 0 AND r.detached IS NULL AND r.remote_task_id IS NOT NULL
                    AND r.remote_state IN ('TASK_STATE_SUBMITTED', 'TASK_STATE_WORKING')",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })
}

fn follow(state: Arc<AppState>, remote: Arc<HttpRemote>, task: String, agent: String, id: String) {
    let found = state.runs.with_transaction(|tx| {
        let peer: Option<String> = tx
            .query_row("SELECT peer_json FROM remote_tasks WHERE task_id = ?1 AND detached IS NULL", [&task], |r| r.get(0))
            .optional()?;
        Ok::<_, rusqlite::Error>(((read(tx, &agent)?, peer), Vec::new()))
    });
    let Ok((Some(agent), Some(peer))) = found else { return };
    let Ok(peer) = serde_json::from_str::<Peer>(&peer) else { return };
    let agent = agent.at(peer);
    // What fails here is only the hint: the task is read on its own schedule all the same.
    let _ = remote.subscribe(&agent, &id, &mut || {
        let _ = state.runs.with_transaction(|tx| {
            later(tx, &task, now_ms())?;
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        });
    });
}

#[derive(Default)]
struct Followers {
    /// The task, and when a stream that ended may be taken up again.
    streams: HashMap<String, Option<Instant>>,
}

/// The worker for remote tasks. Separate from the scheduler's, which must never wait on a network.
pub(crate) async fn run_worker(state: Arc<AppState>) {
    // Made when there is first something to say to an external agent: it holds the certificate
    // store and a runtime, which a Core with no external task has no use for.
    let mut client: Option<Arc<HttpRemote>> = None;
    let mut stopping = state.shutdown.subscribe();
    let mut events = state.runs.subscribe();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let busy: Arc<Mutex<HashSet<String>>> = Arc::default();
    let followers: Arc<Mutex<Followers>> = Arc::default();
    loop {
        tokio::select! {
            biased;
            _ = async { let _ = stopping.wait_for(|stopping| *stopping).await; } => break,
            _ = events.recv() => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                while events.try_recv().is_ok() {}
            }
            _ = interval.tick() => {}
        }
        let worker = state.clone();
        let Ok(Ok((due, streams, paused))) = tokio::task::spawn_blocking(move || {
            Ok::<_, rusqlite::Error>((
                due(&worker.runs, now_ms())?,
                streamable(&worker.runs)?,
                a2a_service::paused(&worker.runs)?,
            ))
        })
        .await
        else {
            eprintln!("Could not read the external tasks. Retrying.");
            continue;
        };
        if client.is_none() && !(due.is_empty() && streams.is_empty()) {
            client = match tokio::task::spawn_blocking(HttpRemote::new).await {
                Ok(Ok(made)) => Some(Arc::new(made)),
                _ => {
                    eprintln!("Could not start the external agent client. Retrying.");
                    continue;
                }
            };
        }
        let Some(remote) = client.clone() else { continue };
        for task in due {
            {
                let mut busy = busy.lock().unwrap_or_else(|p| p.into_inner());
                if busy.len() >= MAX_WORKERS || !busy.insert(task.clone()) {
                    continue;
                }
            }
            let (state, remote, busy) = (state.clone(), remote.clone(), busy.clone());
            tokio::task::spawn_blocking(move || {
                if step(&state.runs, remote.as_ref(), &task, paused).is_err() {
                    eprintln!("Could not bring an external task up to date. Retrying.");
                }
                busy.lock().unwrap_or_else(|p| p.into_inner()).remove(&task);
            });
        }
        let mut open = followers.lock().unwrap_or_else(|p| p.into_inner());
        open.streams.retain(|_, again| again.is_none_or(|at| at > Instant::now()));
        for (task, agent, id) in streams {
            if open.streams.len() >= MAX_WORKERS || open.streams.contains_key(&task) {
                continue;
            }
            open.streams.insert(task.clone(), None);
            let (state, remote, followers) = (state.clone(), remote.clone(), followers.clone());
            // A thread of its own, not the runtime's pool: it lives as long as the stream does.
            std::thread::spawn(move || {
                follow(state, remote, task.clone(), agent, id);
                let again = Some(Instant::now() + RESUBSCRIBE_AFTER);
                followers.lock().unwrap_or_else(|p| p.into_inner()).streams.insert(task, again);
            });
        }
    }
    // The client holds a runtime of its own, which may not be dropped inside this one.
    let _ = tokio::task::spawn_blocking(move || drop(client)).await;
}
