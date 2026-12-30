//! A task whose run waits for a permission is `AUTH_REQUIRED`: what enters, leaves and keeps the state.

use super::authz::Caller;
use super::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest, StatusReport};
use super::manager::{self, Mechanism, Remote};
use super::model::TaskState;
use super::outbox::ActionKind;
use super::tests::{Db, T0, actions, events, make, message, row, run, sql, status};
use crate::runs::Runs;
use serde_json::json;

/// A working task of `dev`, served by `t-dev` in the run `r1`.
fn working(runs: &Runs) -> String {
    let task = make(runs, Mechanism::Managed, Some("t-dev"));
    status(runs, T0, &task.task_id, TaskState::Working);
    sql(runs, |tx| {
        tx.execute("INSERT INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        tx.execute("INSERT INTO roles (id, name, version, updated_at_ms) VALUES ('r', 'r', 1, 0)", [])?;
        tx.execute(
            "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES ('dev', 'dev', 'p1', 'r', 'active', 0)",
            [],
        )?;
        tx.execute("UPDATE threads SET agent_id = 'dev' WHERE id = 't-dev'", [])?;
        tx.execute("INSERT INTO runs (id, thread_id, status) VALUES ('r1', 't-dev', 'running')", [])
    });
    task.task_id
}

fn ask(runs: &Runs, kind: &str) -> String {
    let options = json!([{ "id": "allow", "label": "Allow once" }, { "id": "deny", "label": "Deny" }]);
    runs.open_provider_question("r1", kind, "Allow this command? secret-token-value", &options, Some("command git"))
        .ok()
        .flatten()
        .unwrap()
}

fn answer(runs: &Runs, question: &str, choice: &str) {
    runs.answer("t-dev", question, &format!("answer-{question}"), 1, choice, "synthetic").ok().unwrap();
}

fn state(runs: &Runs, id: &str) -> TaskState {
    row(runs, id).state
}

fn said(runs: &Runs, id: &str) -> String {
    serde_json::to_string(&row(runs, id).status_message).unwrap()
}

/// (wakes of the requester, notices for the person) decided so far.
fn told(runs: &Runs, id: &str) -> (usize, usize) {
    let all = actions(runs, id);
    let of = |kind: ActionKind| all.iter().filter(|a| a.kind == kind.as_str()).count();
    (of(ActionKind::Wake), of(ActionKind::Escalate))
}

#[test]
fn a_request_holds_the_task_until_it_is_answered_and_the_requester_hears_once_a_run() {
    let db = Db::new("approval-once");
    let runs = db.open();
    let id = working(&runs);

    let first = ask(&runs, "approval");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    assert_eq!(told(&runs, &id), (1, 1));
    let text = said(&runs, &id);
    assert!(text.contains("command git") && text.contains("r1") && text.contains(&first), "{text}");
    assert!(!text.contains("secret-token-value"), "{text}");

    answer(&runs, &first, "allow");
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert_eq!(row(&runs, &id).status_message, None, "what it said before is said again");
    let outcome: String = sql(&runs, |tx| {
        tx.query_row(
            "SELECT json_extract(payload_json, '$.outcome') FROM task_events WHERE kind = 'approval_resolved'",
            [],
            |r| r.get(0),
        )
    });
    assert_eq!(outcome, "allowed");

    // A later request of the same run waits again: the person is told, the requester is not.
    let second = ask(&runs, "approval");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    assert_eq!(told(&runs, &id), (1, 2));
    answer(&runs, &second, "deny");
    assert_eq!(state(&runs, &id), TaskState::Working);

    // A restart adds nothing.
    drop(runs);
    let runs = db.open();
    assert_eq!((events(&runs, &id, "approval_wait"), events(&runs, &id, "approval_resolved")), (2, 2));
    assert_eq!(told(&runs, &id), (1, 2));
}

#[test]
fn the_task_waits_while_any_request_is_open_and_nothing_said_to_it_takes_it_up() {
    let db = Db::new("approval-two");
    let runs = db.open();
    let id = working(&runs);
    let first = ask(&runs, "approval");
    let second = ask(&runs, "approval");
    assert_eq!(told(&runs, &id), (1, 1), "one wait");

    let sent = LocalEndpoint::new(&runs).send_message(
        &Caller::Human,
        SendRequest {
            task_id: Some(id.clone()),
            new_task: None,
            parent_task_id: None,
            message: message("m1", "instruction"),
            remote: Remote::default(),
        },
    );
    assert!(sent.is_ok(), "{sent:?}");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);

    answer(&runs, &first, "allow");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    assert!(said(&runs, &id).contains(&second));
    answer(&runs, &second, "allow");
    assert_eq!(state(&runs, &id), TaskState::Working);
}

#[test]
fn a_report_of_the_assignee_is_taken_as_it_would_have_been() {
    let db = Db::new("approval-report");
    let runs = db.open();
    let id = working(&runs);
    ask(&runs, "approval");
    let report = |to: TaskState| {
        LocalEndpoint::new(&runs).report_status(
            &Caller::agent("dev"),
            StatusReport { task_id: id.clone(), to, message: None, event_id: None, failure_reason: None },
        )
    };
    report(TaskState::Working).unwrap();
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    report(TaskState::Completed).unwrap();
    assert_eq!(state(&runs, &id), TaskState::Completed);
}

#[test]
fn a_run_that_ends_takes_its_requests_with_it() {
    let db = Db::new("approval-ends");
    let runs = db.open();
    let id = working(&runs);
    ask(&runs, "approval");
    runs.fail_provider_run("r1", "provider-failure", "gone").unwrap();
    assert_eq!(state(&runs, &id), TaskState::Working, "what becomes of the task is the run's end to decide");
}

#[test]
fn a_canceled_task_says_who_canceled_it_and_what_became_of_the_request() {
    let db = Db::new("approval-cancel");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "deny");
    run(&runs, T0, &manager::NoDecider, |tx, ctx| manager::cancel_task(tx, ctx, &id, "pm")).unwrap();
    let text = said(&runs, &id);
    assert!(text.contains("Requested by: pm") && text.contains("Reason: not recorded") && text.contains("was denied"), "{text}");
}

#[test]
fn a_question_and_a_task_that_never_asked_are_left_as_they_were() {
    let db = Db::new("approval-none");
    let runs = db.open();
    let id = working(&runs);
    ask(&runs, "question");
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert_eq!(told(&runs, &id), (0, 0));
    run(&runs, T0, &manager::NoDecider, |tx, ctx| manager::cancel_task(tx, ctx, &id, "pm")).unwrap();
    assert_eq!(row(&runs, &id).status_message, None);
}

#[test]
fn a_wait_the_agent_declared_itself_is_not_taken_back_by_an_answer() {
    let db = Db::new("approval-declared");
    let runs = db.open();
    let id = working(&runs);
    status(&runs, T0, &id, TaskState::AuthRequired);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "allow");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
}

#[test]
fn the_notice_is_withdrawn_only_once_the_run_has_nothing_left_to_allow() {
    let db = Db::new("approval-notice");
    let runs = db.open();
    working(&runs);
    let first = ask(&runs, "approval");
    let second = ask(&runs, "approval");
    sql(&runs, |tx| {
        tx.execute(
            "INSERT INTO grimoire_tool_items (id, thread_id, server_id, state, created_at) VALUES ('n', ?1, 'srv', 'sent', ?2)",
            rusqlite::params![format!("{}{first}", super::approval::NOTICE_THREAD), T0],
        )
    });
    let shown = || {
        super::human::tick(&runs, &Silent, T0).unwrap();
        sql(&runs, |tx| tx.query_row("SELECT state FROM grimoire_tool_items WHERE id = 'n'", [], |r| r.get::<_, String>(0)))
    };
    answer(&runs, &first, "allow");
    assert_eq!(shown(), "sent");
    answer(&runs, &second, "deny");
    assert_eq!(shown(), "withdraw_queued");
}

struct Silent;

impl super::human::HumanInbox for Silent {
    fn item(&self, _: &str) -> super::human::ItemState {
        super::human::ItemState::Unreachable
    }

    fn withdraw(&self, _: &str) -> super::human::Withdrawal {
        super::human::Withdrawal::Later
    }
}

#[test]
fn only_a_program_or_tool_name_is_repeated_outside_a_request() {
    use crate::provider::safe_name;
    for (asked, named) in [
        ("git push https://token@example.invalid", Some("git")),
        (r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command secret"#, Some("pwsh.exe")),
        ("/usr/bin/curl -H 'Authorization: x'", Some("curl")),
        ("API_KEY=abc123 ./run.sh", None),
        ("mcp__server__tool", Some("mcp__server__tool")),
        ("", None),
    ] {
        assert_eq!(safe_name(asked), named, "{asked}");
    }
}
