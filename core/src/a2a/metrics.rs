//! What a task and the tasks under it have cost and are waiting for, read from what Core already keeps. Nothing is
//! stored for it. What was not reported stays unknown: it is counted apart and never added as zero.

use super::manager::{self, TaskRow};
use super::model::{Task, TaskState};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A delegation tree is shallow; this only keeps a broken parent chain from looping.
const MAX_TREE: usize = 200;

struct Run {
    status: String,
    started: bool,
    usage: Option<Value>,
    started_ms: Option<i64>,
    ended_ms: Option<i64>,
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
    for task in &tree {
        ids.extend(runs_of(tx, task)?);
    }
    let runs = read_runs(tx, &ids)?;

    let mut background = false;
    for task in &tree {
        background |= tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM a2a_background WHERE task_id = ?1)",
            [&task.task_id],
            |r| r.get::<_, bool>(0),
        )?;
    }
    let listed = Value::from(ids.iter().cloned().collect::<Vec<_>>()).to_string();
    let background_since: Option<i64> = tx.query_row(
        "SELECT MIN(started_at_ms) FROM background_tasks
          WHERE run_id IN (SELECT value FROM json_each(?1)) AND status = 'running'",
        [&listed],
        |r| r.get(0),
    )?;
    background |= background_since.is_some();

    let running = runs.iter().filter(|run| run.status == "running" || run.status == "queued").count();
    let waiting = waiting(tx, &row, background, background_since, running)?;

    let mut run_ms = 0;
    let mut spans = Vec::new();
    let mut unknown_time = 0;
    let (mut input, mut output, mut cache_write, mut cache_read) = (0u64, 0u64, 0u64, 0u64);
    let mut cost: Option<f64> = None;
    let (mut reported, mut unknown_usage, mut main_loop_only, mut pending) = (0, 0, 0, 0);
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
        let counted = usage.filter(|usage| usage["inputTokens"].is_u64() || usage["outputTokens"].is_u64());
        if let Some(usage) = counted {
            reported += 1;
            input += usage["inputTokens"].as_u64().unwrap_or(0);
            output += usage["outputTokens"].as_u64().unwrap_or(0);
            cache_write += usage["cacheWriteTokens"].as_u64().unwrap_or(0);
            cache_read += usage["cacheReadTokens"].as_u64().unwrap_or(0);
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

    let held = intervals(tx, &tree, now)?;
    let finished = row.state.is_terminal().then_some(row.state_changed_ms);
    let created: i64 = tx.query_row("SELECT created_ms FROM tasks WHERE task_id = ?1", [task_id], |r| r.get(0))?;
    let known = |sum: u64| (reported > 0).then_some(sum);
    let mut tokens = json!({
        "input": known(input),
        "output": known(output),
        "cacheRead": known(cache_read),
        "cacheWrite": known(cache_write),
        "unknownRuns": unknown_usage,
    });
    let mut metrics = json!({
        "backgroundRunning": background,
        "waiting": waiting,
        "runMs": run_ms,
        "tokens": Value::Null,
    });
    if !brief {
        tokens["costUsd"] = json!(cost);
        tokens["pendingRuns"] = json!(pending);
        tokens["mainLoopOnlyRuns"] = json!(main_loop_only);
        let object = metrics.as_object_mut().expect("an object");
        object.insert("tasks".to_owned(), json!(tree.len()));
        object.insert("runs".to_owned(), json!({ "total": runs.len(), "running": running, "unknownTime": unknown_time }));
        // `runMs` adds up runs side by side; `busyMs` is the time on the clock with at least one of them.
        object.insert("busyMs".to_owned(), json!(union(spans)));
        object.insert("waitedMs".to_owned(), json!(union(held)));
        object.insert("elapsedMs".to_owned(), json!((finished.unwrap_or(now) - created).max(0)));
        object.insert("startedMs".to_owned(), json!(created));
        object.insert("finishedMs".to_owned(), json!(finished));
    }
    metrics["tokens"] = tokens;
    Ok(Some(metrics))
}

/// The task and what was delegated under it.
fn tree(tx: &Transaction<'_>, root: &TaskRow) -> rusqlite::Result<Vec<TaskRow>> {
    let mut seen = BTreeSet::from([root.task_id.clone()]);
    let mut found = vec![];
    let mut next = vec![root.task_id.clone()];
    while let Some(id) = next.pop() {
        let Ok(task) = manager::read_task(tx, &id) else { continue };
        found.push(task);
        if found.len() >= MAX_TREE {
            break;
        }
        let children: Vec<String> = tx
            .prepare("SELECT task_id FROM tasks WHERE parent_task_id = ?1")?
            .query_map([&id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        next.extend(children.into_iter().filter(|child| seen.insert(child.clone())));
    }
    Ok(found)
}

/// The runs that were work on `task`: the turns its assignee was dispatched, woken or answered for (not the
/// notices that woke whoever asked for it), and the turns the
/// background work of those began by itself.
fn runs_of(tx: &Transaction<'_>, task: &TaskRow) -> rusqlite::Result<BTreeSet<String>> {
    let mut direct: BTreeSet<String> = tx
        .prepare(
            "SELECT o.subject_id FROM wake_dispatches d
               JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              WHERE d.task_id = ?1 AND d.agent_id = ?2
             UNION SELECT o.subject_id FROM thread_wakes w
               JOIN workflow_operations o ON o.operation_id = w.operation_id AND o.action = 'start_run'
              WHERE w.resumes_task = ?1
             UNION SELECT run_id FROM a2a_resumed WHERE task_id = ?1
             UNION SELECT run_id FROM served_turns WHERE task_id = ?1
             UNION SELECT substr(event_id, length('answered:' || ?1 || ':') + 1) FROM task_events
              WHERE task_id = ?1 AND event_id LIKE 'answered:%'",
        )?
        .query_map(params![task.task_id, task.assignee_agent], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut threads = BTreeSet::new();
    for run in &direct {
        let thread: Option<String> =
            tx.query_row("SELECT thread_id FROM runs WHERE id = ?1", [run], |r| r.get(0)).optional()?;
        threads.extend(thread);
    }
    for thread in threads {
        let turns: Vec<(String, Option<String>)> = tx
            .prepare(
                "SELECT r.id, s.spawn_source FROM runs r LEFT JOIN run_snapshots s ON s.run_id = r.id
                  WHERE r.thread_id = ?1 ORDER BY r.rowid",
            )?
            .query_map([&thread], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ours = false;
        for (run, source) in turns {
            if direct.contains(&run) {
                ours = true;
            } else if ours && source.as_deref() == Some("background_task") {
                direct.insert(run);
            } else {
                ours = false;
            }
        }
    }
    Ok(direct)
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
    background: bool,
    background_since: Option<i64>,
    running_runs: usize,
) -> rusqlite::Result<Vec<Value>> {
    let mut waiting = Vec::new();
    if background && running_runs == 0 {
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
        && waiting.is_empty()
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
