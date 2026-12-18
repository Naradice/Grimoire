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

use super::manager::{A2aError, NewTask, TaskRow};
use super::resolver;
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

/// May `caller` start a task for `new`? An agent creates tasks only as itself, only for an agent whose
/// role its policy allows it to delegate to; delegation is closed unless a role opens it.
pub(crate) fn authorize_create(tx: &Transaction<'_>, caller: &Caller, new: &NewTask) -> Result<(), A2aError> {
    registered(tx, caller)?;
    let Caller::Agent(id) = caller else { return Ok(()) };
    if new.requester_agent.as_deref() != Some(id.as_str()) {
        return Err(DENIED);
    }
    if let Some(assignee) = new.assignee_agent.as_deref() {
        let role = resolver::resolve_agent(tx, assignee)?.and_then(|a| a.role_id).ok_or(DENIED)?;
        if !resolver::can_delegate(tx, id, &role)? {
            return Err(DENIED);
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
            // A party, and permitted to reach the party on the other side by policy.
            is_party(task, id) && {
                let others: Vec<&str> = [&task.requester_agent, &task.assignee_agent, &task.workflow_owner]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .filter(|p| *p != id)
                    .collect();
                let mut ok = others.is_empty();
                for other in others {
                    ok |= resolver::can_message(tx, id, other, Some(task))?;
                }
                ok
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
