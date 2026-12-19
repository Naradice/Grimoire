//! Phase 1 acceptance tests (docs/a2a/08). A "crash" is what SQLite leaves behind: a
//! transaction that is dropped uncommitted, or a database reopened by a new `Runs`.

use super::executors::BuiltinExecutor;
use super::manager::{
    self, A2aError, ApplyStatus, Ctx, Decider, EventRow, Mechanism, MessageOutcome, NewTask, NoDecider, Recovery,
    RecoveryLimits, Remote, StatusOutcome, TaskFilter, TaskRow,
};
use super::model::{Artifact, Message, Part, Role, TaskState};
use super::outbox::{
    self, ActionKind, ActionPurpose, ActionRow, Applied, EffectMode, Enqueued, ExecError, Executor, Finish, NewAction,
};
use super::policy::{self, AllowedRole, Layer, PolicyDocument};
use super::waits::{self, OnDeadline, RegisterWait, WaitCaps, WaitKind};
use crate::events::DurableEvent;
use crate::runs::Runs;
use rusqlite::Transaction;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;

pub(super) const T0: i64 = 1_000_000;

pub(super) struct Db {
    pub(super) path: PathBuf,
}

impl Db {
    pub(super) fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("grimoire-a2a-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self { path: dir.join("core.sqlite") }
    }

    /// Opening is also what a restart is.
    pub(super) fn open(&self) -> Runs {
        Runs::open(&self.path, 1024).unwrap()
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub(super) fn run<T>(
    runs: &Runs,
    now: i64,
    decider: &dyn Decider,
    change: impl FnOnce(&Transaction<'_>, &mut Ctx<'_>) -> Result<T, A2aError>,
) -> Result<T, A2aError> {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now, decider);
        let value = change(tx, &mut ctx)?;
        Ok((value, ctx.feed))
    })
}

pub(super) fn sql<T>(runs: &Runs, change: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>) -> T {
    runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((change(tx)?, Vec::<DurableEvent>::new()))).unwrap()
}

pub(super) fn thread(runs: &Runs, id: &str) {
    sql(runs, |tx| tx.execute("INSERT OR IGNORE INTO threads (id) VALUES (?1)", [id]));
}

pub(super) fn message(id: &str, intent: &str) -> Message {
    Message {
        message_id: id.to_owned(),
        context_id: None,
        task_id: None,
        role: Role::Agent,
        parts: vec![Part::text("hello")],
        metadata: Some(json!({ "grimoire.intent": intent })),
        extensions: Vec::new(),
        reference_task_ids: Vec::new(),
    }
}

pub(super) fn new_task(mechanism: Mechanism, thread_id: Option<&str>) -> NewTask {
    let mut new = NewTask::new(mechanism);
    new.requester_agent = Some("pm".into());
    new.assignee_agent = Some("dev".into());
    new.serving_thread = thread_id.map(str::to_owned);
    new
}

pub(super) fn make(runs: &Runs, mechanism: Mechanism, thread_id: Option<&str>) -> TaskRow {
    if let Some(id) = thread_id {
        thread(runs, id);
    }
    run(runs, T0, &NoDecider, |tx, ctx| manager::create_task(tx, ctx, new_task(mechanism, thread_id))).unwrap()
}

pub(super) fn status(runs: &Runs, now: i64, id: &str, to: TaskState) -> StatusOutcome {
    run(runs, now, &NoDecider, |tx, ctx| {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus { task_id: id, to, message: None, source: "dev", event_id: None, failure_reason: None },
        )
    })
    .unwrap()
}

pub(super) fn row(runs: &Runs, id: &str) -> TaskRow {
    sql(runs, |tx| Ok(manager::read_task(tx, id).unwrap()))
}

pub(super) fn actions(runs: &Runs, id: &str) -> Vec<ActionRow> {
    sql(runs, |tx| outbox::actions_for_task(tx, id))
}

pub(super) fn events(runs: &Runs, id: &str, kind: &str) -> i64 {
    sql(runs, |tx| {
        tx.query_row("SELECT COUNT(*) FROM task_events WHERE task_id = ?1 AND kind = ?2", [id, kind], |r| r.get(0))
    })
}

/// A decider that answers every event with a fixed rule.
struct Rule(Box<dyn Fn(&TaskRow, &EventRow) -> Vec<NewAction>>);

impl Decider for Rule {
    fn decide(&self, _: &Transaction<'_>, task: &TaskRow, event: &EventRow) -> rusqlite::Result<Vec<NewAction>> {
        Ok((self.0)(task, event))
    }
}

/// Writes one row per applied action, in the transaction that marks it done.
struct Recording {
    fail_with: RefCell<Vec<ExecError>>,
}

impl Recording {
    fn ok() -> Self {
        Self { fail_with: RefCell::new(Vec::new()) }
    }
}

impl Executor for Recording {
    fn apply(&self, tx: &Transaction<'_>, action: &ActionRow, _: i64, _: &mut Vec<DurableEvent>) -> Result<Applied, ExecError> {
        if let Some(error) = self.fail_with.borrow_mut().pop() {
            return Err(error);
        }
        tx.execute("CREATE TABLE IF NOT EXISTS test_effects (effect TEXT, task_id TEXT, purpose TEXT)", [])
            .map_err(|e| ExecError::Retry(e.to_string()))?;
        tx.execute(
            "INSERT INTO test_effects VALUES (?1, ?2, ?3)",
            [&action.effect_key, &action.task_id, &action.purpose],
        )
        .map_err(|e| ExecError::Retry(e.to_string()))?;
        Ok(Applied { result_ref: Some(format!("effect-{}", action.action_id)) })
    }
}

pub(super) fn effects(runs: &Runs) -> i64 {
    sql(runs, |tx| {
        tx.execute("CREATE TABLE IF NOT EXISTS test_effects (effect TEXT, task_id TEXT, purpose TEXT)", [])?;
        tx.query_row("SELECT COUNT(*) FROM test_effects", [], |r| r.get(0))
    })
}

pub(super) fn wake(task: &str, purpose: ActionPurpose, trigger: &str) -> NewAction {
    let mut action = NewAction::new(ActionKind::Wake, purpose, task);
    action.trigger_event_id = trigger.to_owned();
    action
}

pub(super) fn claim(runs: &Runs, now: i64, lease: i64) -> Option<outbox::Claimed> {
    sql(runs, |tx| outbox::claim_next(tx, now, lease))
}

pub(super) fn execute(runs: &Runs, now: i64, claimed: &outbox::Claimed, executor: &dyn Executor) -> Finish {
    sql(runs, |tx| {
        let mut feed = Vec::new();
        outbox::execute_claimed(tx, now, claimed, executor, &mut feed)
    })
}

// ---- Tasks, states, threads ------------------------------------------------------------

#[test]
fn a_task_is_created_read_and_written_in_a2a_json() {
    let db = Db::new("create");
    let runs = db.open();
    let task = run(&runs, T0, &NoDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.message = Some(message("m1", "question"));
        manager::create_task(tx, ctx, new)
    })
    .unwrap();
    assert_eq!(task.state, TaskState::Submitted);
    let read = sql(&runs, |tx| Ok(manager::get_task(tx, &task.task_id, None, true).unwrap()));
    let json = serde_json::to_value(&read).unwrap();
    assert_eq!(json["status"]["state"], "TASK_STATE_SUBMITTED");
    assert_eq!(json["id"], task.task_id);
    assert_eq!(json["history"][0]["messageId"], "m1");
    assert_eq!(json["metadata"]["grimoire.mechanism"], "managed");
    assert_eq!(events(&runs, &task.task_id, "task_created"), 1);
}

#[test]
fn an_illegal_transition_is_recorded_not_applied_and_a_repeat_changes_nothing() {
    let db = Db::new("transition");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    assert!(matches!(status(&runs, T0, &task.task_id, TaskState::Completed), StatusOutcome::Rejected { .. }));
    assert_eq!(row(&runs, &task.task_id).state, TaskState::Submitted);
    assert_eq!(events(&runs, &task.task_id, "rejected_transition"), 1);

    assert!(matches!(status(&runs, T0, &task.task_id, TaskState::Working), StatusOutcome::Applied(_)));
    assert!(matches!(status(&runs, T0, &task.task_id, TaskState::Completed), StatusOutcome::Applied(_)));
    assert!(matches!(status(&runs, T0, &task.task_id, TaskState::Completed), StatusOutcome::NoOp(_)));
    assert!(matches!(status(&runs, T0, &task.task_id, TaskState::Working), StatusOutcome::Rejected { .. }));
    assert_eq!(row(&runs, &task.task_id).state, TaskState::Completed);
}

#[test]
fn the_same_report_twice_is_one_event() {
    let db = Db::new("replay");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let report = |runs: &Runs| {
        run(runs, T0, &NoDecider, |tx, ctx| {
            manager::apply_status(
                tx,
                ctx,
                ApplyStatus {
                    task_id: &task.task_id,
                    to: TaskState::Working,
                    message: None,
                    source: "dev",
                    event_id: Some("evt-fixed".into()),
                    failure_reason: None,
                },
            )
        })
        .unwrap()
    };
    assert!(matches!(report(&runs), StatusOutcome::Applied(_)));
    assert!(matches!(report(&runs), StatusOutcome::Replayed(_)));
    assert_eq!(events(&runs, &task.task_id, "status_update"), 1);
}

#[test]
fn a_thread_serves_tasks_one_after_another_never_two_at_once() {
    let db = Db::new("sequential");
    let runs = db.open();
    let first = make(&runs, Mechanism::Managed, Some("th-1"));
    let second = make(&runs, Mechanism::Managed, Some("th-1"));
    assert!(matches!(status(&runs, T0, &first.task_id, TaskState::Working), StatusOutcome::Applied(_)));
    // Two tasks are assigned to the thread; only one may be executing.
    let busy = run(&runs, T0, &NoDecider, |tx, ctx| {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus { task_id: &second.task_id, to: TaskState::Working, message: None, source: "dev", event_id: None, failure_reason: None },
        )
    });
    assert!(matches!(busy, Err(A2aError::ThreadBusy)));
    // An interrupted task is not executing and does not hold the thread.
    status(&runs, T0, &first.task_id, TaskState::InputRequired);
    assert!(matches!(status(&runs, T0, &second.task_id, TaskState::Working), StatusOutcome::Applied(_)));
    status(&runs, T0, &second.task_id, TaskState::Completed);
    assert!(matches!(status(&runs, T0, &first.task_id, TaskState::Working), StatusOutcome::Applied(_)));
    assert_eq!(row(&runs, &first.task_id).serving_thread.as_deref(), Some("th-1"));
}

#[test]
fn the_database_itself_refuses_two_working_tasks_on_one_thread() {
    let db = Db::new("index");
    let runs = db.open();
    let a = make(&runs, Mechanism::Managed, Some("th-1"));
    let b = make(&runs, Mechanism::Managed, Some("th-1"));
    status(&runs, T0, &a.task_id, TaskState::Working);
    let result = runs.with_transaction(|tx| {
        tx.execute("UPDATE tasks SET state = 'TASK_STATE_WORKING' WHERE task_id = ?1", [&b.task_id])?;
        Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
    });
    assert!(result.is_err());
}

#[test]
fn closing_a_thread_leaves_the_task_alive_and_unserved_and_only_cancel_ends_it() {
    let db = Db::new("close");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, Some("th-1"));
    status(&runs, T0, &task.task_id, TaskState::Working);
    let touched = run(&runs, T0, &NoDecider, |tx, ctx| manager::thread_closed(tx, ctx, "th-1", "plugin")).unwrap();
    assert_eq!(touched, vec![task.task_id.clone()]);
    let after = row(&runs, &task.task_id);
    assert_eq!(after.state, TaskState::Working);
    assert_eq!(after.serving_thread, None);
    assert_eq!(events(&runs, &task.task_id, "serving_thread_closed"), 1);
    // The thread row is still there: the task and the thread are independent.
    assert_eq!(sql(&runs, |tx| tx.query_row("SELECT COUNT(*) FROM threads WHERE id = 'th-1'", [], |r| r.get::<_, i64>(0))), 1);

    let cancelled = run(&runs, T0, &NoDecider, |tx, ctx| manager::cancel_task(tx, ctx, &task.task_id, "pm")).unwrap();
    assert_eq!(cancelled.state, TaskState::Canceled);
    // Cancelling again is harmless; cancelling a task that ended another way is an error.
    assert!(run(&runs, T0, &NoDecider, |tx, ctx| manager::cancel_task(tx, ctx, &task.task_id, "pm")).is_ok());
    let done = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &done.task_id, TaskState::Working);
    status(&runs, T0, &done.task_id, TaskState::Completed);
    assert!(matches!(
        run(&runs, T0, &NoDecider, |tx, ctx| manager::cancel_task(tx, ctx, &done.task_id, "pm")),
        Err(A2aError::NotCancelable)
    ));
}

#[test]
fn reassigning_binds_a_new_thread_without_touching_the_state() {
    let db = Db::new("reassign");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, Some("th-1"));
    thread(&runs, "th-2");
    status(&runs, T0, &task.task_id, TaskState::Working);
    run(&runs, T0, &NoDecider, |tx, ctx| manager::thread_closed(tx, ctx, "th-1", "plugin")).unwrap();
    let moved = run(&runs, T0, &NoDecider, |tx, ctx| {
        manager::reassign_task(tx, ctx, &task.task_id, Some("th-2"), None, "pm")
    })
    .unwrap();
    assert_eq!(moved.serving_thread.as_deref(), Some("th-2"));
    assert_eq!(moved.state, TaskState::Working);
}

#[test]
fn messages_resume_an_interrupted_task_and_a_finished_task_refuses_them() {
    let db = Db::new("messages");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    status(&runs, T0, &task.task_id, TaskState::InputRequired);
    let outcome = run(&runs, T0, &NoDecider, |tx, ctx| {
        manager::send_message(tx, ctx, &task.task_id, message("a1", "answer"), "pm", &Remote::default())
    })
    .unwrap();
    assert!(matches!(outcome, MessageOutcome::Recorded { resumed: true, .. }));
    assert_eq!(row(&runs, &task.task_id).state, TaskState::Working);
    // The same message id from the same sender is the same message.
    let again = run(&runs, T0, &NoDecider, |tx, ctx| {
        manager::send_message(tx, ctx, &task.task_id, message("a1", "answer"), "pm", &Remote::default())
    })
    .unwrap();
    assert!(matches!(again, MessageOutcome::Replayed(_)));
    assert_eq!(events(&runs, &task.task_id, "message"), 1);

    status(&runs, T0, &task.task_id, TaskState::Completed);
    let refused = run(&runs, T0, &NoDecider, |tx, ctx| {
        manager::send_message(tx, ctx, &task.task_id, message("a2", "info"), "pm", &Remote::default())
    });
    assert!(matches!(refused, Err(A2aError::Unsupported(_))));
}

#[test]
fn a_message_carries_its_own_identity_and_a_peers_message_id_is_scoped_to_the_peer() {
    let db = Db::new("remote-message");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let send = |peer: &str, id: &str, mid: &str| {
        run(&runs, T0, &NoDecider, |tx, ctx| {
            manager::send_message(
                tx,
                ctx,
                &task.task_id,
                message(mid, "info"),
                peer,
                &Remote { peer: Some(peer.into()), message_id: Some(id.into()), ..Remote::default() },
            )
        })
        .unwrap()
    };
    assert!(matches!(send("peer-a", "m-1", "x1"), MessageOutcome::Recorded { .. }));
    // The same remote message id again is a duplicate even under a new local message id.
    assert!(matches!(send("peer-a", "m-1", "x2"), MessageOutcome::Replayed(_)));
    // Another peer may use the same id: it is a different message.
    assert!(matches!(send("peer-b", "m-1", "x3"), MessageOutcome::Recorded { .. }));
    assert_eq!(events(&runs, &task.task_id, "message"), 2);
}

#[test]
fn identical_appended_artifact_data_is_legitimate_and_is_never_deduplicated() {
    let db = Db::new("artifact");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    let chunk = || Artifact {
        artifact_id: "log".into(),
        name: None,
        description: None,
        parts: vec![Part::text("tick")],
        metadata: None,
        extensions: Vec::new(),
    };
    for last in [false, false, true] {
        run(&runs, T0, &NoDecider, |tx, ctx| {
            manager::add_artifact(tx, ctx, &task.task_id, chunk(), true, last, "dev", None)
        })
        .unwrap();
    }
    assert_eq!(events(&runs, &task.task_id, "artifact_update"), 3);
    let read = sql(&runs, |tx| Ok(manager::get_task(tx, &task.task_id, Some(0), true).unwrap()));
    assert_eq!(read.artifacts.len(), 1);
    assert_eq!(read.artifacts[0].parts.len(), 3);
}

#[test]
fn tasks_are_listed_newest_first_in_cursor_pages() {
    let db = Db::new("list");
    let runs = db.open();
    let mut ids = Vec::new();
    for n in 0..5 {
        let task = run(&runs, T0 + n, &NoDecider, |tx, ctx| manager::create_task(tx, ctx, new_task(Mechanism::Managed, None))).unwrap();
        ids.push(task.task_id);
    }
    let page = |token: Option<String>| {
        sql(&runs, |tx| {
            Ok(manager::list_tasks(tx, &TaskFilter { page_size: Some(2), page_token: token, ..TaskFilter::default() }, false).unwrap())
        })
    };
    let first = page(None);
    assert_eq!(first.tasks.len(), 2);
    assert_eq!(first.tasks[0].id, ids[4]);
    let second = page(Some(first.next_page_token));
    let third = page(Some(second.next_page_token.clone()));
    assert_eq!(second.tasks[0].id, ids[2]);
    assert_eq!(third.tasks.len(), 1);
    assert_eq!(third.next_page_token, "");
}

// ---- R2-01: what survives a terminal transition --------------------------------------

#[test]
fn every_purpose_has_a_stated_validity() {
    use ActionPurpose::*;
    use outbox::Validity::*;
    let expected = [
        (AssigneeInput, ObsoleteOnTerminal),
        (StallResume, ObsoleteOnTerminal),
        (WaitSatisfied, ObsoleteOnTerminal),
        (WaitExpired, ObsoleteOnTerminal),
        (TimerFired, ObsoleteOnTerminal),
        (CompletionNotice, SurvivesTerminal),
        (FailureNotice, SurvivesTerminal),
        (Routing, SurvivesTerminal),
        (Dependency, SurvivesTerminal),
        (Escalation, SurvivesTerminal),
    ];
    for (purpose, validity) in expected {
        assert_eq!(purpose.validity(), validity, "{purpose:?}");
    }
}

#[test]
fn ending_a_task_drops_what_only_mattered_while_it_ran_and_keeps_what_follows_from_it() {
    let db = Db::new("terminal");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    // Queued while the task was running: a stall resume (obsolete) and a routing action (follows).
    sql(&runs, |tx| {
        outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::StallResume, "e1"))?;
        let mut route = NewAction::new(ActionKind::CreateRoutedTask, ActionPurpose::Routing, &task.task_id);
        route.trigger_event_id = "e2".into();
        route.effect_key = "route:rule-1".into();
        outbox::enqueue(tx, T0, &route)?;
        let mut notice = wake(&task.task_id, ActionPurpose::CompletionNotice, "e3");
        notice.effect_key = format!("wake:{}:notice", task.task_id);
        outbox::enqueue(tx, T0, &notice)?;
        Ok(())
    });
    status(&runs, T0, &task.task_id, TaskState::Completed);
    let by_purpose = |purpose: &str| actions(&runs, &task.task_id).into_iter().find(|a| a.purpose == purpose).unwrap();
    assert_eq!(by_purpose("stall_resume").status, "abandoned");
    assert_eq!(by_purpose("stall_resume").abandon_reason.as_deref(), Some("task_ended"));
    assert_eq!(by_purpose("routing").status, "pending");
    assert_eq!(by_purpose("completion_notice").status, "pending");
}

#[test]
fn the_terminal_events_own_actions_are_made_and_run() {
    let db = Db::new("terminal-own");
    let runs = db.open();
    let rule = Rule(Box::new(|task, event| {
        if event.kind != "status_update" {
            return Vec::new();
        }
        match event.payload["to"].as_str() {
            Some("TASK_STATE_COMPLETED") => {
                let mut notice = NewAction::new(ActionKind::Wake, ActionPurpose::CompletionNotice, &task.task_id);
                notice.effect_key = format!("notice:{}", task.task_id);
                let mut route = NewAction::new(ActionKind::CreateRoutedTask, ActionPurpose::Routing, &task.task_id);
                route.effect_key = format!("route:{}:next", task.task_id);
                vec![notice, route]
            }
            Some("TASK_STATE_FAILED") => {
                let mut escalate = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &task.task_id);
                escalate.effect_key = format!("escalate:{}", task.task_id);
                vec![escalate]
            }
            _ => Vec::new(),
        }
    }));
    let finish = |to: TaskState| {
        let task = make(&runs, Mechanism::Managed, None);
        run(&runs, T0, &rule, |tx, ctx| {
            for state in [TaskState::Working, to] {
                manager::apply_status(
                    tx,
                    ctx,
                    ApplyStatus { task_id: &task.task_id, to: state, message: None, source: "dev", event_id: None, failure_reason: None },
                )?;
            }
            Ok(())
        })
        .unwrap();
        task.task_id
    };
    let completed = finish(TaskState::Completed);
    let failed = finish(TaskState::Failed);
    let kinds = |id: &str| -> Vec<(String, String)> {
        let mut all: Vec<_> = actions(&runs, id).into_iter().map(|a| (a.kind, a.status)).collect();
        all.sort();
        all
    };
    assert_eq!(
        kinds(&completed),
        vec![("CreateRoutedTask".to_owned(), "pending".to_owned()), ("Wake".to_owned(), "pending".to_owned())]
    );
    assert_eq!(kinds(&failed), vec![("Escalate".to_owned(), "pending".to_owned())]);
    // And they are claimed and applied although their task has ended.
    let executor = Recording::ok();
    let mut applied = 0;
    while let Some(claimed) = claim(&runs, T0, 60_000) {
        assert_eq!(execute(&runs, T0, &claimed, &executor), Finish::Done);
        applied += 1;
    }
    assert_eq!(applied, 3);
}

// ---- R2-02: identity of an action, of its effect, and wake aggregation ---------------

#[test]
fn the_same_decision_replayed_meets_its_own_row() {
    let db = Db::new("replay-action");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let action = wake(&task.task_id, ActionPurpose::AssigneeInput, "e1");
    let first = sql(&runs, |tx| outbox::enqueue(tx, T0, &action));
    let again = sql(&runs, |tx| outbox::enqueue(tx, T0, &action));
    assert!(matches!(first, Enqueued::Created(_)));
    assert!(matches!(again, Enqueued::Replay(_)));
    assert_eq!(actions(&runs, &task.task_id).len(), 1);
}

#[test]
fn different_events_asking_for_one_wake_make_one_pending_wake_that_remembers_both() {
    let db = Db::new("coalesce");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let a = sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e1")));
    let b = sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e2")));
    assert!(matches!(a, Enqueued::Created(_)));
    assert!(matches!(b, Enqueued::Coalesced(_)));
    let all = actions(&runs, &task.task_id);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].merged_events, vec!["e2".to_owned()]);
    // A wake for a different purpose is a different effect and is not swallowed.
    let other = sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::CompletionNotice, "e3")));
    assert!(matches!(other, Enqueued::Created(_)));
    assert_eq!(actions(&runs, &task.task_id).len(), 2);
}

#[test]
fn a_wake_already_executing_does_not_absorb_a_later_one() {
    let db = Db::new("coalesce-executing");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e1")));
    let claimed = claim(&runs, T0, 60_000).unwrap();
    let later = sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e2")));
    assert!(matches!(later, Enqueued::Created(_)), "the agent may have read nothing of e2 yet");
    assert_eq!(execute(&runs, T0, &claimed, &Recording::ok()), Finish::Done);
    assert_eq!(actions(&runs, &task.task_id).len(), 2);
}

#[test]
fn a_once_effect_requested_by_a_different_event_is_a_duplicate() {
    let db = Db::new("once");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let route = |trigger: &str| {
        let mut action = NewAction::new(ActionKind::CreateRoutedTask, ActionPurpose::Routing, &task.task_id);
        action.trigger_event_id = trigger.to_owned();
        action.effect_key = "route:rule-1".into();
        action.effect_mode = EffectMode::Once;
        action
    };
    assert!(matches!(sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e1"))), Enqueued::Created(_)));
    assert!(matches!(sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e2"))), Enqueued::Duplicate(_)));
    // Even after it ran: once is once.
    let claimed = claim(&runs, T0, 60_000).unwrap();
    execute(&runs, T0, &claimed, &Recording::ok());
    assert!(matches!(sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e3"))), Enqueued::Duplicate(_)));
}

#[test]
fn two_waits_satisfied_by_one_burst_wake_the_task_once() {
    let db = Db::new("two-waits");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    for from in ["qa", "reviewer"] {
        run(&runs, T0, &NoDecider, |tx, ctx| {
            waits::register(
                tx,
                ctx,
                RegisterWait {
                    task_id: task.task_id.clone(),
                    kind: WaitKind::MessageFrom,
                    target_ref: Some(from.into()),
                    condition: json!({}),
                    deadline_at_ms: T0 + 60_000,
                    on_deadline: OnDeadline::WakeAssignee,
                    created_by: "dev".into(),
                },
                WaitCaps::default(),
            )
        })
        .unwrap();
    }
    for (from, id) in [("qa", "m1"), ("reviewer", "m2")] {
        run(&runs, T0 + 1, &NoDecider, |tx, ctx| {
            manager::send_message(tx, ctx, &task.task_id, message(id, "answer"), from, &Remote::default())
        })
        .unwrap();
    }
    let wakes: Vec<_> = actions(&runs, &task.task_id).into_iter().filter(|a| a.kind == "Wake").collect();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].merged_events.len(), 1);
    assert_eq!(sql(&runs, |tx| tx.query_row("SELECT COUNT(*) FROM task_waits WHERE status = 'satisfied'", [], |r| r.get::<_, i64>(0))), 2);
}

// ---- T1, T2, T3: crashes around an action --------------------------------------------

#[test]
fn t1_a_crash_after_the_decision_and_before_the_effect_loses_nothing_and_repeats_nothing() {
    let db = Db::new("t1");
    let task_id;
    {
        let runs = db.open();
        let rule = Rule(Box::new(|task, event| {
            if event.kind == "message" { vec![wake(&task.task_id, ActionPurpose::AssigneeInput, "")] } else { Vec::new() }
        }));
        let task = make(&runs, Mechanism::Managed, None);
        task_id = task.task_id.clone();
        status(&runs, T0, &task_id, TaskState::Working);
        run(&runs, T0, &rule, |tx, ctx| {
            manager::send_message(tx, ctx, &task_id, message("m1", "question"), "pm", &Remote::default())
        })
        .unwrap();
        // Event, state and action were committed together. The process dies here.
    }
    let runs = db.open();
    assert_eq!(effects(&runs), 0);
    let pending = actions(&runs, &task_id);
    assert_eq!((pending.len(), pending[0].status.as_str()), (1, "pending"));
    let executor = Recording::ok();
    let claimed = claim(&runs, T0 + 10, 60_000).unwrap();
    assert_eq!(execute(&runs, T0 + 10, &claimed, &executor), Finish::Done);
    assert!(claim(&runs, T0 + 10, 60_000).is_none());
    assert_eq!(effects(&runs), 1);
}

#[test]
fn t1_a_crash_inside_the_event_transaction_leaves_neither_the_event_nor_the_action() {
    let db = Db::new("t1-inside");
    let runs = db.open();
    let rule = Rule(Box::new(|task, event| {
        if event.kind == "message" { vec![wake(&task.task_id, ActionPurpose::AssigneeInput, "")] } else { Vec::new() }
    }));
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    let crashed = run(&runs, T0, &rule, |tx, ctx| {
        manager::send_message(tx, ctx, &task.task_id, message("m1", "question"), "pm", &Remote::default())?;
        Err::<(), _>(A2aError::Invalid("the process died before COMMIT"))
    });
    assert!(crashed.is_err());
    assert_eq!(events(&runs, &task.task_id, "message"), 0);
    assert!(actions(&runs, &task.task_id).is_empty());
    // The producer retries by its message id and gets exactly one of each.
    run(&runs, T0, &rule, |tx, ctx| {
        manager::send_message(tx, ctx, &task.task_id, message("m1", "question"), "pm", &Remote::default())
    })
    .unwrap();
    assert_eq!(events(&runs, &task.task_id, "message"), 1);
    assert_eq!(actions(&runs, &task.task_id).len(), 1);
}

#[test]
fn t2_a_crash_after_the_effect_was_applied_but_before_done_cannot_happen_and_one_before_commit_runs_it_once() {
    let db = Db::new("t2");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e1")));
    let executor = Recording::ok();

    // (a) The effect ran and the process died before the transaction committed.
    let claimed = claim(&runs, T0, 1_000).unwrap();
    let crashed = runs.with_transaction(|tx| {
        let mut feed = Vec::new();
        outbox::execute_claimed(tx, T0, &claimed, &executor, &mut feed)?;
        Err::<((), Vec<DurableEvent>), rusqlite::Error>(rusqlite::Error::InvalidQuery)
    });
    assert!(crashed.is_err());
    assert_eq!(effects(&runs), 0, "the effect and its completion are one transaction");
    assert_eq!(actions(&runs, &task.task_id)[0].status, "executing");

    // Restart: the lease has run out, the action is made pending and runs, once.
    let runs = {
        drop(runs);
        db.open()
    };
    assert_eq!(sql(&runs, |tx| outbox::recover(tx, T0 + 2_000)), 1);
    let claimed = claim(&runs, T0 + 2_000, 1_000).unwrap();
    assert_eq!(execute(&runs, T0 + 2_000, &claimed, &executor), Finish::Done);

    // (b) The process dies after the commit: nothing is left to repeat.
    let runs = {
        drop(runs);
        db.open()
    };
    assert_eq!(sql(&runs, |tx| outbox::recover(tx, T0 + 10_000)), 0);
    assert!(claim(&runs, T0 + 10_000, 1_000).is_none());
    assert_eq!(effects(&runs), 1);
}

#[test]
fn t2_a_worker_whose_lease_ran_out_cannot_apply_an_action_another_worker_holds() {
    let db = Db::new("t2-stale");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::AssigneeInput, "e1")));
    let slow = claim(&runs, T0, 1_000).unwrap();
    sql(&runs, |tx| outbox::recover(tx, T0 + 5_000));
    let fast = claim(&runs, T0 + 5_000, 60_000).unwrap();
    assert_ne!(slow.token, fast.token);
    let executor = Recording::ok();
    assert_eq!(execute(&runs, T0 + 5_001, &slow, &executor), Finish::Stale);
    assert_eq!(execute(&runs, T0 + 5_002, &fast, &executor), Finish::Done);
    assert_eq!(effects(&runs), 1);
}

#[test]
fn t3_a_routed_task_is_made_once_whatever_replays_or_races() {
    let db = Db::new("t3");
    let runs = db.open();
    // The routing target must be a registered agent (execution-time constraint, R3-03).
    sql(&runs, |tx| {
        tx.execute("INSERT INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        tx.execute("INSERT INTO agents (id, name, project_id, status, updated_at_ms) VALUES ('developer', 'D', 'p1', 'active', 0)", [])
    });
    let mut source = new_task(Mechanism::Managed, None);
    source.workflow_id = Some("wf-1".into());
    source.workflow_owner = Some("pm".into());
    source.requester_agent = Some("designer-pm".into());
    let source = run(&runs, T0, &NoDecider, |tx, ctx| manager::create_task(tx, ctx, source)).unwrap();
    let route = |trigger: &str| {
        let mut action = NewAction::new(ActionKind::CreateRoutedTask, ActionPurpose::Routing, &source.task_id);
        action.trigger_event_id = trigger.to_owned();
        action.effect_key = format!("route:{}:rule-1", source.task_id);
        action.target = json!({ "ruleId": "rule-1", "assigneeAgent": "developer" });
        action
    };
    // Two different events both decide to route; replay the same one as well.
    sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e1")));
    sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e1")));
    sql(&runs, |tx| outbox::enqueue(tx, T0, &route("e2")));
    assert_eq!(actions(&runs, &source.task_id).len(), 1);

    let claimed = claim(&runs, T0, 60_000).unwrap();
    assert_eq!(execute(&runs, T0, &claimed, &BuiltinExecutor), Finish::Done);
    // A crash that lost the `done` mark re-runs the effect: it ends at the same task.
    sql(&runs, |tx| {
        tx.execute("UPDATE scheduler_actions SET status = 'pending', result_ref = NULL", [])?;
        Ok(())
    });
    let again = claim(&runs, T0 + 1, 60_000).unwrap();
    assert_eq!(execute(&runs, T0 + 1, &again, &BuiltinExecutor), Finish::Done);

    let routed: Vec<TaskRow> = sql(&runs, |tx| {
        let ids: Vec<String> = tx
            .prepare("SELECT task_id FROM tasks WHERE routed_from_task_id = ?1")?
            .query_map([&source.task_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids.iter().map(|id| manager::read_task(tx, id).unwrap()).collect())
    });
    assert_eq!(routed.len(), 1);
    let next = &routed[0];
    assert_eq!(next.root_task_id, source.root_task_id);
    assert_eq!(next.context_id, source.context_id);
    assert_eq!(next.workflow_id.as_deref(), Some("wf-1"));
    assert_eq!(next.depth, 0, "a next stage is not a deeper delegation");
    assert_eq!(next.assignee_agent.as_deref(), Some("developer"));
    assert_eq!(next.requester_agent.as_deref(), Some("pm"), "the next stage answers to the workflow owner");
}

#[test]
fn the_database_refuses_a_second_task_from_the_same_rule() {
    let db = Db::new("t3-index");
    let runs = db.open();
    let source = make(&runs, Mechanism::Managed, None);
    let make_routed = |id: &str| {
        run(&runs, T0, &NoDecider, |tx, ctx| {
            let mut new = new_task(Mechanism::Managed, None);
            new.task_id = Some(id.into());
            new.routed_from_task_id = Some(source.task_id.clone());
            new.routing_rule_id = Some("rule-1".into());
            manager::create_task(tx, ctx, new)
        })
    };
    assert!(make_routed("task-a").is_ok());
    assert!(make_routed("task-b").is_err());
}

// ---- Retry, failure, shadow and legacy ----------------------------------------------

#[test]
fn a_failing_effect_is_retried_with_backoff_then_fails_loudly_once() {
    let db = Db::new("retry");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let mut action = wake(&task.task_id, ActionPurpose::CompletionNotice, "e1");
    action.max_attempts = Some(2);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &action));
    let executor = Recording { fail_with: RefCell::new(vec![ExecError::Retry("no".into()), ExecError::Retry("no".into())]) };

    let first = claim(&runs, T0, 60_000).unwrap();
    assert_eq!(execute(&runs, T0, &first, &executor), Finish::Retried);
    assert!(claim(&runs, T0, 60_000).is_none(), "backed off");
    let due = T0 + outbox::backoff_ms(1);
    let second = claim(&runs, due, 60_000).unwrap();
    assert_eq!(execute(&runs, due, &second, &executor), Finish::Failed);

    let all = actions(&runs, &task.task_id);
    let failed = all.iter().find(|a| a.status == "failed").unwrap();
    assert_eq!(failed.attempts, 2);
    let escalations: Vec<_> = all.iter().filter(|a| a.kind == "Escalate").collect();
    assert_eq!(escalations.len(), 1);
    assert_eq!(escalations[0].target["to"], "person");
}

#[test]
fn an_effect_of_unknown_outcome_is_never_retried() {
    let db = Db::new("unknown");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::CompletionNotice, "e1")));
    let executor = Recording { fail_with: RefCell::new(vec![ExecError::Unknown("connection dropped after write".into())]) };
    let claimed = claim(&runs, T0, 60_000).unwrap();
    assert_eq!(execute(&runs, T0, &claimed, &executor), Finish::Unknown);
    assert!(claim(&runs, T0 + 10_000_000, 60_000).is_none());
    assert_eq!(effects(&runs), 0);
}

#[test]
fn shadow_tasks_record_what_would_be_decided_and_execute_nothing_and_legacy_records_nothing() {
    let db = Db::new("shadow");
    let runs = db.open();
    let shadow = make(&runs, Mechanism::Shadow, None);
    let legacy = make(&runs, Mechanism::Legacy, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&shadow.task_id, ActionPurpose::CompletionNotice, "e1")));
    let skipped = sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&legacy.task_id, ActionPurpose::CompletionNotice, "e1")));
    assert_eq!(skipped, Enqueued::Skipped);
    assert_eq!(actions(&runs, &shadow.task_id)[0].status, "shadow");
    assert!(claim(&runs, T0 + 1_000_000, 60_000).is_none());
    assert!(actions(&runs, &legacy.task_id).is_empty());
}

// ---- R2-04: ownership changes while an action is in flight --------------------------

#[test]
fn a_claimed_action_is_fenced_off_when_the_mechanism_epoch_moves_before_its_effect() {
    let db = Db::new("fence");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::CompletionNotice, "e1")));
    let claimed = claim(&runs, T0, 60_000).unwrap();
    // The emergency hand-off lands between the claim and the effect.
    sql(&runs, |tx| {
        tx.execute(
            "UPDATE tasks SET mechanism_epoch = mechanism_epoch + 1, mechanism = 'legacy' WHERE task_id = ?1",
            [&task.task_id],
        )
    });
    assert_eq!(execute(&runs, T0, &claimed, &Recording::ok()), Finish::Abandoned("fenced"));
    assert_eq!(effects(&runs), 0);
    let left = &actions(&runs, &task.task_id)[0];
    assert_eq!((left.status.as_str(), left.abandon_reason.as_deref()), ("abandoned", Some("fenced")));
}

#[test]
fn a_task_being_handed_off_is_not_claimed_from_and_its_in_flight_action_is_fenced() {
    let db = Db::new("fence-state");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::CompletionNotice, "e1")));
    let claimed = claim(&runs, T0, 60_000).unwrap();
    sql(&runs, |tx| tx.execute("UPDATE tasks SET mechanism_state = 'handing_off' WHERE task_id = ?1", [&task.task_id]));
    assert_eq!(execute(&runs, T0, &claimed, &Recording::ok()), Finish::Abandoned("fenced"));
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::FailureNotice, "e2")));
    assert!(claim(&runs, T0, 60_000).is_none());
}

#[test]
fn a_wake_whose_run_was_failed_at_restart_is_made_pending_again_within_its_budget() {
    let db = Db::new("failed-run");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    thread(&runs, "th-run");
    sql(&runs, |tx| outbox::enqueue(tx, T0, &wake(&task.task_id, ActionPurpose::CompletionNotice, "e1")));
    let claimed = claim(&runs, T0, 60_000).unwrap();
    // The effect created a run row and recorded it as the result.
    struct MakesRun;
    impl Executor for MakesRun {
        fn apply(&self, tx: &Transaction<'_>, _: &ActionRow, _: i64, _: &mut Vec<DurableEvent>) -> Result<Applied, ExecError> {
            tx.execute("INSERT INTO runs (id, thread_id, status) VALUES ('run-x', 'th-run', 'queued')", [])
                .map_err(|e| ExecError::Retry(e.to_string()))?;
            Ok(Applied { result_ref: Some("run-x".into()) })
        }
    }
    assert_eq!(execute(&runs, T0, &claimed, &MakesRun), Finish::Done);
    // Core restarts: the queued run is marked failed, never dispatched (runs.rs).
    // What `reconcile_orphan_provider_runs` writes: the run failed, and the event keeps the status it had.
    let orphan = |previous: &str| {
        sql(&runs, |tx| {
            tx.execute("UPDATE runs SET status = 'failed', error_message = 'core_restarted_before_completion'", [])?;
            crate::events::append(
                tx,
                "run_failed",
                "th-run",
                "run-x",
                json!({ "previousStatus": previous, "failureKind": "core_restarted_before_completion" }),
            )?;
            Ok(())
        })
    };
    // Only queued: the provider was never reached, so the wake is made again.
    orphan("queued");
    assert_eq!(sql(&runs, |tx| outbox::requeue_wakes_of_failed_runs(tx, T0 + 1)), 1);
    let again = &actions(&runs, &task.task_id)[0];
    assert_eq!((again.status.as_str(), again.result_ref.clone()), ("pending", None));
    // A run that really ran is left alone.
    sql(&runs, |tx| tx.execute("UPDATE runs SET status = 'completed', error_message = NULL", []));
    assert_eq!(sql(&runs, |tx| outbox::requeue_wakes_of_failed_runs(tx, T0 + 2)), 0);

    // A run that was `running` may have acted: never retried, and a person is told.
    let db2 = Db::new("failed-run-running");
    let runs2 = db2.open();
    let task2 = make(&runs2, Mechanism::Managed, None);
    thread(&runs2, "th-run");
    sql(&runs2, |tx| outbox::enqueue(tx, T0, &wake(&task2.task_id, ActionPurpose::CompletionNotice, "e1")));
    let claimed = claim(&runs2, T0, 60_000).unwrap();
    assert_eq!(execute(&runs2, T0, &claimed, &MakesRun), Finish::Done);
    sql(&runs2, |tx| {
        tx.execute("UPDATE runs SET status = 'failed', error_message = 'core_restarted_before_completion'", [])?;
        crate::events::append(tx, "run_failed", "th-run", "run-x", json!({ "previousStatus": "running" }))?;
        Ok(())
    });
    assert_eq!(sql(&runs2, |tx| outbox::requeue_wakes_of_failed_runs(tx, T0 + 1)), 1);
    let all = actions(&runs2, &task2.task_id);
    assert_eq!(all.iter().find(|a| a.kind == "Wake").unwrap().status, "unknown");
    assert_eq!(all.iter().filter(|a| a.kind == "Escalate").count(), 1);
}

// ---- R2-03: bounded recovery ---------------------------------------------------------

pub(super) fn limits() -> RecoveryLimits {
    RecoveryLimits { max_consecutive: 2, max_total: 4, root_budget: Some(100), backoff_ms: vec![10, 20] }
}

pub(super) fn turn_end(runs: &Runs, now: i64, id: &str) -> Recovery {
    run(runs, now, &NoDecider, |tx, ctx| manager::turn_ended(tx, ctx, id, &limits())).unwrap()
}

pub(super) fn report_working(runs: &Runs, now: i64, id: &str) {
    // "Still working": a report with no change of state.
    status(runs, now, id, TaskState::Working);
}

#[test]
fn a_task_that_ends_its_turn_without_reporting_is_resumed_a_bounded_number_of_times_then_fails() {
    let db = Db::new("stall");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, Some("th-1"));
    status(&runs, T0, &task.task_id, TaskState::Working);
    assert_eq!(turn_end(&runs, T0, &task.task_id), Recovery::Resumed);
    assert_eq!(turn_end(&runs, T0, &task.task_id), Recovery::Resumed);
    assert_eq!(turn_end(&runs, T0, &task.task_id), Recovery::Failed("stalled"));
    let after = row(&runs, &task.task_id);
    assert_eq!(after.state, TaskState::Failed);
    assert_eq!(after.failure_reason.as_deref(), Some("stalled"));
}

#[test]
fn repeatedly_reporting_working_does_not_buy_unlimited_resumes() {
    let db = Db::new("stall-working");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, Some("th-1"));
    status(&runs, T0, &task.task_id, TaskState::Working);
    let mut resumes = 0;
    for n in 0..20 {
        report_working(&runs, T0 + n, &task.task_id);
        match turn_end(&runs, T0 + n, &task.task_id) {
            Recovery::Resumed => resumes += 1,
            Recovery::Failed(reason) => {
                assert_eq!(reason, "stalled");
                break;
            }
            Recovery::NotNeeded => panic!("a stalled task was thought fine"),
        }
    }
    assert_eq!(resumes, 2);
    assert_eq!(row(&runs, &task.task_id).state, TaskState::Failed);
}

#[test]
fn progress_resets_the_consecutive_count_but_never_the_cumulative_one() {
    let db = Db::new("stall-total");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, Some("th-1"));
    status(&runs, T0, &task.task_id, TaskState::Working);
    let mut resumes = 0;
    let mut failure = None;
    for n in 0..20 {
        // The agent really changes state every time, so it is never "consecutively" stalled...
        status(&runs, T0 + n, &task.task_id, TaskState::InputRequired);
        status(&runs, T0 + n, &task.task_id, TaskState::Working);
        match turn_end(&runs, T0 + n, &task.task_id) {
            Recovery::Resumed => resumes += 1,
            Recovery::Failed(reason) => {
                failure = Some(reason);
                break;
            }
            Recovery::NotNeeded => panic!(),
        }
    }
    // ...but the task's total budget of 4 still ends it.
    assert_eq!(resumes, 4);
    assert_eq!(failure, Some("recovery_budget"));
}

#[test]
fn the_root_budget_bounds_a_whole_tree_and_a_deadline_ends_a_task() {
    let db = Db::new("stall-root");
    let runs = db.open();
    let root = make(&runs, Mechanism::Managed, Some("th-1"));
    let child = run(&runs, T0, &NoDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.root_task_id = Some(root.task_id.clone());
        new.deadline_at_ms = Some(T0 + 500);
        manager::create_task(tx, ctx, new)
    })
    .unwrap();
    status(&runs, T0, &root.task_id, TaskState::Working);
    status(&runs, T0, &child.task_id, TaskState::Working);
    // The child made below the root has used one of the two.
    let tight = RecoveryLimits { root_budget: Some(2), ..limits() };
    let first = run(&runs, T0, &NoDecider, |tx, ctx| manager::turn_ended(tx, ctx, &root.task_id, &tight)).unwrap();
    assert_eq!(first, Recovery::Resumed);
    let second = run(&runs, T0, &NoDecider, |tx, ctx| manager::turn_ended(tx, ctx, &child.task_id, &tight)).unwrap();
    assert_eq!(second, Recovery::Failed("root_budget"));
    // A task past its deadline is failed, not resumed.
    let late = make(&runs, Mechanism::Managed, None);
    sql(&runs, |tx| tx.execute("UPDATE tasks SET deadline_at_ms = ?2 WHERE task_id = ?1", rusqlite::params![late.task_id, T0 - 1]));
    status(&runs, T0, &late.task_id, TaskState::Working);
    assert_eq!(turn_end(&runs, T0, &late.task_id), Recovery::Failed("deadline"));
}

#[test]
fn a_registered_wait_makes_working_without_a_run_valid_and_only_managed_tasks_are_recovered() {
    let db = Db::new("stall-wait");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    run(&runs, T0, &NoDecider, |tx, ctx| {
        waits::register(
            tx,
            ctx,
            RegisterWait {
                task_id: task.task_id.clone(),
                kind: WaitKind::Timer,
                target_ref: None,
                condition: json!({}),
                deadline_at_ms: T0 + 1_000,
                on_deadline: OnDeadline::WakeAssignee,
                created_by: "dev".into(),
            },
            WaitCaps::default(),
        )
    })
    .unwrap();
    assert_eq!(turn_end(&runs, T0, &task.task_id), Recovery::NotNeeded);
    let shadow = make(&runs, Mechanism::Shadow, None);
    status(&runs, T0, &shadow.task_id, TaskState::Working);
    assert_eq!(turn_end(&runs, T0, &shadow.task_id), Recovery::NotNeeded);
}

#[test]
fn a_timer_renewed_every_turn_is_charged_as_recovery_and_cannot_keep_a_task_alive_forever() {
    let db = Db::new("timer-loop");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    let mut now = T0;
    let mut woken = 0;
    for _ in 0..20 {
        let registered = run(&runs, now, &NoDecider, |tx, ctx| {
            waits::register(
                tx,
                ctx,
                RegisterWait {
                    task_id: task.task_id.clone(),
                    kind: WaitKind::Timer,
                    target_ref: None,
                    condition: json!({}),
                    deadline_at_ms: now + 10,
                    on_deadline: OnDeadline::WakeAssignee,
                    created_by: "dev".into(),
                },
                WaitCaps::default(),
            )
        });
        if registered.is_err() {
            break;
        }
        now += 20;
        run(&runs, now, &NoDecider, |tx, ctx| waits::expire_due(tx, ctx, &limits())).unwrap();
        if row(&runs, &task.task_id).state.is_terminal() {
            break;
        }
        woken += 1;
    }
    assert_eq!(row(&runs, &task.task_id).state, TaskState::Failed);
    assert_eq!(row(&runs, &task.task_id).failure_reason.as_deref(), Some("recovery_budget"));
    assert_eq!(woken, 4);
}

// ---- Waits ---------------------------------------------------------------------------

pub(super) fn register(runs: &Runs, now: i64, request: RegisterWait) -> Result<String, A2aError> {
    run(runs, now, &NoDecider, |tx, ctx| waits::register(tx, ctx, request, WaitCaps::default()))
}

pub(super) fn timer(task: &str, deadline: i64, on: OnDeadline) -> RegisterWait {
    RegisterWait {
        task_id: task.into(),
        kind: WaitKind::Timer,
        target_ref: None,
        condition: json!({}),
        deadline_at_ms: deadline,
        on_deadline: on,
        created_by: "dev".into(),
    }
}

#[test]
fn a_wait_needs_a_deadline_inside_the_cap_a_target_and_a_live_task() {
    let db = Db::new("wait-validation");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &task.task_id, TaskState::Working);
    assert!(matches!(register(&runs, T0, timer(&task.task_id, T0, OnDeadline::WakeAssignee)), Err(A2aError::Invalid(_))));
    let beyond = T0 + WaitCaps::default().max_wait_ms + 1;
    assert!(matches!(register(&runs, T0, timer(&task.task_id, beyond, OnDeadline::WakeAssignee)), Err(A2aError::Invalid(_))));
    let mut no_target = timer(&task.task_id, T0 + 10, OnDeadline::WakeAssignee);
    no_target.kind = WaitKind::MessageFrom;
    assert!(matches!(register(&runs, T0, no_target), Err(A2aError::Invalid(_))));
    assert!(register(&runs, T0, timer(&task.task_id, T0 + 10, OnDeadline::WakeAssignee)).is_ok());
    status(&runs, T0, &task.task_id, TaskState::Completed);
    assert!(matches!(register(&runs, T0, timer(&task.task_id, T0 + 10, OnDeadline::WakeAssignee)), Err(A2aError::Unsupported(_))));
}

#[test]
fn a_wait_on_another_task_is_satisfied_when_that_task_reaches_the_state() {
    let db = Db::new("wait-task-state");
    let runs = db.open();
    let waiter = make(&runs, Mechanism::Managed, None);
    let other = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &waiter.task_id, TaskState::Working);
    status(&runs, T0, &other.task_id, TaskState::Working);
    let mut wait = timer(&waiter.task_id, T0 + 60_000, OnDeadline::WakeAssignee);
    wait.kind = WaitKind::TaskState;
    wait.target_ref = Some(other.task_id.clone());
    wait.condition = json!({ "states": ["TASK_STATE_COMPLETED"] });
    register(&runs, T0, wait).unwrap();
    status(&runs, T0, &other.task_id, TaskState::InputRequired);
    assert!(actions(&runs, &waiter.task_id).is_empty());
    status(&runs, T0, &other.task_id, TaskState::Working);
    status(&runs, T0, &other.task_id, TaskState::Completed);
    let wakes = actions(&runs, &waiter.task_id);
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].purpose, "wait_satisfied");
}

#[test]
fn deadlines_run_their_policy_and_ending_the_task_cancels_its_waits() {
    let db = Db::new("wait-deadline");
    let runs = db.open();
    let a = make(&runs, Mechanism::Managed, None);
    let b = make(&runs, Mechanism::Managed, None);
    let c = make(&runs, Mechanism::Managed, None);
    for id in [&a.task_id, &b.task_id, &c.task_id] {
        status(&runs, T0, id, TaskState::Working);
    }
    register(&runs, T0, timer(&a.task_id, T0 + 100, OnDeadline::WakeAssignee)).unwrap();
    register(&runs, T0, timer(&b.task_id, T0 + 100, OnDeadline::FailTask)).unwrap();
    register(&runs, T0, timer(&c.task_id, T0 + 100, OnDeadline::Escalate)).unwrap();
    let expired = run(&runs, T0 + 200, &NoDecider, |tx, ctx| waits::expire_due(tx, ctx, &limits())).unwrap();
    assert_eq!(expired, 3);
    assert_eq!(actions(&runs, &a.task_id)[0].purpose, "timer_fired");
    assert_eq!(row(&runs, &b.task_id).failure_reason.as_deref(), Some("wait_expired"));
    assert_eq!(actions(&runs, &c.task_id)[0].kind, "Escalate");

    let d = make(&runs, Mechanism::Managed, None);
    status(&runs, T0, &d.task_id, TaskState::Working);
    register(&runs, T0, timer(&d.task_id, T0 + 1_000, OnDeadline::WakeAssignee)).unwrap();
    status(&runs, T0, &d.task_id, TaskState::Canceled);
    assert!(!sql(&runs, |tx| waits::has_active(tx, &d.task_id)));
    let later = run(&runs, T0 + 5_000, &NoDecider, |tx, ctx| waits::expire_due(tx, ctx, &limits())).unwrap();
    assert_eq!(later, 0);
}

#[test]
fn t6_waits_survive_a_restart_and_are_re_evaluated_against_what_happened_while_down() {
    let db = Db::new("t6");
    let (waiter, other, silent, late_msg);
    {
        let runs = db.open();
        waiter = make(&runs, Mechanism::Managed, None);
        other = make(&runs, Mechanism::Managed, None);
        silent = make(&runs, Mechanism::Managed, None);
        late_msg = make(&runs, Mechanism::Managed, None);
        for id in [&waiter.task_id, &other.task_id, &silent.task_id, &late_msg.task_id] {
            status(&runs, T0, id, TaskState::Working);
        }
        let mut on_task = timer(&waiter.task_id, T0 + 600_000, OnDeadline::WakeAssignee);
        on_task.kind = WaitKind::TaskState;
        on_task.target_ref = Some(other.task_id.clone());
        on_task.condition = json!({ "states": ["TASK_STATE_COMPLETED"] });
        register(&runs, T0, on_task).unwrap();
        register(&runs, T0, timer(&silent.task_id, T0 + 1_000, OnDeadline::WakeAssignee)).unwrap();
        let mut from = timer(&late_msg.task_id, T0 + 600_000, OnDeadline::WakeAssignee);
        from.kind = WaitKind::MessageFrom;
        from.target_ref = Some("qa".into());
        register(&runs, T0, from).unwrap();
        // While Core is down these changes are made straight in the database (an event that was
        // stored but whose follow-up did not complete).
        sql(&runs, |tx| tx.execute("UPDATE tasks SET state = 'TASK_STATE_COMPLETED' WHERE task_id = ?1", [&other.task_id]));
        sql(&runs, |tx| {
            tx.execute(
                "INSERT INTO task_events (event_id, task_id, seq, kind, payload_json, source, created_ms)
                 VALUES ('evt-late', ?1, 99, 'message', '{}', 'qa', ?2)",
                rusqlite::params![late_msg.task_id, T0 + 500],
            )
        });
    }
    let runs = db.open();
    run(&runs, T0 + 5_000, &NoDecider, |tx, ctx| waits::recover(tx, ctx, &limits())).unwrap();
    let wait_status = |task: &str| -> String {
        sql(&runs, |tx| tx.query_row("SELECT status FROM task_waits WHERE task_id = ?1", [task], |r| r.get(0)))
    };
    assert_eq!(wait_status(&waiter.task_id), "satisfied");
    assert_eq!(wait_status(&late_msg.task_id), "satisfied");
    assert_eq!(wait_status(&silent.task_id), "expired");
    for id in [&waiter.task_id, &late_msg.task_id, &silent.task_id] {
        assert_eq!(actions(&runs, id).len(), 1, "one wake each");
    }
    // Recovering again changes nothing and wakes nobody twice.
    run(&runs, T0 + 6_000, &NoDecider, |tx, ctx| waits::recover(tx, ctx, &limits())).unwrap();
    for id in [&waiter.task_id, &late_msg.task_id, &silent.task_id] {
        assert_eq!(actions(&runs, id).len(), 1);
    }
}

// ---- Policy (T8 at unit level) --------------------------------------------------------

pub(super) fn doc(value: Value) -> PolicyDocument {
    policy::parse(&value).unwrap().document
}

pub(super) fn layer(name: &'static str, value: Value) -> Layer {
    Layer { name, document: Some(doc(value)) }
}

#[test]
fn policy_validation_rejects_what_would_be_misread() {
    let bad = |value: Value| policy::parse(&value).unwrap_err().join(" | ");
    assert!(bad(json!({ "execution": { "max_retries": -1 } })).contains("max_retries"));
    assert!(bad(json!({ "execution": { "max_retries": "3" } })).contains("max_retries"));
    assert!(bad(json!({ "execution": { "max_usage": 120 } })).contains("max_usage"));
    assert!(bad(json!({ "synchronization": { "default": "sometimes" } })).contains("synchronization.default"));
    assert!(bad(json!({ "delegation": { "allowed_roles": ["qa", "qa"] } })).contains("twice"));
    assert!(bad(json!({ "communication": { "allowed_targets": [""] } })).contains("non-empty"));
    assert!(bad(json!({ "wake": { "completed": "maybe" } })).contains("wake.completed"));
    assert!(bad(json!({ "security": { "max_children": 100 } })).contains("security"));
    assert!(bad(json!({ "human_wait": "forever" })).contains("human_wait"));
    assert!(bad(json!([])).contains("object"));
    let ok = policy::parse(&json!({ "execution": { "max_retries": null }, "extra": 1 })).unwrap();
    assert_eq!(ok.warnings.len(), 2);
    assert!(ok.document.limits.is_empty());
}

#[test]
fn missing_and_empty_are_different_statements() {
    let missing = policy::resolve(&[layer("role", json!({}))]);
    assert_eq!(missing.allowed_roles, None);
    assert!(!missing.may_delegate_to("qa"), "delegation is closed unless some layer opens it");
    assert_eq!(missing.may_message("qa"), None, "communication is unconstrained by policy");

    let empty = policy::resolve(&[layer("role", json!({ "delegation": { "allowed_roles": [] }, "communication": { "allowed_targets": [] } }))]);
    assert_eq!(empty.allowed_roles, Some(Vec::new()));
    assert_eq!(empty.may_message("qa"), Some(false), "an explicit empty allow-list allows nothing");

    let no_denies = policy::resolve(&[layer("role", json!({ "communication": { "denied_targets": [] } }))]);
    assert_eq!(no_denies.may_message("qa"), None);
}

#[test]
fn allow_lists_intersect_deny_lists_unite_and_a_lower_layer_cannot_widen() {
    let resolved = policy::resolve(&[
        layer("project", json!({
            "delegation": { "allowed_roles": [{ "role": "qa", "max": 3 }, "developer", "reviewer"], "denied_roles": ["reviewer"] },
            "communication": { "allowed_targets": ["qa", "pm"], "denied_targets": ["intern"] }
        })),
        layer("role", json!({
            "delegation": { "allowed_roles": [{ "role": "qa", "max": 2 }, "designer"], "denied_roles": ["developer"] },
            "communication": { "allowed_targets": ["qa", "dev"], "denied_targets": ["qa-bot"] }
        })),
        layer("task", json!({ "communication": { "allowed_targets": ["qa", "ceo"] } })),
    ]);
    let roles = resolved.allowed_roles.clone().unwrap();
    assert_eq!(roles, vec![AllowedRole { role: "qa".into(), max: Some(2) }]);
    assert!(resolved.may_delegate_to("qa"));
    assert!(!resolved.may_delegate_to("designer"), "the project never allowed it");
    assert!(!resolved.may_delegate_to("developer"), "denied below");
    assert_eq!(resolved.delegation_max("qa"), Some(2));
    assert_eq!(resolved.may_message("qa"), Some(true));
    for blocked in ["pm", "dev", "ceo", "intern", "qa-bot"] {
        assert_eq!(resolved.may_message(blocked), Some(false), "{blocked}");
    }
}

#[test]
fn limits_take_the_minimum_and_core_security_cannot_be_raised() {
    let resolved = policy::resolve(&[
        policy::core_security_layer(),
        layer("project", json!({ "execution": { "max_children": 8, "max_retries": 5, "task_deadline_ms": 600000 } })),
        layer("role", json!({ "execution": { "max_children": 3, "max_retries": 9 }, "delegation": { "max_delegation_depth": 5 } })),
        layer("task", json!({ "execution": { "task_deadline_ms": 1000 } })),
    ]);
    assert_eq!(resolved.limit("max_children"), Some(3));
    assert_eq!(resolved.limit("max_delegation_depth"), Some(2), "Core's own depth limit stands");
    assert_eq!(resolved.limit("max_retries"), Some(5));
    assert_eq!(resolved.limit("task_deadline_ms"), Some(1000));
    let raised = policy::resolve(&[policy::core_security_layer(), layer("role", json!({ "execution": { "max_children": 100 } }))]);
    assert_eq!(raised.limit("max_children"), Some(4));
    let zero = policy::resolve(&[layer("role", json!({ "execution": { "max_parallel_tasks": 0 } }))]);
    assert_eq!(zero.limit("max_parallel_tasks"), Some(0));
}

#[test]
fn defaults_are_taken_key_by_key_from_the_most_specific_layer() {
    let resolved = policy::resolve(&[
        layer("project", json!({ "notification": { "completed": "notify:requester", "failed": "escalate" }, "synchronization": { "default": "all" } })),
        layer("role", json!({ "notification": { "completed": "notify:workflow_owner" }, "synchronization": {} })),
        layer("task", json!({ "wake": { "progress": "no_wake" } })),
    ]);
    assert_eq!(resolved.defaults["notification.completed"], "notify:workflow_owner");
    assert_eq!(resolved.defaults["notification.failed"], "escalate", "an unset key is inherited");
    assert_eq!(resolved.defaults["synchronization.default"], "all", "an empty section overrides nothing");
    assert_eq!(resolved.defaults["wake.progress"], "no_wake");
}

pub(super) fn role(runs: &Runs, id: &str) {
    sql(runs, |tx| {
        tx.execute("INSERT INTO roles (id, name, version, updated_at_ms) VALUES (?1, ?1, 1, 0)", [id])
    });
}

#[test]
fn publishing_a_policy_is_versioned_idempotent_immutable_and_fails_closed() {
    let db = Db::new("publish");
    let runs = db.open();
    role(&runs, "developer");
    let publish = |value: Value, hash: &str, now: i64| {
        sql(&runs, |tx| Ok(policy::publish(tx, "developer", &value, hash, Some("Roles/Developer.md"), now)))
    };
    let v1 = publish(json!({ "execution": { "max_stall_resumes": 3 } }), "h1", T0).unwrap();
    assert_eq!((v1.role_version, v1.changed), (2, true));
    // The same note again is not a new version.
    let same = publish(json!({ "execution": { "max_stall_resumes": 3 } }), "h1", T0 + 1).unwrap();
    assert_eq!((same.role_version, same.changed), (2, false));
    // An invalid edit is rejected whole and the accepted version stays in force.
    let invalid = publish(json!({ "execution": { "max_stall_resumes": -5 } }), "h2", T0 + 2);
    assert!(matches!(invalid, Err(policy::PublishError::Invalid(_))));
    let (version, current) = sql(&runs, |tx| policy::current(tx, "developer")).unwrap();
    assert_eq!((version, current.limits["max_stall_resumes"]), (2, 3));
    let v2 = publish(json!({ "execution": { "max_stall_resumes": 1 } }), "h3", T0 + 3).unwrap();
    assert_eq!(v2.role_version, 3);
    assert_eq!(sql(&runs, |tx| tx.query_row("SELECT version FROM roles WHERE id = 'developer'", [], |r| r.get::<_, i64>(0))), 3);
    // Snapshots cannot be rewritten or removed.
    let rewrite = runs.with_transaction(|tx| {
        tx.execute("UPDATE policy_snapshots SET document_json = '{}'", [])?;
        Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
    });
    assert!(rewrite.is_err());
    let remove = runs.with_transaction(|tx| {
        tx.execute("DELETE FROM policy_snapshots", [])?;
        Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
    });
    assert!(remove.is_err());
    assert!(matches!(publish(json!({}), "h9", T0), Ok(_)));
    let unknown = sql(&runs, |tx| Ok(policy::publish(tx, "nobody", &json!({}), "h", None, T0)));
    assert!(matches!(unknown, Err(policy::PublishError::RoleNotFound)));
}

// ---- The endpoint --------------------------------------------------------------------

#[test]
fn the_local_endpoint_starts_a_task_from_a_message_and_publishes_to_the_feed() {
    use super::authz::Caller;
    use super::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest, StatusReport};
    let db = Db::new("endpoint");
    let runs = db.open();
    let endpoint = LocalEndpoint::new(&runs);
    let (human, system) = (Caller::Human, Caller::System);
    // Work is only handed to registered agents.
    sql(&runs, |tx| {
        tx.execute("INSERT INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        tx.execute("INSERT INTO agents (id, name, project_id, status, updated_at_ms) VALUES ('dev', 'D', 'p1', 'active', 0)", [])
    });
    let mut feed = endpoint.subscribe(&human).unwrap();
    let task = endpoint
        .send_message(
            &human,
            SendRequest {
                task_id: None,
                parent_task_id: None,
                new_task: Some(new_task(Mechanism::Managed, None)),
                message: message("m1", "question"),
                remote: Remote::default(),
            },
        )
        .unwrap();
    assert_eq!(task.status.state, TaskState::Submitted);
    assert_eq!(task.history.len(), 1);
    let event = feed.try_recv().unwrap();
    assert_eq!(event.event_type, "task_event");

    let report = |to: TaskState| StatusReport {
        task_id: task.id.clone(),
        to,
        message: None,
        event_id: None,
        failure_reason: None,
    };
    let working = endpoint.report_status(&system, report(TaskState::Working)).unwrap();
    assert_eq!(working.status.state, TaskState::Working);
    assert!(endpoint.report_status(&system, report(TaskState::Submitted)).is_err());
    // The refusal is part of the record.
    assert_eq!(events(&runs, &task.id, "rejected_transition"), 1);
    assert_eq!(endpoint.get_task(&human, &task.id, Some(0)).unwrap().history.len(), 0);
    assert_eq!(endpoint.list_tasks(&human, TaskFilter::default()).unwrap().tasks.len(), 1);
    assert_eq!(endpoint.cancel_task(&human, &task.id).unwrap().status.state, TaskState::Canceled);
}

#[test]
fn the_a2a_tables_are_created_beside_the_existing_ones_and_opening_twice_is_harmless() {
    let db = Db::new("schema");
    drop(db.open());
    let runs = db.open();
    let tables: Vec<String> = sql(&runs, |tx| {
        Ok(tx
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name IN
                      ('tasks', 'task_events', 'task_artifacts', 'task_waits', 'scheduler_actions', 'policy_snapshots',
                       'threads', 'runs', 'roles')")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    });
    assert_eq!(tables.len(), 9);
}

#[test]
fn clock_formatting_is_utc_and_a_task_reads_its_status_time() {
    let db = Db::new("time");
    let runs = db.open();
    let task = make(&runs, Mechanism::Managed, None);
    let read = sql(&runs, |tx| Ok(manager::get_task(tx, &task.task_id, Some(0), false).unwrap()));
    assert_eq!(read.status.timestamp, super::model::rfc3339(T0));
}
