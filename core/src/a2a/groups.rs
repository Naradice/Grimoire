//! Task groups and dependencies (Phase 3, M2 and M3; docs/a2a/06, sections 4 and 5).
//!
//! A group only decides when its owner hears that work is done. A failure, a question and a request for
//! authorization are told as each happens, whatever the group says.
//!
//! What ends badly spreads one way: a dependency that fails or is cancelled cancels what depends on it,
//! and `fail_fast` cancels a group's other members. Nothing is cancelled because another task succeeded.

use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;

use super::chains;
use super::ids::stable_id;
use super::manager::{self, A2aError, Ctx, EventRow, TaskRow};
use super::model::TaskState;
use super::outbox::{self, ActionKind, ActionPurpose, NewAction};
use crate::events::DurableEvent;
use crate::runs::Runs;

/// How long an open group waits for another member before it is sealed as it stands.
pub(crate) const OPEN_MS: i64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sync {
    Immediate,
    Any,
    All,
    Manual,
}

impl Sync {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Any => "any",
            Self::All => "all",
            Self::Manual => "manual",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        [Self::Immediate, Self::Any, Self::All, Self::Manual].into_iter().find(|s| s.as_str() == text)
    }
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS task_groups (
            group_id TEXT PRIMARY KEY NOT NULL,
            owner_agent TEXT NOT NULL,
            name TEXT NOT NULL,
            sync TEXT NOT NULL,
            fail_fast INTEGER NOT NULL DEFAULT 0,
            state TEXT NOT NULL DEFAULT 'open',
            seal_by_ms INTEGER NOT NULL,
            created_ms INTEGER NOT NULL,
            UNIQUE (owner_agent, name)
        );
        CREATE TABLE IF NOT EXISTS task_group_members (
            task_id TEXT PRIMARY KEY NOT NULL,
            group_id TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS task_dependencies (
            task_id TEXT NOT NULL,
            depends_on TEXT NOT NULL,
            PRIMARY KEY (task_id, depends_on)
        );
        CREATE INDEX IF NOT EXISTS task_dependents ON task_dependencies (depends_on);
        CREATE TABLE IF NOT EXISTS task_chains (
            head_task_id TEXT PRIMARY KEY NOT NULL,
            tail_task_id TEXT NOT NULL,
            state TEXT NOT NULL,
            reason TEXT,
            decided_ms INTEGER NOT NULL
        );",
    )
}

/// The group `owner` calls `name`, made if there is none. Membership of a sealed one is final.
pub(crate) fn open(
    tx: &Transaction<'_>, owner: &str, name: &str, sync: Option<Sync>, fail_fast: bool, now: i64,
) -> Result<String, A2aError> {
    if name.is_empty() || name.len() > 80 {
        return Err(A2aError::Invalid("group_name"));
    }
    let found: Option<(String, String)> = tx
        .query_row(
            "SELECT group_id, state FROM task_groups WHERE owner_agent = ?1 AND name = ?2",
            [owner, name],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, state)) = found {
        if state != "open" {
            return Err(A2aError::Invalid("group_sealed"));
        }
        tx.execute("UPDATE task_groups SET seal_by_ms = ?2 WHERE group_id = ?1", params![id, now + OPEN_MS])?;
        return Ok(id);
    }
    let sync = match sync {
        Some(sync) => sync,
        None => super::resolver::policy_for(tx, Some(owner))?
            .defaults
            .get("synchronization.default")
            .and_then(serde_json::Value::as_str)
            .and_then(Sync::parse)
            .unwrap_or(Sync::All),
    };
    let id = stable_id("group", &[owner, name]);
    tx.execute(
        "INSERT INTO task_groups (group_id, owner_agent, name, sync, fail_fast, seal_by_ms, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![id, owner, name, sync.as_str(), fail_fast, now + OPEN_MS, now],
    )?;
    Ok(id)
}

pub(crate) fn add(tx: &Transaction<'_>, group: &str, task: &str) -> rusqlite::Result<()> {
    tx.execute("INSERT OR IGNORE INTO task_group_members (task_id, group_id) VALUES (?1, ?2)", [task, group]).map(drop)
}

/// Whether the word that `task` completed waits for its group, or for its owner to look.
pub(crate) fn holds_completion(tx: &Transaction<'_>, task: &TaskRow, role_default: Option<&str>) -> rusqlite::Result<bool> {
    // The group's member is the work the stage belongs to.
    let head = chains::head(tx, &task.task_id)?;
    let group: Option<(String, String)> = tx
        .query_row(
            "SELECT g.sync, g.state FROM task_group_members m JOIN task_groups g ON g.group_id = m.group_id
              WHERE m.task_id = ?1",
            [&head],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (held, silent) = match group.as_ref() {
        // Once an `any` group has spoken, and in a `manual` one, no wake of the group is to come.
        Some((sync, state)) => (sync != Sync::Immediate.as_str(), sync == Sync::Manual.as_str() || state == "satisfied"),
        // Outside a group `any` and `all` have nothing to wait for.
        None => (role_default == Some(Sync::Manual.as_str()), true),
    };
    if !held || !silent {
        return Ok(held);
    }
    // The last piece of a task still being worked on is told all the same: nothing else would
    // bring its assignee back to finish it.
    let Some(parent) = task.parent_task_id.as_deref() else { return Ok(true) };
    let working: bool = tx.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM tasks t WHERE t.task_id = ?1 AND {})", super::approval::BUSY),
        [parent],
        |r| r.get(0),
    )?;
    if !working {
        return Ok(true);
    }
    let others: Vec<String> = tx
        .prepare("SELECT task_id FROM tasks WHERE parent_task_id = ?1 AND routed_from_task_id IS NULL")?
        .query_map([parent], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for other in others {
        if other != head && chains::outcome(tx, &other)?.is_none() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Makes a sealed group's one wake when what it waits for has happened.
fn evaluate(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, group: &str, cause: &str) -> Result<(), A2aError> {
    let found: Option<(String, String)> = tx
        .query_row("SELECT owner_agent, sync FROM task_groups WHERE group_id = ?1 AND state = 'sealed'", [group], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    let Some((owner, sync)) = found else { return Ok(()) };
    let members: Vec<String> = tx
        .prepare("SELECT task_id FROM task_group_members WHERE group_id = ?1 ORDER BY rowid")?
        .query_map([group], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    // A member is the whole chain that began with it.
    let mut open = 0;
    let mut completed = None;
    for member in members {
        match chains::outcome(tx, &member)? {
            None => open += 1,
            Some(found) if found.state == TaskState::Completed => completed = Some(found.tail),
            Some(_) => {}
        }
    }
    let met = match Sync::parse(&sync) {
        Some(Sync::All) => open == 0,
        Some(Sync::Any) => completed.is_some() || open == 0,
        _ => return Ok(()),
    };
    if !met {
        return Ok(());
    }
    tx.execute("UPDATE task_groups SET state = 'satisfied' WHERE group_id = ?1", [group])?;
    // Where nothing completed, every end was already told as it happened.
    let Some(completed) = completed else { return Ok(()) };
    let mut wake = NewAction::new(ActionKind::Wake, ActionPurpose::CompletionNotice, &completed);
    wake.trigger_event_id = cause.to_owned();
    wake.ordinal = 100;
    wake.target = json!({ "agent": owner });
    outbox::enqueue(tx, ctx.now, &wake)?;
    Ok(())
}

pub(crate) fn seal(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, owner: &str, name: &str) -> Result<(), A2aError> {
    let group: String = tx
        .query_row("SELECT group_id FROM task_groups WHERE owner_agent = ?1 AND name = ?2", [owner, name], |r| r.get(0))
        .optional()?
        .ok_or(A2aError::NotFound)?;
    seal_id(tx, ctx, &group)
}

pub(crate) fn seal_id(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, group: &str) -> Result<(), A2aError> {
    tx.execute("UPDATE task_groups SET state = 'sealed' WHERE group_id = ?1 AND state = 'open'", [group])?;
    // Members that ended before the seal count at once.
    evaluate(tx, ctx, group, &stable_id("evt", &[group, "sealed"]))
}

/// Records what `task` waits for and says whether it is held. A dependency is a task the same requester
/// made; one that already ended badly, or that the new task is part of, is refused.
pub(crate) fn depend(
    tx: &Transaction<'_>, requester: &str, task: &str, depends_on: &[String],
) -> Result<bool, A2aError> {
    let mut held = false;
    for other in depends_on {
        let found = manager::read_task(tx, other)?;
        if found.requester_agent.as_deref() != Some(requester) {
            return Err(A2aError::Denied);
        }
        match chains::outcome(tx, &found.task_id)? {
            Some(ended) if ended.state != TaskState::Completed => return Err(A2aError::Invalid("dependency_ended")),
            Some(_) => {}
            None => held = true,
        }
        tx.execute("INSERT OR IGNORE INTO task_dependencies (task_id, depends_on) VALUES (?1, ?2)", [task, other])?;
    }
    Ok(held)
}

/// Whether `task`'s work contains `of`, or is it: waiting on it from below would never end.
pub(crate) fn above(tx: &Transaction<'_>, task: &str, of: Option<&str>) -> Result<bool, A2aError> {
    let task = chains::head(tx, task)?;
    let mut next = of.map(str::to_owned);
    for _ in 0..32 {
        let Some(id) = next else { break };
        if chains::head(tx, &id)? == task {
            return Ok(true);
        }
        next = manager::read_task(tx, &id)?.parent_task_id;
    }
    Ok(false)
}

/// Called after every stored event.
pub(crate) fn on_event(tx: &Transaction<'_>, ctx: &mut Ctx<'_>, event: &EventRow) -> Result<(), A2aError> {
    if event.kind != "status_update" {
        return Ok(());
    }
    if !manager::read_task(tx, &event.task_id)?.state.is_terminal() {
        return Ok(());
    }
    chains::on_stage_end(tx, ctx, &event.task_id, &event.event_id)
}

/// Releases `dependent` where everything it waits for has completed.
pub(crate) fn release_if_ready(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, dependent: &str, cause: &str,
) -> Result<(), A2aError> {
    let needed: Vec<String> = tx
        .prepare("SELECT depends_on FROM task_dependencies WHERE task_id = ?1")?
        .query_map([dependent], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for other in needed {
        if chains::outcome(tx, &other)?.is_none_or(|found| found.state != TaskState::Completed) {
            return Ok(());
        }
    }
    let mut release = NewAction::new(ActionKind::StartHeldTask, ActionPurpose::Dependency, dependent);
    release.trigger_event_id = cause.to_owned();
    // An action is identified by its cause and target: one end may release several tasks.
    release.target = json!({ "task": dependent });
    outbox::enqueue(tx, ctx.now, &release)?;
    Ok(())
}

/// A member's chain ended: the group fails fast if it asks to, and may now be met.
pub(crate) fn chain_ended(
    tx: &Transaction<'_>, ctx: &mut Ctx<'_>, found: &chains::Outcome, cause: &str,
) -> Result<(), A2aError> {
    let group: Option<(String, bool)> = tx
        .query_row(
            "SELECT g.group_id, g.fail_fast FROM task_group_members m JOIN task_groups g ON g.group_id = m.group_id
              WHERE m.task_id = ?1",
            [&found.head],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((group, fail_fast)) = group else { return Ok(()) };
    if fail_fast && matches!(found.state, TaskState::Failed | TaskState::Rejected) {
        let others: Vec<String> = tx
            .prepare("SELECT task_id FROM task_group_members WHERE group_id = ?1 AND task_id != ?2 ORDER BY task_id")?
            .query_map([&group, &found.head], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for other in others {
            chains::cancel(tx, ctx, &other, "group", Some("group"), cause)?;
        }
    }
    evaluate(tx, ctx, &group, cause)
}

pub(crate) fn has_work(tx: &Transaction<'_>) -> rusqlite::Result<bool> {
    tx.query_row("SELECT EXISTS (SELECT 1 FROM task_groups WHERE state = 'open')", [], |r| r.get(0))
}

/// Seals the groups whose owner has stopped adding to them.
pub(crate) fn tick(runs: &Runs, now: i64) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        let due: Vec<String> = tx
            .prepare("SELECT group_id FROM task_groups WHERE state = 'open' AND seal_by_ms <= ?1")?
            .query_map([now], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut ctx = Ctx::new(now, &super::decider::PolicyDecider);
        for group in due {
            seal_id(tx, &mut ctx, &group).map_err(|_| rusqlite::Error::InvalidQuery)?;
        }
        Ok::<_, rusqlite::Error>(((), ctx.feed as Vec<DurableEvent>))
    })
}
