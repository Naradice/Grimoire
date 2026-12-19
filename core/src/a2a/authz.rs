//! Who is asking, and may they (R3-02).
//!
//! A `Caller` is **not** parsed from a request. It is built by the layer that has established who is
//! calling and handed to the endpoint as a value:
//! * `System` - Core's own code (the scheduler, recovery, tests). Trusted completely, and never
//!   constructed from anything a client sent.
//! * `Human` - a person, authenticated by the surface they use (the inbox, the workspace UI).
//! * `Agent(id)` - an agent, authenticated by the transport as holding the session that belongs to
//!   `id`. Phase 2's HTTP layer is what authenticates it; until then no untrusted caller may reach
//!   `LocalEndpoint`, and a bare string such as an event's `source` is never an identity.
//!
//! An agent that is not registered is refused, whatever it claims. Registered agents act only inside
//! the tasks they are party to, and what they may do there depends on the role they play in it.

use super::decider::message_recipient;
use super::manager::{self, A2aError, Mechanism, NewTask, TaskRow};
use super::resolver;
use super::lineage::{self, Position};
use rusqlite::{OptionalExtension, Transaction};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    System,
    Human,
    Agent(String),
}

impl Caller {
    /// Only for an identity the transport has authenticated.
    pub(crate) fn agent(id: impl Into<String>) -> Self {
        Self::Agent(id.into())
    }

    /// What is written as the `source` of the events this caller causes.
    pub(crate) fn source(&self) -> String {
        match self {
            Self::System => "system".to_owned(),
            Self::Human => "human".to_owned(),
            Self::Agent(id) => id.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// Send a message into an existing task.
    Message,
    /// Report the task's state, register a wait, add an artifact.
    Report,
    Cancel,
    Reassign,
    /// Read the task and its artifacts.
    Read,
}

const DENIED: A2aError = A2aError::Denied;

fn registered(tx: &Transaction<'_>, caller: &Caller) -> Result<(), A2aError> {
    match caller {
        Caller::Agent(id) if resolver::resolve_agent(tx, id)?.is_none() => Err(DENIED),
        Caller::Agent(id) if resolver::resolve_agent(tx, id)?.is_some_and(|a| a.status == "archived") => Err(DENIED),
        _ => Ok(()),
    }
}

fn is_party(task: &TaskRow, id: &str) -> bool {
    [&task.requester_agent, &task.assignee_agent, &task.workflow_owner].into_iter().flatten().any(|p| p == id)
}

/// Is `agent` somebody work can be handed to: registered and not archived.
pub(crate) fn assignable(tx: &Transaction<'_>, agent: &str) -> Result<(), A2aError> {
    match resolver::resolve_agent(tx, agent)? {
        Some(found) if found.status != "archived" => Ok(()),
        _ => Err(DENIED),
    }
}

/// A thread named as the one that serves `agent` must be bound to that agent: otherwise naming a
/// thread would be a way to run work in somebody else's context.
pub(crate) fn thread_of(tx: &Transaction<'_>, thread: &str, agent: &str) -> Result<(), A2aError> {
    let bound: Option<Option<String>> = tx
        .query_row("SELECT agent_id FROM threads WHERE id = ?1", [thread], |r| r.get(0))
        .optional()?;
    match bound {
        Some(Some(found)) if found == agent => Ok(()),
        _ => Err(DENIED),
    }
}

/// May `caller` start the task `new`, and what are its relationships?
///
/// An agent creates tasks only as itself, only for a registered agent whose role its policy lets it
/// delegate to. **No relationship is taken from an agent** (P2-A): ids, context, ancestry, depth,
/// workflow and owner are refused if supplied, and derived here from what the caller is working on (`lineage`).
/// A named `parent` must be a task the caller is working on (its assignee or workflow owner) and that has not
/// ended; it never overrides what Core records.
pub(crate) fn authorize_create(
    tx: &Transaction<'_>,
    caller: &Caller,
    new: &mut NewTask,
    parent: Option<&str>,
) -> Result<(), A2aError> {
    registered(tx, caller)?;
    if let Some(assignee) = new.assignee_agent.as_deref() {
        assignable(tx, assignee)?;
        if let Some(thread) = new.serving_thread.as_deref() {
            thread_of(tx, thread, assignee)?;
        }
    }
    let id = match caller {
        Caller::Agent(id) => id.clone(),
        _ => {
            if parent.is_some() {
                return Err(A2aError::Invalid("a parent is taken only from an agent"));
            }
            return Ok(());
        }
    };
    if new.requester_agent.as_deref() != Some(id.as_str()) || new.mechanism != Mechanism::Managed {
        return Err(DENIED);
    }
    let supplied = new.task_id.is_some()
        || new.context_id.is_some()
        || new.root_task_id.is_some()
        || new.workflow_id.is_some()
        || new.workflow_owner.is_some()
        || new.routed_from_task_id.is_some()
        || new.routing_rule_id.is_some()
        || new.policy_ref.is_some()
        || new.depth != 0
        || new.parent_task_id.is_some()
        || new.message.as_ref().is_some_and(|m| m.context_id.is_some());
    if supplied {
        return Err(DENIED);
    }
    if let Some(assignee) = new.assignee_agent.as_deref() {
        let role = resolver::resolve_agent(tx, assignee)?.and_then(|a| a.role_id).ok_or(DENIED)?;
        if !resolver::can_delegate(tx, &id, &role)? {
            return Err(DENIED);
        }
    }
    // The parent an agent names is checked, and counts only where Core's records say nothing.
    let named = match parent {
        Some(parent) => {
            let parent = manager::read_task(tx, parent).map_err(|_| DENIED)?;
            let works_on_it = parent.assignee_agent.as_deref() == Some(id.as_str())
                || parent.workflow_owner.as_deref() == Some(id.as_str());
            if !works_on_it || parent.state.is_terminal() {
                return Err(DENIED);
            }
            Some(parent)
        }
        None => None,
    };
    let position = match (lineage::of_caller(tx, &id, new.requester_thread.as_deref())?, named) {
        (Position::Root, Some(named)) => Position::Under(Box::new(named)),
        (position, _) => position,
    };
    if let Some(assignee) = new.assignee_agent.as_deref() {
        lineage::refuse_cycle(tx, &id, &position, assignee)?;
    }
    if let Position::Under(parent) = position {
        new.depth = parent.depth + 1;
        new.parent_task_id = Some(parent.task_id);
        new.root_task_id = Some(parent.root_task_id);
        new.workflow_id = parent.workflow_id;
        new.workflow_owner = parent.workflow_owner;
        new.context_id = Some(parent.context_id);
        let limit = resolver::policy_for(tx, Some(&id))?.limit("max_delegation_depth");
        if limit.is_some_and(|limit| new.depth > limit) {
            return Err(A2aError::Invalid("delegation_depth"));
        }
    }
    Ok(())
}

pub(crate) fn authorize_task(tx: &Transaction<'_>, caller: &Caller, task: &TaskRow, op: Op) -> Result<(), A2aError> {
    registered(tx, caller)?;
    let id = match caller {
        Caller::System => return Ok(()),
        // A person may read, message, cancel and reassign; reporting a task's state is the assignee's.
        Caller::Human => return if op == Op::Report { Err(DENIED) } else { Ok(()) },
        Caller::Agent(id) => id.as_str(),
    };
    let allowed = match op {
        Op::Report => task.assignee_agent.as_deref() == Some(id),
        Op::Cancel | Op::Reassign => {
            task.requester_agent.as_deref() == Some(id) || task.workflow_owner.as_deref() == Some(id)
        }
        Op::Message => {
            // A party, and permitted to reach the one the message is actually for.
            is_party(task, id) && {
                match message_recipient(task, id).0 {
                    Some(recipient) if recipient != id => resolver::can_message(tx, id, recipient, Some(task))?,
                    _ => true,
                }
            }
        }
        Op::Read => {
            is_party(task, id) || {
                // The parties of the task's root can see the whole tree under it.
                let root_party: Option<bool> = tx
                    .query_row(
                        "SELECT COALESCE(requester_agent = ?2 OR assignee_agent = ?2 OR workflow_owner = ?2, 0)
                           FROM tasks WHERE task_id = ?1",
                        rusqlite::params![task.root_task_id, id],
                        |r| r.get(0),
                    )
                    .optional()?;
                root_party.unwrap_or(false)
            }
        }
    };
    if allowed { Ok(()) } else { Err(DENIED) }
}

/// Which tasks a list may show: `None` for everything (system, human), else the agent whose parties
/// and trees the list is limited to.
pub(crate) fn list_scope(tx: &Transaction<'_>, caller: &Caller) -> Result<Option<String>, A2aError> {
    registered(tx, caller)?;
    Ok(match caller {
        Caller::Agent(id) => Some(id.clone()),
        _ => None,
    })
}

/// Subscriptions carry every task's events. Until they are filtered per agent (Phase 2), only trusted
/// callers may subscribe.
pub(crate) fn authorize_subscribe(caller: &Caller) -> Result<(), A2aError> {
    match caller {
        Caller::Agent(_) => Err(DENIED),
        _ => Ok(()),
    }
}
