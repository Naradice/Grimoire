//! A task that carries on from one that has ended: the same agent, in the thread that did it.
//!
//! An ended task takes no more messages, so what more is wanted of it is a new task that references it.
//! Without this it would get a thread of its own, and an agent that remembers nothing of the first.

use rusqlite::{OptionalExtension as _, Transaction, params};

use crate::a2a::manager::A2aError;
use crate::events::DurableEvent;
use crate::runs::Runs;

/// What a follow-up takes from the task it carries on from.
pub(crate) struct Followed {
    pub(crate) task_id: String,
    pub(crate) context_id: String,
    /// The task whose thread the whole chain runs on.
    first_task: String,
}

fn first_of(tx: &Transaction<'_>, task: &str) -> rusqlite::Result<String> {
    let first: Option<String> = tx
        .query_row("SELECT first_task FROM a2a_follows WHERE task_id = ?1", [task], |r| r.get(0))
        .optional()?;
    Ok(first.unwrap_or_else(|| task.to_owned()))
}

/// The task whose thread `task` runs on.
pub(crate) fn thread_task(runs: &Runs, task: &str) -> rusqlite::Result<String> {
    runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((first_of(tx, task)?, Vec::<DurableEvent>::new())))
}

/// The task `agent` may carry on from with `assignee`, or why not: one it delegated to that agent,
/// which has ended.
pub(crate) fn find(runs: &Runs, agent: &str, assignee: &str, task: &str) -> Result<Result<Followed, String>, A2aError> {
    runs.with_transaction(|tx| {
        let found: Option<(String, bool)> = tx
            .query_row(
                "SELECT context_id,
                        state IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')
                   FROM tasks WHERE task_id = ?1 AND requester_agent = ?2 AND assignee_agent = ?3",
                [task, agent, assignee],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let answer = match found {
            None => Err("You gave that agent no task with that id.".to_owned()),
            Some((_, false)) => Err("That task has not ended. Send what you want with message_task.".to_owned()),
            Some((context_id, true)) => {
                Ok(Followed { task_id: task.to_owned(), context_id, first_task: first_of(tx, task)? })
            }
        };
        Ok::<_, A2aError>((answer, Vec::<DurableEvent>::new()))
    })
}

/// Records that `task` carries on from `followed`, run as that task was.
pub(crate) fn keep(tx: &Transaction<'_>, task: &str, followed: &Followed) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT OR IGNORE INTO a2a_follows (task_id, first_task) VALUES (?1, ?2)",
        params![task, followed.first_task],
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO a2a_choice (task_id, provider, model_id, model, reasoning)
         SELECT ?1, provider, model_id, model, reasoning FROM a2a_choice WHERE task_id = ?2",
        params![task, followed.task_id],
    )
    .map(drop)
}

/// The thread the chain of `followed` runs on.
pub(crate) fn thread_of(followed: &Followed) -> String {
    crate::a2a::ids::stable_id(crate::a2a_service::TASK_THREAD, &[&followed.first_task])
}
