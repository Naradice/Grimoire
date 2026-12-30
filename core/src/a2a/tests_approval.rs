//! A task whose run waits for a permission is `AUTH_REQUIRED`: what enters, leaves and keeps the state.

use super::approval;
use super::authz::Caller;
use super::dispatch::DispatchRequest;
use super::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest, StatusReport};
use super::decider::PolicyDecider;
use super::manager::{self, A2aError, ApplyStatus, Mechanism, Recovery, RecoveryLimits, Remote};
use super::model::TaskState;
use super::outbox::ActionKind;
use super::tests::{Db, T0, actions, events, make, message, row, run, sql, status};
use crate::process_ownership::OwnedProcessControl;
use crate::provider::{Answer, Decision, PermissionMode, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::provider_acp::handle_server_message;
use crate::runs::Runs;
use serde_json::{Value, json};
use std::sync::Arc;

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
    ask_to(runs, kind, "this command")
}

fn ask_to(runs: &Runs, kind: &str, what: &str) -> String {
    let options = json!([{ "id": "allow", "label": "Allow once" }, { "id": "deny", "label": "Deny" }]);
    runs.open_provider_question("r1", kind, &format!("Allow {what}? secret-token-value"), &options, Some("command git"))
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
    let of = |kind: ActionKind| all.iter().filter(move |a| a.kind == kind.as_str());
    (of(ActionKind::Wake).filter(|a| a.target["agent"] == "pm").count(), of(ActionKind::Escalate).count())
}

fn wake_reasons(runs: &Runs, id: &str) -> usize {
    let all = actions(runs, id);
    all.iter()
        .filter(|a| a.kind == ActionKind::Wake.as_str() && a.target["agent"] == "pm")
        .map(|a| a.target["reasons"].as_array().map_or(0, Vec::len))
        .sum()
}

/// Another task served by the same thread.
fn another(runs: &Runs) -> String {
    make(runs, Mechanism::Managed, Some("t-dev")).task_id
}

#[test]
fn a_task_on_a_thread_held_by_a_request_cannot_begin() {
    let db = Db::new("approval-busy");
    let runs = db.open();
    let id = working(&runs);
    ask(&runs, "approval");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    let other = another(&runs);
    let begun = run(&runs, T0, &manager::NoDecider, |tx, ctx| {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus { task_id: &other, to: TaskState::Working, message: None, source: "dev", event_id: None, failure_reason: None },
        )
    });
    assert!(matches!(begun, Err(A2aError::ThreadBusy)), "{begun:?}");
}

#[test]
fn a_release_that_cannot_happen_yet_is_recorded_and_done_later() {
    let db = Db::new("approval-stuck");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    let other = another(&runs);
    // Nothing in Core lets this happen; the release must survive it all the same.
    sql(&runs, |tx| tx.execute("UPDATE tasks SET state = 'TASK_STATE_WORKING' WHERE task_id = ?1", [&other]));
    answer(&runs, &question, "allow");
    assert_eq!(events(&runs, &id, "approval_resolved"), 1);
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    runs.fail_provider_run("r1", "provider-failure", "gone").unwrap();
    approval::sweep(&runs).unwrap();
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    status(&runs, T0, &other, TaskState::Completed);
    assert!(sql(&runs, |tx| approval::has_work(tx)));
    approval::sweep(&runs).unwrap();
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert!(!sql(&runs, |tx| approval::has_work(tx)));
}

#[test]
fn a_task_waiting_for_input_tells_the_person_and_is_held_once_a_reply_takes_it_up() {
    let db = Db::new("approval-input");
    let runs = db.open();
    let id = working(&runs);
    status(&runs, T0, &id, TaskState::InputRequired);
    ask(&runs, "approval");
    assert_eq!(state(&runs, &id), TaskState::InputRequired);
    assert_eq!((events(&runs, &id, "approval_wait"), told(&runs, &id)), (1, (0, 1)));

    reply(&runs, &id);
    assert_eq!(state(&runs, &id), TaskState::Working);
    approval::sweep(&runs).unwrap();
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    assert_eq!(told(&runs, &id), (1, 1), "the same wait: no second notice");
}

#[test]
fn a_wake_does_not_call_a_wait_over_while_its_request_is_open() {
    let db = Db::new("approval-wake-open");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    let held: String = sql(&runs, |tx| {
        tx.query_row(
            "SELECT event_id FROM task_events WHERE task_id = ?1 AND kind = 'status_update' AND source = ?2
                AND json_extract(payload_json, '$.to') = 'TASK_STATE_AUTH_REQUIRED'",
            [id.as_str(), approval::SOURCE],
            |r| r.get(0),
        )
    });
    // Delivered only after the assignee reported that it needs input, the request still open.
    LocalEndpoint::new(&runs)
        .report_status(
            &Caller::agent("dev"),
            StatusReport { task_id: id.clone(), to: TaskState::InputRequired, message: None, event_id: None, failure_reason: None },
        )
        .unwrap();
    assert_eq!(state(&runs, &id), TaskState::InputRequired);
    let request = DispatchRequest {
        dispatch_id: "d1".to_owned(),
        task_id: id.clone(),
        agent_id: "pm".to_owned(),
        thread_id: None,
        provider_id: None,
        reasons: vec![json!({ "purpose": "state", "event": held })],
    };
    let woken = |runs: &Runs| sql(runs, |tx| crate::a2a_service::wake_context(tx, &request, None));
    let open = woken(&runs);
    assert!(!open.contains("wait is over"), "{open}");
    assert!(open.contains("still unanswered") && open.contains("You cannot approve it"), "{open}");

    answer(&runs, &question, "allow");
    let over = woken(&runs);
    assert!(over.contains("That wait is over") && !over.contains("still unanswered"), "{over}");
}

/// One automatic resume, and no more.
fn ended(runs: &Runs, id: &str) -> Recovery {
    let limits = RecoveryLimits { max_consecutive: 1, ..RecoveryLimits::default() };
    run(runs, T0, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, id, &limits)).unwrap()
}

#[test]
fn an_allowed_request_does_not_renew_the_resumes_left() {
    let db = Db::new("approval-limit-allow");
    let runs = db.open();
    let id = working(&runs);
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "allow");
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert_eq!(ended(&runs, &id), Recovery::Failed("stalled"));
}

#[test]
fn a_denied_turn_is_not_resumed_until_somebody_says_how_to_go_on() {
    let db = Db::new("approval-limit-deny");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "deny");
    assert_eq!(ended(&runs, &id), Recovery::NotNeeded);
    assert_eq!(state(&runs, &id), TaskState::InputRequired);
    assert!(said(&runs, &id).contains("denied"), "{}", said(&runs, &id));
    assert_eq!(events(&runs, &id, "policy_decision"), 0);
    // A new word on it is a new turn, with the limit it had.
    reply(&runs, &id);
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
}

#[test]
fn a_denial_stands_whatever_is_answered_to_the_other_requests_of_the_run() {
    // (opened together, first answer, second answer, resumed)
    for (together, first, second, resumed) in [
        (true, "deny", "allow", false),
        (true, "allow", "deny", false),
        (false, "deny", "allow", false),
        (false, "allow", "deny", false),
        (true, "allow", "allow", true),
        (false, "allow", "allow", true),
    ] {
        let db = Db::new(&format!("approval-two-{together}-{first}-{second}"));
        let runs = db.open();
        let id = working(&runs);
        let one = ask(&runs, "approval");
        let other = together.then(|| ask_to(&runs, "approval", "that command"));
        answer(&runs, &one, first);
        let other = other.unwrap_or_else(|| ask_to(&runs, "approval", "that command"));
        answer(&runs, &other, second);
        let expected = if resumed { Recovery::Resumed } else { Recovery::NotNeeded };
        assert_eq!(ended(&runs, &id), expected, "{together} {first} {second}");
        let now = if resumed { TaskState::Working } else { TaskState::InputRequired };
        assert_eq!(state(&runs, &id), now, "{together} {first} {second}");
    }
}

#[test]
fn a_stop_after_a_denial_is_not_told_as_a_question_however_late() {
    let db = Db::new("approval-stop-late");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "deny");
    assert_eq!(ended(&runs, &id), Recovery::NotNeeded);
    // The thread is used for something else before the requester is woken.
    sql(&runs, |tx| tx.execute("INSERT INTO runs (id, thread_id, status) VALUES ('r2', 't-dev', 'completed')", []));
    let request = DispatchRequest {
        dispatch_id: "d1".to_owned(),
        task_id: id.clone(),
        agent_id: "pm".to_owned(),
        thread_id: None,
        provider_id: None,
        reasons: Vec::new(),
    };
    let woken = |runs: &Runs| sql(runs, |tx| crate::a2a_service::wake_context(tx, &request, None));
    let late = woken(&runs);
    assert!(late.contains("do not retry what was denied") && !late.contains("answer with message_task"), "{late}");

    // A question the assignee asks itself, once at work again, is answered as any other.
    for to in [TaskState::Working, TaskState::InputRequired] {
        LocalEndpoint::new(&runs)
            .report_status(
                &Caller::agent("dev"),
                StatusReport { task_id: id.clone(), to, message: None, event_id: None, failure_reason: None },
            )
            .unwrap();
    }
    let asked = woken(&runs);
    assert!(asked.contains("answer with message_task") && asked.contains("A refusal still stands"), "{asked}");
}

/// Puts an ACP permission request to the person of run `r1`, who chooses `choice`.
struct Person<'a> {
    runs: &'a Runs,
    choice: &'a str,
}

impl ProviderSink for Person<'_> {
    fn on_process_started(&self, _: Arc<OwnedProcessControl>) {}
    fn on_event(&self, _: ProviderEvent) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn request_decision(&self, decision: Decision) -> Option<Answer> {
        let options = serde_json::to_value(&decision.options).unwrap();
        let id = self.runs.open_provider_question("r1", decision.kind, &decision.question, &options, decision.subject.as_deref())
            .ok()
            .flatten()
            .unwrap();
        answer(self.runs, &id, self.choice);
        let value = self.runs.provider_answer(&id).ok().flatten().unwrap();
        Some(Answer { inbox_id: id, value })
    }
    fn answer_delivered(&self, _: &Answer, _: bool) {}
}

#[test]
fn an_acp_refusal_is_known_by_its_kind_and_answered_by_its_own_id() {
    for (kind, choice, resumed) in [
        ("reject_once", "deny", false),
        ("reject_once", "no", false),
        ("reject_always", "reject", false),
        ("reject_once", "r7", false),
        ("allow_once", "yes-once", true),
    ] {
        let db = Db::new(&format!("approval-acp-{choice}"));
        let runs = db.open();
        let id = working(&runs);
        let refusal = if resumed { "no" } else { choice };
        let asked = json!({ "id": 1, "method": "session/request_permission", "params": { "options": [
            { "optionId": refusal, "kind": if resumed { "reject_once" } else { kind }, "name": "Choose" },
            { "optionId": "yes-once", "kind": "allow_once", "name": "Allow once" },
        ] } });
        let mut request = ProviderRunRequest::full_access();
        request.permission_mode = PermissionMode::ApprovalRequired;
        let mut written = Vec::new();
        let handled = handle_server_message(&asked, &request, false, &mut written, &Person { runs: &runs, choice }, None);
        assert!(matches!(handled, Ok(true)));
        let reply: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(reply["result"]["outcome"]["optionId"], choice);
        let expected = if resumed { Recovery::Resumed } else { Recovery::NotNeeded };
        assert_eq!(ended(&runs, &id), expected, "{kind} {choice}");
    }
}

#[test]
fn a_refusal_is_lifted_by_new_work_another_assignee_or_the_same_request_allowed_and_nothing_else() {
    type Input = fn(&Runs, &str);
    fn said_by(runs: &Runs, id: &str, source: &str, intent: Option<&str>) {
        let mut said = message("said", intent.unwrap_or("info"));
        if intent.is_none() {
            said.metadata = None;
        }
        run(runs, T0, &PolicyDecider, |tx, ctx| manager::send_message(tx, ctx, id, said, source, &Remote::default())).unwrap();
    }
    fn moved(runs: &Runs, id: &str, thread: Option<&str>, agent: Option<&str>) {
        run(runs, T0, &PolicyDecider, |tx, ctx| manager::reassign_task(tx, ctx, id, thread, agent, "human")).unwrap();
    }
    fn reported(runs: &Runs, id: &str) {
        status(runs, T0, id, TaskState::InputRequired);
    }
    let cases: [(&str, Input, bool); 14] = [
        ("parent info", |r, id| said_by(r, id, "pm", Some("info")), false),
        ("parent without intent", |r, id| said_by(r, id, "pm", None), false),
        ("parent stand_by", |r, id| said_by(r, id, "pm", Some("stand_by")), false),
        ("parent question", |r, id| said_by(r, id, "pm", Some("question")), false),
        ("parent answer", |r, id| said_by(r, id, "pm", Some("answer")), false),
        ("person info", |r, id| said_by(r, id, "human", Some("info")), false),
        ("input report", reported, false),
        ("empty reassignment", |r, id| moved(r, id, None, None), false),
        ("same assignee", |r, id| moved(r, id, Some("t-dev"), Some("dev")), false),
        ("parent revision", |r, id| said_by(r, id, "pm", Some("revision_request")), true),
        ("parent instruction", |r, id| said_by(r, id, "pm", Some("instruction")), true),
        ("person without intent", |r, id| said_by(r, id, "human", None), true),
        ("another assignee", |r, id| moved(r, id, None, Some("dev2")), true),
        ("the same request allowed", |r, _| {
            let again = ask(r, "approval");
            answer(r, &again, "allow");
        }, true),
    ];
    for (name, input, lifts) in cases {
        let db = Db::new("approval-table");
        let runs = db.open();
        let id = working(&runs);
        sql(&runs, |tx| {
            tx.execute(
                "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES ('dev2', 'dev2', 'p1', 'r', 'active', 0)",
                [],
            )
        });
        let question = ask(&runs, "approval");
        answer(&runs, &question, "deny");
        let woken = |runs: &Runs| {
            actions(runs, &id).iter().filter(|a| a.kind == ActionKind::Wake.as_str() && a.target["agent"] == "dev").count()
        };
        let before = woken(&runs);
        input(&runs, &id);
        assert_eq!(!sql(&runs, |tx| approval::refusal_stands(tx, &id)), lifts, "{name}");
        if !lifts {
            assert_eq!(woken(&runs), before, "{name}");
        }
    }
}

#[test]
fn a_turn_that_asked_for_nothing_is_resumed_as_before() {
    let db = Db::new("approval-limit-control");
    let runs = db.open();
    let id = working(&runs);
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
    assert_eq!(ended(&runs, &id), Recovery::Failed("stalled"));
}

#[test]
fn a_report_sent_again_moves_nothing() {
    let db = Db::new("approval-resend");
    let runs = db.open();
    let id = working(&runs);
    ask(&runs, "approval");
    let report = |to: TaskState, event: &str| {
        LocalEndpoint::new(&runs).report_status(
            &Caller::agent("dev"),
            StatusReport { task_id: id.clone(), to, message: None, event_id: Some(event.to_owned()), failure_reason: None },
        )
    };
    let seen = |runs: &Runs| (state(runs, &id), events(runs, &id, "approval_held"), events(runs, &id, "status_update"), wake_reasons(runs, &id));
    report(TaskState::Working, "progress").unwrap();
    report(TaskState::InputRequired, "input").unwrap();
    reply(&runs, &id);
    approval::sweep(&runs).unwrap();
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    let before = seen(&runs);
    report(TaskState::InputRequired, "input").unwrap();
    report(TaskState::Working, "progress").unwrap();
    approval::sweep(&runs).unwrap();
    assert_eq!(seen(&runs), before);
}

#[test]
fn a_held_task_is_not_moved_to_a_thread_at_work() {
    let db = Db::new("approval-reassign");
    let runs = db.open();
    let id = working(&runs);
    sql(&runs, |tx| {
        tx.execute(
            "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES ('dev2', 'dev2', 'p1', 'r', 'active', 0)",
            [],
        )
    });
    let question = ask(&runs, "approval");
    let other = make(&runs, Mechanism::Managed, Some("t-busy")).task_id;
    status(&runs, T0, &other, TaskState::Working);
    let moved = |runs: &Runs, agent: Option<&str>| {
        run(runs, T0, &PolicyDecider, |tx, ctx| manager::reassign_task(tx, ctx, &id, Some("t-busy"), agent, "person"))
    };
    for agent in [None, Some("dev"), Some("dev2")] {
        let refused = moved(&runs, agent);
        assert!(matches!(refused, Err(A2aError::ThreadBusy)), "{agent:?}: {refused:?}");
        assert_eq!(row(&runs, &id).serving_thread.as_deref(), Some("t-dev"));
    }
    answer(&runs, &question, "allow");
    assert_eq!(state(&runs, &id), TaskState::Working);
}

fn reply(runs: &Runs, id: &str) {
    let sent = LocalEndpoint::new(runs).send_message(
        &Caller::Human,
        SendRequest {
            task_id: Some(id.to_owned()),
            new_task: None,
            parent_task_id: None,
            message: message("reply", "instruction"),
            remote: Remote::default(),
        },
    );
    assert!(sent.is_ok(), "{sent:?}");
}

#[test]
fn a_request_holds_the_task_until_it_is_answered_and_each_wait_is_told_once() {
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

    // A later request starts a new wait: both are told again. The requester's two wakes are one while
    // the first is still to be delivered.
    let second = ask(&runs, "approval");
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    assert_eq!(told(&runs, &id), (1, 2));
    assert_eq!(wake_reasons(&runs, &id), 2);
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

    reply(&runs, &id);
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
fn a_notice_lasts_as_long_as_its_wait_and_no_longer() {
    let db = Db::new("approval-notice");
    let runs = db.open();
    let id = working(&runs);
    let first = ask(&runs, "approval");
    let second = ask(&runs, "approval");
    sql(&runs, |tx| {
        tx.execute(
            "INSERT INTO grimoire_tool_items (id, thread_id, server_id, state, created_at) VALUES ('n', ?1, 'srv', 'sent', ?2)",
            rusqlite::params![format!("{}{first}", approval::NOTICE_THREAD), T0],
        )
    });
    let shown = || {
        super::human::tick(&runs, &Silent, T0).unwrap();
        sql(&runs, |tx| tx.query_row("SELECT state FROM grimoire_tool_items WHERE id = 'n'", [], |r| r.get::<_, String>(0)))
    };
    let wanted = |period: &str| sql(&runs, |tx| Ok(approval::notice(tx, &id, period)?.is_some()));
    answer(&runs, &first, "allow");
    assert_eq!(shown(), "sent");
    answer(&runs, &second, "deny");
    // The next wait begins before anything has looked at the old notice.
    let third = ask(&runs, "approval");
    assert!(!wanted(&first) && wanted(&third));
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
fn an_agents_own_wait_is_not_counted_as_work_after_an_earlier_request() {
    let db = Db::new("approval-own");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "allow");
    status(&runs, T0, &id, TaskState::AuthRequired);
    let busy: bool = sql(&runs, |tx| {
        tx.query_row(&format!("SELECT EXISTS (SELECT 1 FROM tasks t WHERE t.task_id = ?1 AND {})", approval::BUSY), [&id], |r| r.get(0))
    });
    assert!(!busy);
}

#[test]
fn only_a_listed_program_or_tool_is_named_outside_a_request() {
    use crate::provider::{program_name, tool_name};
    for (asked, named) in [
        ("git push https://token@example.invalid", Some("git")),
        (r#""C:\Program Files\PowerShell\7\pwsh.exe" -Command secret"#, Some("pwsh")),
        ("/usr/bin/curl -H 'Authorization: x'", Some("curl")),
        ("Python.EXE -c 1", Some("python")),
        ("./acme-merger-plan.sh", None),
        ("sk-ant-api03-abcdefgh", None),
        ("ghp_abcdefgh1234", None),
        (r"C:\Users\Taro Yamada\bin\tool.exe", None),
        ("API_KEY=abc123 ./run.sh", None),
        ("", None),
    ] {
        assert_eq!(program_name(asked), named, "{asked}");
    }
    assert_eq!(tool_name("Bash"), Some("Bash"));
    assert_eq!(tool_name("mcp__acme__merger"), None);
}
