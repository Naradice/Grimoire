//! The policy decision: from one committed task event to the durable actions it asks for
//! (ADR-010). Pure over the rows it reads; the manager writes the answer in the same
//! transaction as the event.
//!
//! Defaults are the wake table of doc 05 section 10. Whose policy speaks:
//! * `notification.*` and `escalation.*` belong to the task's *requester* (it is the one who wants
//!   to hear), and `routing.on_complete` to the *assignee's* role (the stage that hands on);
//! * `wake.<intent>` belongs to the agent that would be woken.

use super::manager::{Decider, EventRow, TaskRow};
use super::outbox::{ActionKind, ActionPurpose, NewAction};
use super::policy::Resolved;
use super::resolver::policy_for_task;
use rusqlite::{OptionalExtension, Transaction};
use serde_json::{Value, json};

/// Failure reasons that mean the agent never reported anything: nobody told the requester, so a
/// person is told as well.
const SYSTEM_FAILURES: [&str; 12] = [
    "stalled", "recovery_budget", "root_budget", "deadline", "wait_expired",
    // What Core decided about an external agent's task, which the agent never said.
    "remote_unreachable", "remote_auth", "remote_refused", "remote_task_lost", "remote_removed", "remote_replaced", "delivery_unknown",
];

pub(crate) struct PolicyDecider;

/// Who a message from `source` is for, and why they would be woken: the requester hears the assignee,
/// the assignee hears everyone else. Authorization checks this same recipient (P2-A).
pub(crate) fn message_recipient<'a>(task: &'a TaskRow, source: &str) -> (Option<&'a str>, ActionPurpose) {
    if task.assignee_agent.as_deref() == Some(source) {
        (task.requester_agent.as_deref(), ActionPurpose::RequesterInput)
    } else {
        (task.assignee_agent.as_deref(), ActionPurpose::AssigneeInput)
    }
}

fn wake(task: &TaskRow, purpose: ActionPurpose, agent: &str) -> NewAction {
    let mut action = NewAction::new(ActionKind::Wake, purpose, &task.task_id);
    action.target = json!({ "agent": agent });
    action
}

fn escalate(task: &TaskRow, reason: &str, detail: Value) -> NewAction {
    let mut action = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &task.task_id);
    action.effect_key = format!("escalate:{}:{reason}", task.task_id);
    action.target = json!({ "to": "person", "reason": reason, "detail": detail });
    action
}

/// What a `notification.*` value asks for.
pub(super) fn notify(task: &TaskRow, value: &str, purpose: ActionPurpose, reason: &str) -> Vec<NewAction> {
    match value {
        "none" => Vec::new(),
        named if named.starts_with("notify:agent:") => vec![wake(task, purpose, &named["notify:agent:".len()..])],
        "escalate" => vec![escalate(task, reason, Value::Null)],
        "notify:workflow_owner" => task
            .workflow_owner
            .as_deref()
            .or(task.requester_agent.as_deref())
            .map(|agent| vec![wake(task, purpose, agent)])
            .unwrap_or_default(),
        _ => task.requester_agent.as_deref().map(|agent| vec![wake(task, purpose, agent)]).unwrap_or_default(),
    }
}

fn setting<'a>(policy: &'a Resolved, key: &str, default: &'a str) -> &'a str {
    policy.defaults.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// Whether the thread serving the task has put a question in the person's inbox since its latest turn began.
fn asked_a_person(tx: &Transaction<'_>, task: &TaskRow) -> rusqlite::Result<bool> {
    // A database that never had the inbox tools has no questions.
    let kept: bool = tx.query_row(
        "SELECT COUNT(*) = 2 FROM sqlite_master WHERE type = 'table' AND name IN ('grimoire_tool_items', 'run_snapshots')",
        [],
        |r| r.get(0),
    )?;
    if !kept {
        return Ok(false);
    }
    // A task made by delegation names no serving thread: it is the one its assignee was last woken on.
    let thread: Option<String> = match &task.serving_thread {
        Some(thread) => Some(thread.clone()),
        None => tx
            .query_row(
                "SELECT r.thread_id FROM wake_dispatches d
                   JOIN workflow_operations o ON o.operation_id = d.dispatch_id AND o.action = 'start_run'
                   JOIN runs r ON r.id = o.subject_id
                  WHERE d.task_id = ?1 AND d.agent_id = ?2 ORDER BY r.rowid DESC LIMIT 1",
                rusqlite::params![task.task_id, task.assignee_agent],
                |r| r.get(0),
            )
            .optional()?,
    };
    let Some(thread) = thread else { return Ok(false) };
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM grimoire_tool_items
          WHERE thread_id = ?1 AND state IN ('queued', 'sent')
            AND created_at >= (SELECT MAX(s.created_at_ms) FROM runs r JOIN run_snapshots s ON s.run_id = r.id
                                 WHERE r.thread_id = ?1))",
        [thread],
        |r| r.get(0),
    )
}

fn asked_and_unanswered(tx: &Transaction<'_>, task: &TaskRow, asker: &str, answer: &EventRow) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM task_events q
          WHERE q.task_id = ?1 AND q.kind = 'message' AND q.source = ?2 AND json_extract(q.payload_json, '$.intent') = 'question'
            AND q.rowid > COALESCE((SELECT MAX(a.rowid) FROM task_events a
                  WHERE a.task_id = ?1 AND a.kind = 'message' AND a.source = ?3 AND a.event_id != ?4
                    AND json_extract(a.payload_json, '$.intent') = 'answer'), 0))",
        rusqlite::params![task.task_id, asker, answer.source, answer.event_id],
        |r| r.get(0),
    )
}

fn approval_wait(tx: &Transaction<'_>, task: &TaskRow, value: &str) -> rusqlite::Result<Vec<NewAction>> {
    if value == "none" {
        return Ok(Vec::new());
    }
    let (question, run): (String, String) = tx.query_row(
        "SELECT json_extract(payload_json, '$.questionId'), json_extract(payload_json, '$.runId') FROM task_events
          WHERE task_id = ?1 AND kind = 'approval_wait' ORDER BY seq DESC LIMIT 1",
        [&task.task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let waits: i64 = tx.query_row(
        "SELECT COUNT(*) FROM task_events WHERE task_id = ?1 AND kind = 'approval_wait'
            AND json_extract(payload_json, '$.runId') = ?2 AND json_extract(payload_json, '$.entered')",
        rusqlite::params![task.task_id, run],
        |r| r.get(0),
    )?;
    let mut actions = if waits == 1 && value != "escalate" {
        notify(task, value, ActionPurpose::RequesterInput, "auth_required")
    } else {
        Vec::new()
    };
    let mut told = escalate(task, "auth_required", json!({ "approval": question }));
    told.effect_key = format!("escalate:{}:approval:{question}", task.task_id);
    actions.push(told);
    Ok(actions)
}

impl Decider for PolicyDecider {
    fn decide(&self, tx: &Transaction<'_>, task: &TaskRow, event: &EventRow) -> rusqlite::Result<Vec<NewAction>> {
        // The Task service reads an attempt itself: it is woken once and tells nobody anything.
        if !matches!(event.kind.as_str(), "task_created" | "released") && crate::attempts::is_attempt(tx, &task.task_id)? {
            return Ok(Vec::new());
        }
        match event.kind.as_str() {
            // A new task, or a held one released: the assignee is told there is work. Whatever
            // else is decided for the same agent in the same transaction joins this wake.
            "task_created" | "released" => Ok(match (task.assignee_agent.as_deref(), task.hold_reason.as_deref()) {
                (Some(agent), None) if task.state == super::model::TaskState::Submitted => {
                    vec![wake(task, ActionPurpose::AssigneeInput, agent)]
                }
                _ => Vec::new(),
            }),
            "status_update" => {
                let to = event.payload.get("to").and_then(Value::as_str).unwrap_or_default();
                let requester = policy_for_task(tx, &task.task_id, task.requester_agent.as_deref())?;
                match to {
                    "TASK_STATE_COMPLETED" => {
                        let synchronization =
                            requester.defaults.get("synchronization.default").and_then(Value::as_str);
                        let assignee = policy_for_task(tx, &task.task_id, task.assignee_agent.as_deref())?;
                        let next = assignee.defaults.get("routing.on_complete");
                        // A stage that hands on has not finished the work: nobody is told until the last one,
                        // unless the requester's role asks to hear of each.
                        let handed_on = next.is_some() && !requester.defaults.contains_key("notification.completed");
                        let mut actions = if handed_on || super::groups::holds_completion(tx, task, synchronization)? {
                            Vec::new()
                        } else {
                            notify(
                                task,
                                setting(&requester, "notification.completed", "notify:requester"),
                                ActionPurpose::CompletionNotice,
                                "task_completed",
                            )
                        };
                        let debounce = requester.defaults.get("wake.debounce_ms").and_then(Value::as_i64);
                        if let Some(debounce) = debounce.filter(|ms| *ms > 0) {
                            for action in actions.iter_mut().filter(|a| a.kind == ActionKind::Wake) {
                                action.target["debounceMs"] = json!(debounce);
                                action.target["debounceThread"] =
                                    json!(task.requester_thread.as_deref().unwrap_or_default());
                            }
                        }
                        if let Some(next) = next {
                            let mut route = NewAction::new(ActionKind::CreateRoutedTask, ActionPurpose::Routing, &task.task_id);
                            route.effect_key = format!("route:{}:on_complete", task.task_id);
                            route.target = json!({
                                "ruleId": "on_complete",
                                "assigneeAgent": next.get("assigneeAgent"),
                                "assigneeRole": next.get("assigneeRole"),
                                "instruction": next.get("instruction"),
                            });
                            actions.push(route);
                        }
                        Ok(actions)
                    }
                    "TASK_STATE_FAILED" | "TASK_STATE_REJECTED" => {
                        let reason = event.payload.get("failureReason").and_then(Value::as_str).unwrap_or("failed");
                        let mut actions = notify(
                            task,
                            setting(&requester, "notification.failed", "notify:requester"),
                            ActionPurpose::FailureNotice,
                            "task_failed",
                        );
                        let wanted = setting(&requester, "escalation.on_failed", "none") == "person"
                            || SYSTEM_FAILURES.contains(&reason)
                            || task.requester_agent.is_none();
                        if wanted && !actions.iter().any(|a| a.kind == ActionKind::Escalate) {
                            actions.push(escalate(task, "task_failed", json!({ "failureReason": reason })));
                        }
                        Ok(actions)
                    }
                    // Where the assignee asked a person in this same turn, the input is the person's to give:
                    // waking the requester would buy a turn with nothing to do. A policy that names who hears
                    // of this is followed as written, and a question for the requester is a message to it.
                    "TASK_STATE_INPUT_REQUIRED"
                        if !requester.defaults.contains_key("notification.input_required") && asked_a_person(tx, task)? =>
                    {
                        Ok(Vec::new())
                    }
                    // It waits because its requester said so.
                    "TASK_STATE_INPUT_REQUIRED"
                        if event.source == "scheduler" && super::manager::standing_by(tx, task)? =>
                    {
                        Ok(Vec::new())
                    }
                    // A wait holds the task: nothing is wanted of the requester.
                    "TASK_STATE_INPUT_REQUIRED" if crate::task_waits::held(tx, &task.task_id)? => Ok(Vec::new()),
                    "TASK_STATE_INPUT_REQUIRED" => Ok(notify(
                        task,
                        setting(&requester, "notification.input_required", "notify:requester"),
                        ActionPurpose::RequesterInput,
                        "input_required",
                    )),
                    // A run of the assignee waits for a permission: the requester hears once for that run,
                    // and the person, who alone can answer, at each new wait.
                    "TASK_STATE_AUTH_REQUIRED" if event.source == super::approval::SOURCE => {
                        approval_wait(tx, task, setting(&requester, "notification.auth_required", "notify:requester"))
                    }
                    "TASK_STATE_AUTH_REQUIRED" => Ok(notify(
                        task,
                        setting(&requester, "notification.auth_required", "escalate"),
                        ActionPurpose::RequesterInput,
                        "auth_required",
                    )),
                    // Work cancelled with a failed group member or dependency is listed with that failure.
                    "TASK_STATE_CANCELED"
                        if event.source.as_str() != task.requester_agent.as_deref().unwrap_or("")
                            && !matches!(event.source.as_str(), "group" | "dependency") => Ok(notify(
                        task,
                        setting(&requester, "notification.canceled", "notify:requester"),
                        ActionPurpose::FailureNotice,
                        "task_canceled",
                    )),
                    // SUBMITTED and WORKING are progress: stored, shown, not woken, unless the
                    // requester asked to be.
                    "TASK_STATE_WORKING"
                        if event.source != super::approval::SOURCE && setting(&requester, "wake.progress", "no_wake") == "wake" =>
                    {
                        Ok(task.requester_agent.as_deref().map(|a| wake(task, ActionPurpose::RequesterInput, a)).into_iter().collect())
                    }
                    _ => Ok(Vec::new()),
                }
            }
            "artifact_update" => {
                let requester = policy_for_task(tx, &task.task_id, task.requester_agent.as_deref())?;
                if setting(&requester, "wake.progress", "no_wake") == "wake" {
                    return Ok(task.requester_agent.as_deref().map(|a| wake(task, ActionPurpose::RequesterInput, a)).into_iter().collect());
                }
                Ok(Vec::new())
            }
            "serving_thread_closed" => {
                let requester = policy_for_task(tx, &task.task_id, task.requester_agent.as_deref())?;
                Ok(notify(
                    task,
                    setting(&requester, "notification.thread_closed", "notify:requester"),
                    ActionPurpose::RequesterInput,
                    "thread_closed",
                ))
            }
            "message" => {
                let intent = event.payload.get("intent").and_then(Value::as_str).unwrap_or("info");
                if intent == super::manager::STAND_BY {
                    return Ok(Vec::new());
                }
                // The other party of the task. A message between two agents outside it never
                // reaches this event: the endpoint refuses it.
                let (recipient, purpose) = message_recipient(task, &event.source);
                let Some(recipient) = recipient else { return Ok(Vec::new()) };
                if recipient == event.source {
                    return Ok(Vec::new());
                }
                // A task waiting for input is resumed by whatever is said to its assignee.
                let answers = event.payload.get("resumes").and_then(Value::as_bool) == Some(true);
                let default = match intent {
                    "question" | "revision_request" => "wake",
                    // An answer is heard by whoever asked and has not been answered since.
                    "answer" if asked_and_unanswered(tx, task, recipient, event)? => "wake",
                    _ if answers => "wake",
                    _ => "no_wake",
                };
                let policy = policy_for_task(tx, &task.task_id, Some(recipient))?;
                if setting(&policy, &format!("wake.{intent}"), default) == "wake" {
                    return Ok(vec![wake(task, purpose, recipient)]);
                }
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
}
