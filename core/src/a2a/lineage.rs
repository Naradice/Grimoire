//! Where a new delegation stands in its tree (Phase 3, M0).
//!
//! An agent's word for what it is working on bounds nothing: leaving it out would start a new tree, with a
//! new depth and new budgets. So Core reads it from its own records - the run that is calling, else the tasks
//! the thread is serving.

use rusqlite::{OptionalExtension, Transaction};

use super::manager::{self, A2aError, TaskRow};
use super::resolver;

/// The task a new delegation belongs under.
pub(crate) enum Position {
    /// No task: the new one is a root.
    Root,
    Under(Box<TaskRow>),
}

/// The task the run now calling on `thread` is about, as a wake or an answer started it.
fn task_of_run(tx: &Transaction<'_>, thread: &str, agent: &str) -> Result<Option<TaskRow>, A2aError> {
    let kept = |name: &str| -> rusqlite::Result<bool> {
        tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [name], |r| r.get(0))
    };
    if !kept("runs")? || !kept("workflow_operations")? {
        return Ok(None);
    }
    let run: Option<String> = tx
        .query_row(
            "SELECT id FROM runs WHERE thread_id = ?1 AND status NOT IN ('completed', 'cancelled', 'failed')
              ORDER BY rowid DESC LIMIT 1",
            [thread],
            |r| r.get(0),
        )
        .optional()?;
    match run {
        Some(run) => task_named_by_run(tx, &run, agent),
        None => Ok(None),
    }
}

pub(crate) fn task_named_by_run(tx: &Transaction<'_>, run: &str, agent: &str) -> Result<Option<TaskRow>, A2aError> {
    let kept = |name: &str| -> rusqlite::Result<bool> {
        tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)", [name], |r| r.get(0))
    };
    let mut task: Option<String> = tx
        .query_row(
            "SELECT d.task_id FROM workflow_operations o JOIN wake_dispatches d ON d.dispatch_id = o.operation_id
              WHERE o.action = 'start_run' AND o.subject_id = ?1 AND d.agent_id = ?2",
            [run, agent],
            |r| r.get(0),
        )
        .optional()?;
    if task.is_none() && kept("a2a_resumed")? {
        task = tx.query_row("SELECT task_id FROM a2a_resumed WHERE run_id = ?1", [run], |r| r.get(0)).optional()?;
    }
    // A turn that work left behind by the task's turn woke is still a turn of that task.
    if task.is_none() && kept("a2a_background")? {
        task = tx
            .query_row(
                "SELECT b.task_id FROM a2a_background b
                   JOIN workflow_operations o ON o.operation_id = b.operation_id AND o.action = 'start_run'
                   JOIN runs d ON d.id = o.subject_id
                   JOIN runs r ON r.thread_id = d.thread_id AND r.id = ?1
                   JOIN run_snapshots s ON s.run_id = r.id AND s.spawn_source = 'background_task'",
                [run],
                |r| r.get(0),
            )
            .optional()?;
    }
    // A turn held to a client's limit stays a turn of that task, also after the task has ended.
    if task.is_none() && kept("served_turns")? {
        task = crate::a2a_serve::limit::task_of_turn(tx, run)?;
    }
    task.map(|id| manager::read_task(tx, &id)).transpose()
}

/// Open managed tasks `agent` is serving on `thread` (on any thread when none is known).
pub(crate) fn open_tasks(tx: &Transaction<'_>, thread: Option<&str>, agent: &str) -> Result<Vec<String>, A2aError> {
    let runs_kept: bool = tx.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master WHERE type = 'table' AND name IN ('runs', 'workflow_operations')",
        [],
        |r| r.get(0),
    )?;
    let dispatched = if runs_kept {
        "OR (t.serving_thread IS NULL AND EXISTS (
            SELECT 1 FROM wake_dispatches d
              JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
              JOIN runs r ON r.id = o.subject_id
             WHERE d.task_id = t.task_id AND d.agent_id = ?1 AND r.thread_id = ?2))"
    } else {
        ""
    };
    // What an external client sent to a person's own thread is that thread's work only in the turns
    // that were woken for it (`task_named_by_run`): what the thread does otherwise does not fall under
    // it, or two such tasks would leave the thread unable to delegate at all. One with a thread Core made
    // for it, as the person's secretary asks for, is that thread's only work, as any delegated task is.
    let served: bool = tx.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master WHERE type = 'table' AND name IN ('served_clients', 'served_agents')",
        [],
        |r| r.get(0),
    )?;
    let own = if served {
        "AND NOT (t.serving_thread IS NOT NULL
                  AND EXISTS (SELECT 1 FROM served_clients c WHERE c.agent_id = t.requester_agent)
                  AND NOT EXISTS (SELECT 1 FROM served_agents s WHERE s.agent_id = t.assignee_agent))"
    } else {
        ""
    };
    let mut statement = tx.prepare(&format!(
        "SELECT t.task_id FROM tasks t WHERE t.assignee_agent = ?1 AND t.mechanism = 'managed'
            AND t.state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
            AND (?2 IS NULL OR t.serving_thread = ?2 {dispatched}) {own}"
    ))?;
    let found = statement.query_map(rusqlite::params![agent, thread], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(found)
}

/// The open managed task the agent of `run`'s thread is doing in that run, if it is doing one.
pub(crate) fn worked_by_run(tx: &Transaction<'_>, run: &str) -> Result<Option<TaskRow>, A2aError> {
    let caller: Option<(String, String)> = tx
        .query_row(
            "SELECT r.thread_id, t.agent_id FROM runs r JOIN threads t ON t.id = r.thread_id
              WHERE r.id = ?1 AND t.agent_id IS NOT NULL",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((thread, agent)) = caller else { return Ok(None) };
    let task = match task_named_by_run(tx, run, &agent)? {
        // A turn about what this agent delegated is not work on that task.
        Some(task) if task.assignee_agent.as_deref() != Some(agent.as_str()) => None,
        Some(task) => Some(task),
        None => match open_tasks(tx, Some(&thread), &agent)?.as_slice() {
            [task] => Some(manager::read_task(tx, task)?),
            _ => None,
        },
    };
    Ok(task.filter(|task| !task.state.is_terminal() && task.mechanism == manager::Mechanism::Managed))
}

/// Refuses rather than guesses: a caller serving several tasks outside a run of any one of them has no
/// lineage Core can vouch for, and calling that a new root would drop its limits.
pub(crate) fn of_caller(tx: &Transaction<'_>, agent: &str, thread: Option<&str>) -> Result<Position, A2aError> {
    if let Some(thread) = thread
        && let Some(task) = task_of_run(tx, thread, agent)?
    {
        if task.assignee_agent.as_deref() == Some(agent) {
            // Also when it has just been reported finished: this turn is still its work.
            return Ok(Position::Under(Box::new(task)));
        }
        if task.requester_agent.as_deref() == Some(agent) {
            // Woken about something it delegated: what it delegates now stands beside that.
            return match task.parent_task_id {
                Some(parent) => Ok(Position::Under(Box::new(manager::read_task(tx, &parent)?))),
                None => Ok(Position::Root),
            };
        }
    }
    match open_tasks(tx, thread, agent)?.as_slice() {
        [] => Ok(Position::Root),
        [task] => Ok(Position::Under(Box::new(manager::read_task(tx, task)?))),
        _ => Err(A2aError::Invalid("ambiguous_task")),
    }
}

/// A delegation to someone, or to a role, that is already waiting further up the same tree goes round in a
/// circle. Messages between the parties are how they talk back.
pub(crate) fn refuse_cycle(
    tx: &Transaction<'_>, caller: &str, position: &Position, assignee: &str,
) -> Result<(), A2aError> {
    let mut parties = vec![caller.to_owned()];
    let mut next = match position {
        Position::Root => None,
        Position::Under(task) => Some(task.task_id.clone()),
    };
    // Depth is bounded, so the walk is short; the count only guards against a damaged record.
    for _ in 0..32 {
        let Some(id) = next else { break };
        let task = manager::read_task(tx, &id)?;
        parties.extend(task.requester_agent.iter().chain(task.assignee_agent.iter()).cloned());
        next = task.parent_task_id;
    }
    let role_of = |agent: &str| -> rusqlite::Result<Option<String>> {
        Ok(resolver::resolve_agent(tx, agent)?.and_then(|a| a.role_id))
    };
    let target = role_of(assignee)?;
    for party in parties {
        if party == assignee || (target.is_some() && role_of(&party)? == target) {
            return Err(A2aError::Invalid("delegation_cycle"));
        }
    }
    Ok(())
}
