//! Phase 3, M1: waiting for a person, with an injected clock and a fake inbox server.

use super::human::{self, HumanInbox, ItemState, Times, Withdrawal};
use super::manager::{Mechanism, TaskRow};
use super::model::TaskState;
use super::outbox::ActionKind;
use super::tests::{Db, T0, actions, make, row, sql, status};
use crate::runs::Runs;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;

#[derive(Default)]
struct Server {
    /// "open" unless said otherwise.
    status: RefCell<HashMap<String, &'static str>>,
    down: Cell<bool>,
    withdrawn: RefCell<Vec<String>>,
}

impl HumanInbox for Server {
    fn item(&self, id: &str) -> ItemState {
        if self.down.get() {
            return ItemState::Unreachable;
        }
        match self.status.borrow().get(id).copied().unwrap_or("open") {
            "open" => ItemState::Open,
            "answered" => ItemState::Answered,
            _ => ItemState::Gone,
        }
    }

    fn withdraw(&self, id: &str) -> Withdrawal {
        if self.down.get() {
            return Withdrawal::Later;
        }
        if self.status.borrow().get(id) == Some(&"answered") {
            return Withdrawal::Refused;
        }
        self.status.borrow_mut().insert(id.to_owned(), "withdrawn");
        self.withdrawn.borrow_mut().push(id.to_owned());
        Withdrawal::Done
    }
}

/// A working task served by `dev` on `t-dev`.
fn task(runs: &Runs) -> String {
    let task = make(runs, Mechanism::Managed, Some("t-dev"));
    status(runs, T0, &task.task_id, TaskState::Working);
    task.task_id
}

fn ask(runs: &Runs, item: &str, thread: &str, times: Times) {
    sql(runs, |tx| {
        tx.execute(
            "INSERT INTO grimoire_tool_items (id, thread_id, server_id, state, created_at) VALUES (?1, ?2, 'srv-' || ?1, 'sent', ?3)",
            rusqlite::params![item, thread, T0],
        )?;
        human::open(tx, "dev", thread, item, times, T0)
    });
}

fn count(runs: &Runs, query: &str) -> i64 {
    sql(runs, |tx| tx.query_row(query, [], |r| r.get(0)))
}

fn reminders(runs: &Runs) -> i64 {
    count(runs, "SELECT COUNT(*) FROM grimoire_tool_items WHERE operation_id LIKE 'remind-%'")
}

fn open_waits(runs: &Runs) -> i64 {
    count(runs, "SELECT COUNT(*) FROM human_waits WHERE status = 'open'")
}

fn escalations(runs: &Runs, id: &str) -> usize {
    actions(runs, id).iter().filter(|a| a.kind == ActionKind::Escalate.as_str()).count()
}

fn tick(runs: &Runs, server: &Server, now: i64) {
    human::tick(runs, server, now).unwrap();
}

fn waiting(runs: &Runs, id: &str) -> TaskRow {
    status(runs, T0, id, TaskState::InputRequired);
    row(runs, id)
}

#[test]
fn a_question_on_a_task_thread_gets_a_wait_and_one_on_any_other_thread_does_not() {
    let db = Db::new("human-open");
    let runs = db.open();
    task(&runs);
    super::tests::thread(&runs, "other");
    ask(&runs, "q1", "t-dev", Times::default());
    ask(&runs, "q2", "other", Times::default());
    assert_eq!(open_waits(&runs), 1);
    assert_eq!(count(&runs, "SELECT fail_at_ms FROM human_waits"), T0 + 7 * DAY);
}

#[test]
fn a_reminder_is_for_the_vault_of_its_question_or_of_who_asked_for_the_task() {
    // Both known vaults have one name. The thread that asked is described, or only the one above it.
    for (name, described) in [("own", "t-dev"), ("requester", "t-pm"), ("neither", "t-other")] {
        let db = Db::new(&format!("human-vault-{name}"));
        let runs = db.open();
        let id = task(&runs);
        super::tests::thread(&runs, "t-pm");
        sql(&runs, |tx| {
            // Two threads may say whose it is: the one the question came from, and the one above it.
            tx.execute("UPDATE tasks SET requester_thread = 't-pm' WHERE task_id = ?1", [&id])?;
            for (thread, vault) in [(described, "pc-1"), ("t-elsewhere", "pc-2")] {
                tx.execute(
                    "INSERT INTO grimoire_tool_threads VALUES (?1, ?1, json_object('vaultName', 'notebooks', 'vaultId', ?2), 0)",
                    [thread, vault],
                )?;
            }
            Ok(())
        });
        ask(&runs, "q1", "t-dev", Times::default());
        waiting(&runs, &id);
        tick(&runs, &Server::default(), T0 + DAY);
        let vault: Option<String> = sql(&runs, |tx| tx.query_row(
            "SELECT json_extract(request, '$.deliverTo.target.vaultId') FROM grimoire_tool_items WHERE thread_id = 'a2a-notice:q1'",
            [],
            |r| r.get(0),
        ));
        assert_eq!(vault.as_deref(), (name != "neither").then_some("pc-1"), "{name}");
    }
}

#[test]
fn three_reminders_then_one_escalation_then_failure_each_once_across_restarts() {
    let db = Db::new("human-clock");
    let server = Server::default();
    let id = {
        let runs = db.open();
        let id = task(&runs);
        ask(&runs, "q1", "t-dev", Times::default());
        waiting(&runs, &id);
        id
    };
    let expected = [
        (DAY - 1, 0, 0), (DAY, 1, 0), (DAY + HOUR, 1, 0), (2 * DAY, 2, 0), (3 * DAY, 3, 0),
        (4 * DAY - 1, 3, 0), (4 * DAY, 3, 1), (5 * DAY, 3, 1), (7 * DAY - 1, 3, 1),
    ];
    for (at, reminded, escalated) in expected {
        // A restart between any two steps changes nothing.
        let runs = db.open();
        tick(&runs, &server, T0 + at);
        tick(&runs, &server, T0 + at);
        assert_eq!((reminders(&runs), escalations(&runs, &id)), (reminded, escalated), "at {at}");
        assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
    }
    let runs = db.open();
    tick(&runs, &server, T0 + 7 * DAY);
    tick(&runs, &server, T0 + 8 * DAY);
    let task = row(&runs, &id);
    assert_eq!((task.state, task.failure_reason.as_deref()), (TaskState::Failed, Some("unanswered")));
    assert_eq!(server.withdrawn.borrow().as_slice(), ["srv-q1"]);
    // The reminders still shown are taken back.
    assert_eq!(count(&runs, "SELECT COUNT(*) FROM grimoire_tool_items WHERE state = 'sent'"), 0);
}

#[test]
fn a_recorded_answer_is_never_lost_to_the_clock() {
    let db = Db::new("human-answered");
    let runs = db.open();
    let server = Server::default();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    waiting(&runs, &id);
    // Answered, not yet delivered because Obsidian is closed.
    server.status.borrow_mut().insert("srv-q1".into(), "answered");
    for days in 1..30 {
        tick(&runs, &server, T0 + days * DAY);
    }
    assert_eq!((reminders(&runs), escalations(&runs, &id), open_waits(&runs)), (0, 0, 1));
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
    sql(&runs, |tx| human::answered(tx, "t-dev", "srv-q1", T0));
    assert_eq!(open_waits(&runs), 0);
}

#[test]
fn an_answer_given_between_the_look_and_the_withdrawal_wins() {
    struct Racing(Server);
    impl HumanInbox for Racing {
        fn item(&self, _: &str) -> ItemState {
            ItemState::Open
        }
        fn withdraw(&self, _: &str) -> Withdrawal {
            Withdrawal::Refused
        }
    }
    let db = Db::new("human-race");
    let runs = db.open();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    waiting(&runs, &id);
    let server = Racing(Server::default());
    for days in 1..12 {
        human::tick(&runs, &server, T0 + days * DAY).unwrap();
    }
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
}

#[test]
fn an_unreachable_server_fails_nothing_and_is_recorded() {
    let db = Db::new("human-down");
    let runs = db.open();
    let server = Server::default();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    waiting(&runs, &id);
    server.down.set(true);
    tick(&runs, &server, T0 + 30 * DAY);
    tick(&runs, &server, T0 + 31 * DAY);
    assert_eq!((reminders(&runs), row(&runs, &id).state), (0, TaskState::InputRequired));
    assert_eq!(count(&runs, "SELECT unreachable_since_ms FROM human_waits"), T0 + 30 * DAY);
    let seen = sql(&runs, |tx| human::waiting_on(tx, "t-dev")).unwrap();
    assert_eq!(seen["inboxDownSinceMs"], T0 + 30 * DAY);
    // Back after a month: one reminder for all that were missed, and the person gets a step after
    // the escalation before anything fails.
    server.down.set(false);
    tick(&runs, &server, T0 + 32 * DAY);
    assert_eq!((reminders(&runs), escalations(&runs, &id)), (1, 0));
    tick(&runs, &server, T0 + 32 * DAY);
    assert_eq!(escalations(&runs, &id), 1);
    tick(&runs, &server, T0 + 32 * DAY + HOUR);
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
    tick(&runs, &server, T0 + 33 * DAY);
    assert_eq!(row(&runs, &id).state, TaskState::Failed);
}

#[test]
fn a_crash_after_the_withdrawal_still_fails_the_task_once() {
    let db = Db::new("human-crash-expire");
    let runs = db.open();
    let server = Server::default();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    waiting(&runs, &id);
    for days in [1, 2, 3, 4] {
        tick(&runs, &server, T0 + days * DAY);
    }
    // What a crash between the server's "yes" and Core's record leaves.
    server.status.borrow_mut().insert("srv-q1".into(), "withdrawn");
    tick(&runs, &server, T0 + 7 * DAY);
    assert_eq!(row(&runs, &id).state, TaskState::Failed);
}

#[test]
fn two_questions_wait_separately_and_cancelling_takes_both_back() {
    let db = Db::new("human-two");
    let runs = db.open();
    let server = Server::default();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    ask(&runs, "q2", "t-dev", Times::default());
    waiting(&runs, &id);
    sql(&runs, |tx| human::answered(tx, "t-dev", "q1", T0));
    assert_eq!(open_waits(&runs), 1);
    assert!(sql(&runs, |tx| human::has_open(tx, &id)), "the other question is still waited for");
    status(&runs, T0, &id, TaskState::Canceled);
    assert_eq!(open_waits(&runs), 0);
    tick(&runs, &server, T0 + 30 * DAY);
    assert_eq!(reminders(&runs), 0);
    assert_eq!(
        count(&runs, "SELECT COUNT(*) FROM grimoire_tool_items WHERE id = 'q2' AND state = 'withdraw_queued'"),
        1,
        "the open question is withdrawn"
    );
    // A late answer to it changes nothing.
    sql(&runs, |tx| human::answered(tx, "t-dev", "q2", T0));
    assert_eq!(row(&runs, &id).state, TaskState::Canceled);
}

#[test]
fn no_expiry_still_reminds_a_bounded_number_of_times_and_escalates() {
    let db = Db::new("human-no-expiry");
    let runs = db.open();
    let server = Server::default();
    let id = task(&runs);
    ask(&runs, "q1", "t-dev", Times::default());
    sql(&runs, |tx| tx.execute("UPDATE human_waits SET fail_at_ms = NULL", []));
    waiting(&runs, &id);
    for days in 1..60 {
        tick(&runs, &server, T0 + days * DAY);
    }
    assert_eq!((reminders(&runs), escalations(&runs, &id)), (3, 1));
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
}
