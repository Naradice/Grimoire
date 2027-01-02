//! What a task and the tasks under it have cost and are waiting for, read from what Core already keeps. Nothing is
//! stored for it. What was not reported stays unknown: it is counted apart and never added as zero.

use super::manager::{self, TaskRow};
use super::model::{Task, TaskState};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The reported fields: the name shown and the name in a run's usage.
const TOKENS: [(&str, &str); 4] = [
    ("input", "inputTokens"),
    ("output", "outputTokens"),
    ("cacheRead", "cacheReadTokens"),
    ("cacheWrite", "cacheWriteTokens"),
];

struct Run {
    status: String,
    started: bool,
    usage: Option<Value>,
    started_ms: Option<i64>,
    ended_ms: Option<i64>,
}

impl Run {
    fn going(&self) -> bool {
        matches!(self.status.as_str(), "running" | "queued")
    }
}

/// Adds `grimoire.metrics` to `task`. `brief` leaves out what a listing does not need.
pub(crate) fn attach(tx: &Transaction<'_>, task: &mut Task, now: i64, brief: bool) -> rusqlite::Result<()> {
    let found = measure(tx, &task.id, now, brief)?;
    if let (Some(metadata), Some(found)) = (task.metadata.as_object_mut(), found) {
        metadata.insert("grimoire.metrics".to_owned(), found);
    }
    Ok(())
}

fn measure(tx: &Transaction<'_>, task_id: &str, now: i64, brief: bool) -> rusqlite::Result<Option<Value>> {
    // Only Core's own databases keep all of these; a partial one (a test of the manager alone) has nothing to say.
    let kept: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN
           ('runs', 'run_snapshots', 'workflow_operations', 'wake_dispatches', 'thread_wakes', 'a2a_holds',
            'a2a_resumed', 'a2a_background', 'served_turns', 'background_tasks', 'provider_sessions', 'task_waits')",
        [],
        |r| r.get(0),
    )?;
    if kept != 12 {
        return Ok(None);
    }
    let Ok(row) = manager::read_task(tx, task_id) else { return Ok(None) };
    let tree = tree(tx, &row)?;
    // A run is counted once, however many tasks of the tree it belongs to.
    let mut ids = BTreeSet::new();
    let mut unattributed = BTreeSet::new();
    let mut own = BTreeSet::new();
    for task in &tree {
        let found = runs_of(tx, task)?;
        if task.task_id == row.task_id {
            own.clone_from(&found.runs);
        }
        ids.extend(found.runs);
        unattributed.extend(found.unattributed);
    }
    // One task's doubt is no doubt when another task of the tree owns the run.
    unattributed.retain(|run| !ids.contains(run));
    let runs = read_runs(tx, &ids)?;

    let mut background = false;
    for task in &tree {
        background |= handed_on(tx, &task.task_id)?;
    }
    background |= background_since(tx, &ids)?.is_some();

    // The wait is the task's own: what runs on under it neither hides it nor stands in for it.
    let own_since = background_since(tx, &own)?;
    let own_background = own_since.is_some() || handed_on(tx, &row.task_id)?;
    let own_running = read_runs(tx, &own)?.iter().any(Run::going);
    let waiting = waiting(tx, &row, own_background && !own_running, own_since)?;
    let running = runs.iter().filter(|run| run.going()).count();

    let mut run_ms = 0;
    let mut spans = Vec::new();
    let mut unknown_time = 0;
    let mut sums: [Option<u64>; 4] = [None; 4];
    let mut missing = [0u64; 4];
    let mut cost: Option<f64> = None;
    let (mut unknown_usage, mut main_loop_only, mut pending) = (0, 0, 0);
    for run in &runs {
        let ended = matches!(run.status.as_str(), "completed" | "failed" | "cancelled");
        match (run.started_ms, run.ended_ms) {
            (Some(from), Some(to)) => {
                run_ms += (to - from).max(0);
                spans.push((from, to.max(from)));
            }
            (Some(from), None) if !ended => {
                run_ms += (now - from).max(0);
                spans.push((from, now.max(from)));
            }
            // A run that never started took no time.
            _ if !run.started => {}
            _ => unknown_time += 1,
        }
        let usage = run.usage.as_ref();
        let fields = TOKENS.map(|(_, field)| usage.and_then(|usage| usage[field].as_u64()));
        if fields.iter().any(Option::is_some) {
            for (index, field) in fields.into_iter().enumerate() {
                match field {
                    Some(amount) => sums[index] = Some(sums[index].unwrap_or(0) + amount),
                    None => missing[index] += 1,
                }
            }
        } else if !ended {
            pending += 1;
        } else if run.started {
            unknown_usage += 1;
        }
        if let Some(usage) = usage {
            if let Some(amount) = usage["costUsd"].as_f64() {
                cost = Some(cost.unwrap_or(0.0) + amount);
            }
            if usage["mainLoopOnly"] == true {
                main_loop_only += 1;
            }
        }
    }

    let mut tokens = json!({ "unknownRuns": unknown_usage });
    let mut partial = serde_json::Map::new();
    for (index, (name, _)) in TOKENS.into_iter().enumerate() {
        tokens[name] = json!(sums[index]);
        // A sum that leaves out a report which did not say this field.
        if sums[index].is_some() && missing[index] > 0 {
            partial.insert(name.to_owned(), json!(missing[index]));
        }
    }
    tokens["missingRuns"] = Value::Object(partial);
    let mut metrics = json!({
        "backgroundRunning": background,
        "waiting": waiting,
        "runMs": run_ms,
        "unattributedRuns": unattributed.len(),
    });
    // The intervals are read only where they are shown.
    if !brief {
        tokens["costUsd"] = json!(cost);
        tokens["pendingRuns"] = json!(pending);
        tokens["mainLoopOnlyRuns"] = json!(main_loop_only);
        let finished = row.state.is_terminal().then_some(row.state_changed_ms);
        let created: i64 = tx.query_row("SELECT created_ms FROM tasks WHERE task_id = ?1", [task_id], |r| r.get(0))?;
        let object = metrics.as_object_mut().expect("an object");
        object.insert("tasks".to_owned(), json!(tree.len()));
        object.insert("runs".to_owned(), json!({ "total": runs.len(), "running": running, "unknownTime": unknown_time }));
        // `runMs` adds up runs side by side; `busyMs` is the time on the clock with at least one of them.
        object.insert("busyMs".to_owned(), json!(union(spans)));
        object.insert("waitedMs".to_owned(), json!(union(intervals(tx, &tree, now)?)));
        object.insert("elapsedMs".to_owned(), json!((finished.unwrap_or(now) - created).max(0)));
        object.insert("startedMs".to_owned(), json!(created));
        object.insert("finishedMs".to_owned(), json!(finished));
    }
    metrics["tokens"] = tokens;
    Ok(Some(metrics))
}

/// Whether the task was handed on past a turn that ended with work still running.
fn handed_on(tx: &Transaction<'_>, task_id: &str) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM a2a_background WHERE task_id = ?1)", [task_id], |r| r.get(0))
}

/// Since when background work that `runs` started has been running.
fn background_since(tx: &Transaction<'_>, runs: &BTreeSet<String>) -> rusqlite::Result<Option<i64>> {
    let listed = Value::from(runs.iter().cloned().collect::<Vec<_>>()).to_string();
    tx.query_row(
        "SELECT MIN(started_at_ms) FROM background_tasks
          WHERE run_id IN (SELECT value FROM json_each(?1)) AND status = 'running'",
        [&listed],
        |r| r.get(0),
    )
}

/// The task and what was delegated under it.
fn tree(tx: &Transaction<'_>, root: &TaskRow) -> rusqlite::Result<Vec<TaskRow>> {
    let mut seen = BTreeSet::from([root.task_id.clone()]);
    let mut found = vec![];
    let mut next = vec![root.task_id.clone()];
    while let Some(id) = next.pop() {
        let Ok(task) = manager::read_task(tx, &id) else { continue };
        found.push(task);
        let children: Vec<String> = tx
            .prepare("SELECT task_id FROM tasks WHERE parent_task_id = ?1")?
            .query_map([&id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        next.extend(children.into_iter().filter(|child| seen.insert(child.clone())));
    }
    Ok(found)
}

struct Owned {
    runs: BTreeSet<String>,
    /// Turns background work began that may or may not be the task's: counted apart, never added.
    unattributed: BTreeSet<String>,
}

/// The runs that were work on `task`: the turns its assignee was dispatched, woken or answered for (not the
/// notices that woke whoever asked for it), and the turns background work of those began by itself.
///
/// Core does not record which background work began such a turn. It is the task's only when every piece of
/// background work that could have (of the same session, running then or ended since the turn before) was
/// started by a run of the task.
fn runs_of(tx: &Transaction<'_>, task: &TaskRow) -> rusqlite::Result<Owned> {
    let mut runs: BTreeSet<String> = tx
        .prepare(
            "SELECT o.subject_id FROM wake_dispatches d
               JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              WHERE d.task_id = ?1 AND d.agent_id = ?2
             UNION SELECT o.subject_id FROM thread_wakes w
               JOIN workflow_operations o ON o.operation_id = w.operation_id AND o.action = 'start_run'
              WHERE w.resumes_task = ?1
             UNION SELECT run_id FROM a2a_resumed WHERE task_id = ?1
             UNION SELECT run_id FROM served_turns v WHERE task_id = ?1 AND NOT EXISTS
               (SELECT 1 FROM run_snapshots s WHERE s.run_id = v.run_id AND s.spawn_source = 'background_task')
             UNION SELECT substr(event_id, length('answered:' || ?1 || ':') + 1) FROM task_events
              WHERE task_id = ?1 AND event_id LIKE 'answered:%'",
        )?
        .query_map(params![task.task_id, task.assignee_agent], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut sessions = BTreeSet::new();
    let mut left = tx.prepare(
        "SELECT session_id FROM background_tasks WHERE run_id = ?1",
    )?;
    for run in &runs {
        for session in left.query_map([run], |r| r.get::<_, String>(0))? {
            sessions.insert(session?);
        }
    }
    let mut unattributed = BTreeSet::new();
    let mut woken = tx.prepare(
        "SELECT r.id, r.rowid, s.created_at_ms FROM runs r JOIN run_snapshots s ON s.run_id = r.id
          WHERE r.provider_session = ?1 AND s.spawn_source = 'background_task' ORDER BY r.rowid",
    )?;
    let mut before = tx.prepare(
        "SELECT r.id, COALESCE(r.ended_at_ms, s.created_at_ms, 0) FROM runs r
           LEFT JOIN run_snapshots s ON s.run_id = r.id
          WHERE r.provider_session = ?1 AND r.rowid < ?2 ORDER BY r.rowid DESC LIMIT 1",
    )?;
    let mut causes = tx.prepare(
        "SELECT run_id FROM background_tasks
          WHERE session_id = ?1 AND started_at_ms <= ?2 AND (ended_at_ms IS NULL OR ended_at_ms >= ?3)",
    )?;
    for session in sessions {
        let turns: Vec<(String, i64, i64)> = woken
            .query_map([&session], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (run, order, created) in turns {
            if runs.contains(&run) {
                continue;
            }
            let previous: Option<(String, i64)> =
                before.query_row(params![session, order], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            let since = previous.as_ref().map_or(0, |(_, ended)| *ended);
            let found: Vec<String> = causes
                .query_map(params![session, created, since], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let ours = found.iter().filter(|cause| runs.contains(*cause)).count();
            if ours > 0 && ours == found.len() {
                runs.insert(run);
            } else if ours > 0 || (found.is_empty() && previous.is_some_and(|(id, _)| runs.contains(&id))) {
                unattributed.insert(run);
            }
        }
    }
    Ok(Owned { runs, unattributed })
}

fn read_runs(tx: &Transaction<'_>, ids: &BTreeSet<String>) -> rusqlite::Result<Vec<Run>> {
    let mut statement = tx.prepare(
        "SELECT status, started, usage, started_at_ms, ended_at_ms FROM runs WHERE id = ?1",
    )?;
    let mut found = Vec::new();
    for id in ids {
        let run = statement
            .query_row([id], |r| {
                Ok(Run {
                    status: r.get(0)?,
                    started: r.get(1)?,
                    usage: r.get::<_, Option<String>>(2)?.and_then(|text| serde_json::from_str(&text).ok()),
                    started_ms: r.get(3)?,
                    ended_ms: r.get(4)?,
                })
            })
            .optional()?;
        found.extend(run);
    }
    Ok(found)
}

/// Why the task itself is not going on, and since when. Nothing for a finished task, unless its work is still running.
fn waiting(
    tx: &Transaction<'_>,
    task: &TaskRow,
    background_only: bool,
    background_since: Option<i64>,
) -> rusqlite::Result<Vec<Value>> {
    let mut waiting = Vec::new();
    if background_only {
        waiting.push(json!({ "reason": "background_work", "sinceMs": background_since }));
    }
    if task.state.is_terminal() {
        return Ok(waiting);
    }
    let waits: Vec<(String, Option<String>, i64)> = tx
        .prepare("SELECT kind, target_ref, created_ms FROM task_waits WHERE task_id = ?1 AND status = 'active' ORDER BY created_ms")?
        .query_map([&task.task_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (kind, target, since) in waits {
        waiting.push(json!({ "reason": kind, "target": target, "sinceMs": since }));
    }
    let holds: Vec<(String, i64)> = tx
        .prepare("SELECT wait_id, created_ms FROM a2a_holds WHERE task_id = ?1 AND released_ms IS NULL ORDER BY created_ms")?
        .query_map([&task.task_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (wait, since) in holds {
        waiting.push(json!({ "reason": "external_wait", "target": wait, "sinceMs": since }));
    }
    if let Some(hold) = task.hold_reason.as_deref() {
        let created: i64 =
            tx.query_row("SELECT created_ms FROM tasks WHERE task_id = ?1", [&task.task_id], |r| r.get(0))?;
        waiting.push(json!({ "reason": hold, "sinceMs": created }));
    }
    let asked = match task.state {
        TaskState::InputRequired => Some("input_required"),
        TaskState::AuthRequired => Some("auth_required"),
        _ => None,
    };
    // A hold or a wait already says why such a task stands.
    if let Some(reason) = asked
        && waiting.iter().all(|wait| wait["reason"] == "background_work")
    {
        waiting.push(json!({ "reason": reason, "sinceMs": task.state_changed_ms }));
    }
    Ok(waiting)
}

/// The stretches the tasks of the tree were held or waited by a record of Core's, open ones up to `now`.
fn intervals(tx: &Transaction<'_>, tree: &[TaskRow], now: i64) -> rusqlite::Result<Vec<(i64, i64)>> {
    let mut spans = Vec::new();
    let mut statement = tx.prepare(
        "SELECT created_ms, released_ms FROM a2a_holds WHERE task_id = ?1
         UNION ALL SELECT created_ms, closed_ms FROM task_waits WHERE task_id = ?1",
    )?;
    for task in tree {
        let rows = statement.query_map(params![task.task_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))?;
        for row in rows {
            let (from, to) = row?;
            spans.push((from, to.unwrap_or(now).max(from)));
        }
    }
    Ok(spans)
}

/// The length of what the stretches cover together.
fn union(mut spans: Vec<(i64, i64)>) -> i64 {
    spans.sort_unstable();
    let mut total = 0;
    let mut current: Option<(i64, i64)> = None;
    for (from, to) in spans {
        match current {
            Some((start, end)) if from <= end => current = Some((start, end.max(to))),
            Some((start, end)) => {
                total += end - start;
                current = Some((from, to));
            }
            None => current = Some((from, to)),
        }
    }
    total + current.map_or(0, |(start, end)| end - start)
}
