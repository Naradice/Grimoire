//! What the secretary is shown. Everything is built field by field from Core's own records, and only
//! of the projects the person gave it.

use super::{Access, ENDED, NOT_FOUND, Refusal, Secretary, within};
use crate::a2a::manager;
use crate::a2a::model::{Message, rfc3339};
use crate::a2a_serve::{PROJECT, limit};
use crate::{AppState, a2a_choice, a2a_remote, a2a_service, inbox_tools};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Of one text in a list, and of one in an answer about a single thing.
const BRIEF_CHARS: usize = 300;
const WHOLE_CHARS: usize = 16_000;
const PAGE: i64 = 50;
const THREADS_SHOWN: i64 = 10;
const LONGEST_HISTORY: i64 = 50;

type Seen<T> = rusqlite::Result<Result<T, Refusal>>;

fn clip(text: &str, max: usize) -> String {
    let mut clipped: String = text.chars().take(max).collect();
    if clipped.len() < text.len() {
        clipped.push('…');
    }
    clipped
}

/// What the secretary may do here, and whether Core would do it now.
pub(crate) fn described(state: &AppState, tx: &Transaction<'_>, who: &Secretary) -> rusqlite::Result<Value> {
    let managed = a2a_service::managed_tx(tx)?;
    Ok(json!({
        "name": who.name,
        "operations": who.access.operations(),
        "projects": who.access.projects,
        "takesWork": managed.enabled && state.scheduler,
        "fullAccessAllowed": managed.allow_full_access,
    }))
}

pub(crate) fn projects(tx: &Transaction<'_>, access: &Access) -> rusqlite::Result<Vec<Value>> {
    let all: Vec<(String, String)> = tx
        .prepare("SELECT id, name FROM projects ORDER BY name, id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(all
        .into_iter()
        .filter(|(id, _)| access.reaches(id))
        .map(|(id, name)| json!({ "projectId": id, "name": name }))
        .collect())
}

/// The roles an agent can be started in, with what may be chosen for each.
pub(crate) fn roles(state: &AppState) -> rusqlite::Result<Vec<Value>> {
    let all: Vec<(String, String)> = super::reading(state, |tx| {
        tx.prepare("SELECT id, name FROM roles ORDER BY name, id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    })?;
    let mut out = Vec::new();
    for (id, name) in all {
        out.push(json!({
            "roleId": id,
            "name": name,
            // Without its instructions an agent of the role is not started.
            "described": a2a_service::role_described(&state.runs, &id)?,
            "choices": a2a_choice::offered(&state.runs, &id)?,
        }));
    }
    Ok(out)
}

/// The agents in reach, each with the threads it last worked in.
pub(crate) fn agents(tx: &Transaction<'_>, access: &Access, project: Option<&str>) -> rusqlite::Result<Vec<Value>> {
    type Row = (String, String, String, Option<String>, Option<String>, String);
    let all: Vec<Row> = tx
        .prepare(
            "SELECT a.id, a.name, a.project_id, a.role_id, r.name, a.status FROM agents a LEFT JOIN roles r ON r.id = a.role_id
              WHERE a.status != 'archived' AND (?1 IS NULL OR a.project_id = ?1) ORDER BY a.project_id, a.name, a.id",
        )?
        .query_map([project], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut threads_of = tx.prepare(
        "SELECT t.id, (SELECT json_extract(g.context, '$.origin.threadTitle') FROM grimoire_tool_threads g WHERE g.thread_id = t.id),
                l.status, l.permission_mode, s.created_at_ms
           FROM threads t
           LEFT JOIN runs l ON l.rowid = (SELECT MAX(rowid) FROM runs WHERE thread_id = t.id)
           LEFT JOIN run_snapshots s ON s.run_id = l.id
          WHERE t.agent_id = ?1 AND NOT EXISTS (SELECT 1 FROM retired_threads x WHERE x.thread_id = t.id)
          ORDER BY l.rowid DESC NULLS LAST, t.rowid DESC LIMIT ?2",
    )?;
    let mut out = Vec::new();
    for (id, name, project, role, role_name, status) in all {
        if !access.reaches(&project) {
            continue;
        }
        let threads: Vec<Value> = threads_of
            .query_map(params![id, THREADS_SHOWN], |r| {
                Ok(json!({
                    "threadId": r.get::<_, String>(0)?,
                    "title": r.get::<_, Option<String>>(1)?,
                    "lastRun": r.get::<_, Option<String>>(2)?,
                    "permissionMode": r.get::<_, Option<String>>(3)?,
                    "lastRunAt": r.get::<_, Option<i64>>(4)?.map(rfc3339),
                }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.push(json!({
            "agentId": id, "name": name, "projectId": project, "roleId": role, "role": role_name, "status": status,
            "threads": threads,
        }));
    }
    Ok(out)
}

/// The recent turns of a thread, the newest first: what was said to the agent, where Core still has
/// it, and what it answered.
pub(crate) fn history(
    tx: &Transaction<'_>, access: &Access, thread: &str, before: Option<i64>, limit: Option<i64>,
) -> Seen<Value> {
    let found: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT t.agent_id, COALESCE(a.project_id, t.project_id) FROM threads t LEFT JOIN agents a ON a.id = t.agent_id
              WHERE t.id = ?1",
            [thread],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((agent, Some(project))) = found else { return Ok(Err((404, NOT_FOUND))) };
    if !access.reaches(&project) {
        return Ok(Err((404, NOT_FOUND)));
    }
    let limit = limit.unwrap_or(10).clamp(1, LONGEST_HISTORY);
    let turns: Vec<(i64, Value)> = tx
        .prepare(
            "SELECT r.rowid, r.id, r.status, s.created_at_ms, d.said, r.output_text, r.error_message
               FROM runs r LEFT JOIN run_snapshots s ON s.run_id = r.id LEFT JOIN thread_said d ON d.run_id = r.id
              WHERE r.thread_id = ?1 AND (?2 IS NULL OR r.rowid < ?2) ORDER BY r.rowid DESC LIMIT ?3",
        )?
        .query_map(params![thread, before, limit], |r| {
            let text = |at: usize| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(at)?.map(|text| clip(&text, WHOLE_CHARS)));
            Ok((
                r.get(0)?,
                json!({
                    "runId": r.get::<_, String>(1)?,
                    "status": r.get::<_, String>(2)?,
                    "at": r.get::<_, Option<i64>>(3)?.map(rfc3339),
                    "said": text(4)?,
                    "answer": text(5)?,
                    "error": text(6)?,
                }),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let next = turns.last().filter(|_| turns.len() as i64 == limit).map(|(row, _)| *row);
    Ok(Ok(json!({
        "threadId": thread,
        "agentId": agent,
        "turns": turns.into_iter().map(|(_, turn)| turn).collect::<Vec<_>>(),
        "nextBefore": next,
    })))
}

#[derive(Default)]
pub(crate) struct Which {
    pub(crate) project: Option<String>,
    pub(crate) open: bool,
    /// Only what the secretary itself asked for.
    pub(crate) mine: bool,
    pub(crate) before: Option<i64>,
}

/// The tasks in reach, the newest first.
pub(crate) fn tasks(tx: &Transaction<'_>, who: &Secretary, which: &Which) -> rusqlite::Result<Value> {
    let projects = match &who.access.projects {
        Some(projects) => Some(serde_json::to_string(projects).map_err(|_| rusqlite::Error::InvalidQuery)?),
        None => None,
    };
    let found: Vec<(i64, String)> = tx
        .prepare(&format!(
            "SELECT at, task_id FROM (
                SELECT t.rowid AS at, t.task_id, t.state, t.requester_agent,
                       CASE WHEN a.project_id IS NULL OR a.project_id = ?1 THEN q.project_id ELSE a.project_id END AS project
                  FROM tasks t LEFT JOIN agents a ON a.id = t.assignee_agent LEFT JOIN agents q ON q.id = t.requester_agent
                 WHERE t.mechanism = 'managed')
              WHERE project NOT IN (?1, ?2) AND (?3 IS NULL OR project IN (SELECT value FROM json_each(?3)))
                AND (?4 IS NULL OR project = ?4) AND (?5 = 0 OR state NOT IN {ENDED})
                AND (?6 IS NULL OR requester_agent = ?6) AND (?7 IS NULL OR at < ?7)
              ORDER BY at DESC LIMIT ?8"
        ))?
        .query_map(
            params![a2a_remote::PROJECT, PROJECT, projects, which.project, which.open, which.mine.then(|| who.agent()), which.before, PAGE],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    let next = found.last().filter(|_| found.len() as i64 == PAGE).map(|(at, _)| *at);
    let mut tasks = Vec::new();
    for (_, id) in &found {
        tasks.push(shown(tx, who, id, false)?);
    }
    Ok(json!({ "tasks": tasks, "nextBefore": next }))
}

pub(crate) fn task(tx: &Transaction<'_>, who: &Secretary, id: &str) -> Seen<Value> {
    if !within(tx, &who.access, id)? {
        return Ok(Err((404, NOT_FOUND)));
    }
    shown(tx, who, id, true).map(Ok)
}

fn words_of(text: &str) -> Option<String> {
    let message: Message = serde_json::from_str(text).ok()?;
    Some(message.parts.iter().filter_map(|part| part.text.as_deref()).collect::<Vec<_>>().join("\n"))
}

/// Who an event or a task is from, in the secretary's terms.
fn party(tx: &Transaction<'_>, who: &Secretary, source: Option<&str>) -> rusqlite::Result<Value> {
    let Some(source) = source else { return Ok(json!("person")) };
    Ok(match source {
        "human" => json!("person"),
        "system" | "scheduler" => json!("core"),
        source if source == who.agent() => json!("secretary"),
        source if crate::a2a_serve::is_client(tx, source)? => json!("another_client"),
        source => json!({ "agentId": source }),
    })
}

/// The thread a task's agent works on it in.
fn thread_of(tx: &Transaction<'_>, task: &str, agent: &str) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT r.thread_id FROM wake_dispatches d
           JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
           JOIN runs r ON r.id = o.subject_id
          WHERE d.task_id = ?1 AND d.agent_id = ?2 ORDER BY r.rowid DESC LIMIT 1",
        [task, agent],
        |r| r.get(0),
    )
    .optional()
}

fn shown(tx: &Transaction<'_>, who: &Secretary, id: &str, whole: bool) -> rusqlite::Result<Value> {
    let bad = |_| rusqlite::Error::InvalidQuery;
    let row = manager::read_task(tx, id).map_err(bad)?;
    let max = if whole { WHOLE_CHARS } else { BRIEF_CHARS };
    let agent = row.assignee_agent.clone().unwrap_or_default();
    let (name, project): (Option<String>, Option<String>) = tx
        .query_row("SELECT name, project_id FROM agents WHERE id = ?1", [&agent], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .unwrap_or_default();
    let created: i64 = tx.query_row("SELECT created_ms FROM tasks WHERE task_id = ?1", [id], |r| r.get(0))?;
    let thread = match &row.serving_thread {
        Some(thread) => Some(thread.clone()),
        None => thread_of(tx, id, &agent)?,
    };
    let mut out = json!({
        "taskId": id,
        "state": row.state.as_str(),
        "ended": row.state.is_terminal(),
        "stateSince": rfc3339(row.state_changed_ms),
        "createdAt": rfc3339(created),
        "agentId": row.assignee_agent,
        "agent": name,
        "projectId": project,
        "threadId": thread,
        "askedBy": party(tx, who, row.requester_agent.as_deref())?,
        "parentTaskId": row.parent_task_id,
    });
    let key: Option<String> = tx
        .query_row("SELECT request_key FROM secretary_tasks WHERE task_id = ?1 AND grant_id = ?2", [id, &who.id], |r| r.get(0))
        .optional()?;
    if let Some(key) = key {
        out["idempotencyKey"] = json!(key);
    }
    let asked: Option<String> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind IN ('task_created', 'message') AND json_extract(payload_json, '$.message') IS NOT NULL
              ORDER BY rowid LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(text) = asked.as_deref().and_then(words_of) {
        out["request"] = json!(clip(&text, max));
    }
    // What its agent last said of it, or what Core took for that where it ended without a report.
    let reply: Option<(String, String)> = tx
        .query_row(
            "SELECT source, json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND kind = 'status_update' AND json_extract(payload_json, '$.message') IS NOT NULL
              ORDER BY rowid DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((source, text)) = reply
        && (source == agent || source == "scheduler")
        && let Some(text) = words_of(&text)
    {
        out["reply"] = json!(clip(&text, max));
    }
    if let Some(why) = row.failure_reason.as_deref() {
        out["failureReason"] = json!(why);
    }
    if !row.state.is_terminal() {
        // Why it does not go on, where something keeps it back.
        let blocked: Option<String> =
            tx.query_row("SELECT reason FROM a2a_blocked WHERE task_id = ?1", [id], |r| r.get(0)).optional()?;
        if let Some(reason) = blocked {
            out["blocked"] = json!(reason);
        } else if let Some(reason) = limit::waiting_reason(tx, id)? {
            out["blocked"] = json!(reason);
        }
        if crate::a2a::human::has_open(tx, id)? || row.state == crate::a2a::model::TaskState::AuthRequired {
            out["waitingForThePerson"] = json!(true);
        }
        // Another client's work on the same thread holds its turns to that client's limit.
        if let Some(thread) = &row.serving_thread
            && limit::holds_any(tx, thread)?
        {
            out["limitedBy"] = json!("another_client_request");
        }
    }
    if !whole {
        return Ok(out);
    }
    let said: Vec<(String, String, i64)> = tx
        .prepare(
            "SELECT source, json_extract(payload_json, '$.message'), created_ms FROM task_events
              WHERE task_id = ?1 AND kind IN ('task_created', 'message', 'status_update')
                AND json_extract(payload_json, '$.message') IS NOT NULL ORDER BY rowid DESC LIMIT 50",
        )?
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut history = Vec::new();
    for (source, text, at) in said.iter().rev() {
        if let Some(text) = words_of(text) {
            history.push(json!({ "from": party(tx, who, Some(source))?, "at": rfc3339(*at), "text": clip(&text, WHOLE_CHARS) }));
        }
    }
    out["history"] = json!(history);
    let artifacts = manager::get_task(tx, id, Some(0), true).map_err(bad)?.artifacts;
    out["artifacts"] = artifacts
        .iter()
        .map(|artifact| {
            json!({
                "name": artifact.name,
                "description": artifact.description,
                "text": clip(&artifact.parts.iter().filter_map(|part| part.text.as_deref()).collect::<Vec<_>>().join("\n"), WHOLE_CHARS),
                "urls": artifact.parts.iter().filter_map(|part| part.url.as_deref()).collect::<Vec<_>>(),
            })
        })
        .collect();
    // What its agent gave to others and has not ended: cancelling this one leaves those.
    let below: Vec<Value> = tx
        .prepare(&format!("SELECT task_id, state FROM tasks WHERE parent_task_id = ?1 AND state NOT IN {ENDED} ORDER BY rowid LIMIT 50"))?
        .query_map([id], |r| Ok(json!({ "taskId": r.get::<_, String>(0)?, "state": r.get::<_, String>(1)? })))?
        .collect::<rusqlite::Result<_>>()?;
    out["openBelow"] = json!(below);
    Ok(out)
}

// ---- What waits for the person -------------------------------------------------------------

/// How far the list of the inbox server is read.
const INBOX_PAGES: usize = 5;

/// The open items of the inbox server that threads of this Core registered, by the id it knows them under.
fn open_items(state: &AppState) -> Option<HashMap<String, Value>> {
    let mut found = HashMap::new();
    let mut cursor = String::new();
    for _ in 0..INBOX_PAGES {
        let page = inbox_tools::core_get(state, &format!("/api/v1/items?sourceSystem=grimoire&status=open&limit=200{cursor}"))?;
        for entry in page["items"].as_array()? {
            if let Some(id) = entry["item"]["id"].as_str() {
                found.insert(id.to_owned(), entry["item"].clone());
            }
        }
        match page["nextCursor"].as_str() {
            Some(next) => cursor = format!("&cursor={}", crate::a2a_inbox::encoded(next)),
            None => break,
        }
    }
    Some(found)
}

/// The questions and permission requests waiting for the person, of the threads in reach. They are
/// shown to be told of, and can be answered nowhere here.
pub(crate) fn waiting(state: &AppState, who: &Secretary) -> rusqlite::Result<Value> {
    let asked = state.inbox_tools.configured().then(|| open_items(state)).flatten();
    super::reading(state, |tx| {
        let mut out = Vec::new();
        let place = |thread: &str| -> rusqlite::Result<Option<(Option<String>, Option<String>)>> {
            let found: Option<(Option<String>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT t.agent_id, a.name, COALESCE(a.project_id, t.project_id) FROM threads t
                       LEFT JOIN agents a ON a.id = t.agent_id WHERE t.id = ?1",
                    [thread],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            Ok(found.and_then(|(agent, name, project)| {
                project.filter(|project| who.access.reaches(project)).map(|_| (agent, name))
            }))
        };
        // Asked by a run that is still there to be answered.
        let live: Vec<(String, String, String, String, Option<String>)> = tx
            .prepare(
                "SELECT q.external_id, q.thread_id, q.kind, q.question, q.options FROM local_inbox q JOIN runs r ON r.id = q.run_id
                  WHERE q.answer IS NULL AND q.closed = 0 AND q.kind IS NOT NULL
                    AND r.status NOT IN ('completed', 'cancelled', 'failed') ORDER BY q.rowid",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, thread, kind, question, options) in live {
            let Some((agent, name)) = place(&thread)? else { continue };
            out.push(json!({
                "id": id, "kind": if kind == "approval" { "approval" } else { "question" }, "threadId": thread, "agentId": agent,
                "agent": name, "text": clip(&question, WHOLE_CHARS),
                "options": options.and_then(|text| serde_json::from_str::<Value>(&text).ok()),
            }));
        }
        // Asked through the inbox. Where the server cannot be read, those a task waits for are still known.
        type Kept = (String, String, Option<String>, Option<String>, i64, Option<String>, Option<String>);
        let kept: Vec<Kept> = tx
            .prepare(
                "SELECT i.id, i.thread_id, i.server_id, i.request, i.created_at, w.task_id, w.status
                   FROM grimoire_tool_items i JOIN threads t ON t.id = i.thread_id LEFT JOIN human_waits w ON w.item_id = i.id
                  WHERE i.state IN ('queued', 'sent') ORDER BY i.created_at DESC LIMIT 500",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, thread, server, request, at, task, wait) in kept {
            let item = match (&asked, &server) {
                (Some(open), Some(server)) => match open.get(server) {
                    Some(item) => Some(item.clone()),
                    None => continue,
                },
                _ => request.as_deref().and_then(|text| serde_json::from_str(text).ok()),
            };
            if item.is_none() && wait.as_deref() != Some("open") {
                continue;
            }
            let Some((agent, name)) = place(&thread)? else { continue };
            let text = |field: &str| item.as_ref().and_then(|item| item[field].as_str()).map(|text| clip(text, WHOLE_CHARS));
            out.push(json!({
                "id": server.unwrap_or(id), "kind": "question", "threadId": thread, "agentId": agent, "agent": name,
                "taskId": task, "askedAt": rfc3339(at), "title": text("title"), "text": text("question"),
                "options": item.as_ref().map(|item| item["options"].clone()).filter(|options| !options.is_null()),
            }));
        }
        Ok(json!({ "waiting": out, "inboxRead": asked.is_some() }))
    })
}
