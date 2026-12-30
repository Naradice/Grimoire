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
use crate::provider_app_server::answer_codex_request;
use crate::provider_sdk_worker::answer_tool_frame;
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
    runs.open_provider_question("r1", kind, &format!("Allow {what}? secret-token-value"), &own_options(), Some("command git"), None)
        .ok()
        .flatten()
        .unwrap()
}

/// The options of Core's own approvals.
fn own_options() -> Value {
    serde_json::to_value(Decision::approval(String::new()).options).unwrap()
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
fn a_refused_turn_is_resumed_like_any_other_and_waits_only_when_no_resume_is_left() {
    let db = Db::new("approval-limit-deny");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "deny");
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
    assert_eq!(state(&runs, &id), TaskState::Working);
    // Where another task would fail as stalled, this one waits, and says what was refused.
    assert_eq!(ended(&runs, &id), Recovery::NotNeeded);
    assert_eq!(state(&runs, &id), TaskState::InputRequired);
    assert!(said(&runs, &id).contains("command git") && !said(&runs, &id).contains("secret"), "{}", said(&runs, &id));
    // A new word on it is a new turn, with the limit it had.
    reply(&runs, &id);
    assert_eq!(state(&runs, &id), TaskState::Working);
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
}

/// The run asks for `operation`: what Core answers in the person's place, if anything.
fn again(runs: &Runs, operation: &str) -> Option<String> {
    match runs.repeat_of_refused("r1", operation, &Decision::approval(String::new()).options).ok().unwrap() {
        Some(approval::Again::Refuse(option)) => Some(option),
        Some(approval::Again::EndRun) => Some("end the run".to_owned()),
        None => None,
    }
}

/// Asks for `operation` and answers `choice`.
fn decided(runs: &Runs, operation: &str, choice: &str) {
    let question = ask_for(runs, operation);
    answer(runs, &question, choice);
}

fn ask_for(runs: &Runs, operation: &str) -> String {
    let asked = format!("Allow {operation}? secret-token-value");
    runs.open_provider_question("r1", "approval", &asked, &own_options(), Some("command git"), Some(operation))
        .ok()
        .flatten()
        .unwrap()
}

fn requests(runs: &Runs) -> i64 {
    sql(runs, |tx| tx.query_row("SELECT COUNT(*) FROM local_inbox", [], |r| r.get(0)))
}

#[test]
fn what_a_person_refused_is_refused_again_without_asking_and_nothing_else_is() {
    let db = Db::new("approval-repeat");
    let runs = db.open();
    let id = working(&runs);
    decided(&runs, "one", "deny");
    let (asked, notices) = (requests(&runs), told(&runs, &id));
    assert_eq!(again(&runs, "one").as_deref(), Some("deny"));
    assert_eq!((requests(&runs), told(&runs, &id)), (asked, notices));
    assert_eq!((events(&runs, &id, "approval_repeat_denied"), state(&runs, &id)), (1, TaskState::Working));
    // Another operation is the person's to decide, and so is a request with no way to refuse it.
    assert_eq!(again(&runs, "two"), None);
    assert_eq!(runs.repeat_of_refused("r1", "one", &[]).ok().unwrap(), None);
    // What a person allowed is never allowed again by Core.
    decided(&runs, "two", "allow");
    assert_eq!(again(&runs, "two"), None);
    // The last answer of the person on an operation is the one that stands.
    let (first, second) = (ask_for(&runs, "three"), ask_for(&runs, "three"));
    answer(&runs, &first, "deny");
    answer(&runs, &second, "allow");
    assert_eq!(again(&runs, "three"), None);
}

#[test]
fn a_task_that_keeps_asking_for_what_was_refused_waits_for_input() {
    let db = Db::new("approval-repeat-limit");
    let runs = db.open();
    let id = working(&runs);
    decided(&runs, "one", "deny");
    for now in [TaskState::Working, TaskState::Working, TaskState::InputRequired] {
        assert_eq!(again(&runs, "one").as_deref(), Some("deny"));
        assert_eq!(state(&runs, &id), now);
    }
    assert!(said(&runs, &id).contains("kept asking") && said(&runs, &id).contains("command git"), "{}", said(&runs, &id));
    // Sent on again, it has the same number of repeats before it waits once more.
    reply(&runs, &id);
    assert_eq!(again(&runs, "one").as_deref(), Some("deny"));
    assert_eq!(state(&runs, &id), TaskState::Working);
}

#[test]
fn what_is_asked_while_another_request_is_open_is_judged_at_the_end_of_the_turn() {
    let db = Db::new("approval-repeat-open");
    let runs = db.open();
    let id = working(&runs);
    decided(&runs, "one", "deny");
    let other = ask_for(&runs, "two");
    for _ in 0..3 {
        assert_eq!(again(&runs, "one").as_deref(), Some("deny"));
    }
    assert_eq!(state(&runs, &id), TaskState::AuthRequired);
    answer(&runs, &other, "allow");
    assert_eq!(ended(&runs, &id), Recovery::NotNeeded);
    assert_eq!(state(&runs, &id), TaskState::InputRequired);
}

#[test]
fn a_stop_after_a_denial_is_not_told_as_a_question_however_late() {
    let db = Db::new("approval-stop-late");
    let runs = db.open();
    let id = working(&runs);
    let question = ask(&runs, "approval");
    answer(&runs, &question, "deny");
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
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
    assert!(asked.contains("answer with message_task") && asked.contains("A person denied"), "{asked}");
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
        if let Some(operation) = &decision.operation
            && let Ok(Some(approval::Again::Refuse(value))) = self.runs.repeat_of_refused("r1", operation, &decision.options)
        {
            return Some(Answer { inbox_id: String::new(), value });
        }
        let id = self.runs.open_provider_question("r1", decision.kind, &decision.question, &options, decision.subject.as_deref(), decision.operation.as_deref())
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
fn an_acp_refusal_is_known_by_its_kind_and_given_again_by_its_own_id() {
    for (kind, choice, refused) in [
        ("reject_once", "deny", true),
        ("reject_once", "no", true),
        ("reject_always", "reject", true),
        ("reject_once", "r7", true),
        ("allow_once", "yes-once", false),
    ] {
        let db = Db::new(&format!("approval-acp-{choice}"));
        let runs = db.open();
        let id = working(&runs);
        let refusal = if refused { choice } else { "no" };
        // The same command, told in other words the second time, then a request with no details.
        let asked = |words: &str, detailed: bool| {
            let mut call = json!({ "title": "git push", "kind": "execute" });
            if detailed {
                call["rawInput"] = json!({ "command": "git push", "description": words });
            }
            json!({ "id": 1, "method": "session/request_permission", "params": { "toolCall": call, "options": [
                { "optionId": refusal, "kind": if refused { kind } else { "reject_once" }, "name": "Choose" },
                { "optionId": "yes-once", "kind": "allow_once", "name": "Allow once" },
            ] } })
        };
        let mut request = ProviderRunRequest::full_access();
        request.permission_mode = PermissionMode::ApprovalRequired;
        let put = |message: Value| {
            let mut written = Vec::new();
            let handled = handle_server_message(&message, &request, false, &mut written, &Person { runs: &runs, choice }, None);
            assert!(matches!(handled, Ok(true)));
            let reply: Value = serde_json::from_slice(&written).unwrap();
            assert_eq!(reply["result"]["outcome"]["optionId"], choice);
        };
        put(asked("push it", true));
        put(asked("try to push once more", true));
        assert_eq!(requests(&runs), if refused { 1 } else { 2 }, "{kind} {choice}");
        assert_eq!(events(&runs, &id, "approval_repeat_denied"), i64::from(refused), "{kind} {choice}");
        put(asked("push it", false));
        assert_eq!(requests(&runs), if refused { 2 } else { 3 }, "{kind} {choice}");
    }
}

/// Keeps what is asked for, and refuses it.
#[derive(Default)]
struct Asked(std::sync::Mutex<Vec<Option<String>>>);

impl ProviderSink for Asked {
    fn on_process_started(&self, _: Arc<OwnedProcessControl>) {}
    fn on_event(&self, _: ProviderEvent) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn request_decision(&self, decision: Decision) -> Option<Answer> {
        self.0.lock().unwrap().push(decision.operation);
        Some(Answer { inbox_id: String::new(), value: "deny".to_owned() })
    }
    fn answer_delivered(&self, _: &Answer, _: bool) {}
}

#[test]
fn an_operation_is_known_again_only_where_the_request_says_enough() {
    let asked = Asked::default();
    let mut request = ProviderRunRequest::full_access();
    request.permission_mode = PermissionMode::ApprovalRequired;
    let codex = |method: &str, params: Value| {
        let message = json!({ "id": 1, "method": method, "params": params });
        answer_codex_request(&request, &message, &Default::default(), &mut Vec::new(), &asked).ok().unwrap();
    };
    let command = "item/commandExecution/requestApproval";
    codex(command, json!({ "itemId": "1", "command": "git status", "cwd": "red", "reason": "a" }));
    codex(command, json!({ "itemId": "2", "command": "git status", "cwd": "red", "reason": "b" }));
    codex(command, json!({ "itemId": "3", "command": "git status", "cwd": "blue" }));
    codex(command, json!({ "itemId": "4", "command": "git status" }));
    codex("item/fileChange/requestApproval", json!({ "itemId": "5" }));
    let claude = |tool: &str, input: Value, place: &str| {
        let frame = json!({ "type": "can_use_tool", "requestId": "q", "toolName": tool, "input": input });
        let place = Some(std::path::Path::new(place));
        answer_tool_frame(&frame, PermissionMode::ApprovalRequired, place, &mut Vec::new(), &asked).ok().unwrap();
    };
    claude("Bash", json!({ "command": "git status", "description": "a" }), "red");
    claude("Bash", json!({ "command": "git status", "description": "b" }), "red");
    claude("Bash", json!({ "command": "git status" }), "blue");
    claude("Bash", json!({ "command": "git status", "dangerouslyDisableSandbox": true }), "red");
    claude("Write", json!({ "file_path": "a", "content": "one" }), "red");
    claude("Write", json!({ "file_path": "a", "content": "two" }), "red");
    claude("Write", json!({}), "red");
    // Words about it, or empty text, are not an operation.
    claude("Bash", json!({ "description": "list drafts" }), "red");
    claude("Write", json!({ "description": "count notes" }), "red");
    codex(command, json!({ "itemId": "6", "command": "", "cwd": "", "reason": "a" }));
    codex(command, json!({ "itemId": "7", "command": "git status", "cwd": " " }));
    let seen = asked.0.into_inner().unwrap();
    assert!(seen[12..].iter().all(Option::is_none) && seen.len() == 16, "{seen:?}");
    let same = |a: usize, b: usize| seen[a].is_some() && seen[a] == seen[b];
    assert!(same(0, 1) && !same(0, 2) && seen[3].is_none() && seen[4].is_none(), "{seen:?}");
    assert!(same(5, 6) && !same(5, 7) && !same(5, 8) && !same(9, 10) && seen[11].is_none(), "{seen:?}");
}

#[test]
fn no_message_report_or_reassignment_lifts_a_refusal_or_stops_the_task() {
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
    let cases: [(&str, Input); 10] = [
        ("parent info", |r, id| said_by(r, id, "pm", Some("info"))),
        ("parent without intent", |r, id| said_by(r, id, "pm", None)),
        ("parent stand_by", |r, id| said_by(r, id, "pm", Some("stand_by"))),
        ("parent question", |r, id| said_by(r, id, "pm", Some("question"))),
        ("parent answer", |r, id| said_by(r, id, "pm", Some("answer"))),
        ("parent revision", |r, id| said_by(r, id, "pm", Some("revision_request"))),
        ("person answer", |r, id| said_by(r, id, "human", Some("answer"))),
        ("person without intent", |r, id| said_by(r, id, "human", None)),
        ("empty reassignment", |r, id| moved(r, id, None, None)),
        ("same assignee", |r, id| moved(r, id, Some("t-dev"), Some("dev"))),
    ];
    for (name, input) in cases {
        let db = Db::new("approval-table");
        let runs = db.open();
        let id = working(&runs);
        decided(&runs, "one", "deny");
        input(&runs, &id);
        assert_eq!(state(&runs, &id), TaskState::Working, "{name}");
        assert_eq!(again(&runs, "one").as_deref(), Some("deny"), "{name}");
        assert_eq!(requests(&runs), 1, "{name}");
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

/// An ACP edit request with these options, answered by `person` where Core does not: the option sent back.
fn acp_asks(runs: &Runs, call: Value, options: &[(&str, &str)], person: &str) -> String {
    let options: Vec<Value> =
        options.iter().map(|(id, kind)| json!({ "optionId": id, "kind": kind, "name": id })).collect();
    let message = json!({ "id": 1, "method": "session/request_permission", "params": { "toolCall": call, "options": options } });
    let mut request = ProviderRunRequest::full_access();
    request.permission_mode = PermissionMode::ApprovalRequired;
    let mut written = Vec::new();
    let handled = handle_server_message(&message, &request, false, &mut written, &Person { runs, choice: person }, None);
    assert!(matches!(handled, Ok(true)));
    let reply: Value = serde_json::from_slice(&written).unwrap();
    reply["result"]["outcome"]["optionId"].as_str().unwrap().to_owned()
}

fn edit_call() -> Value {
    json!({ "kind": "edit", "rawInput": { "file_path": "example.md", "content": "A" } })
}

#[test]
fn a_repeated_refusal_never_allows_and_never_reaches_further_than_the_persons() {
    // (the person's choice first, what is offered the second time, who answers then, what is sent)
    let cases: [(&str, &[(&str, &str)], &str, &str, i64); 6] = [
        // A name that says no on an option that allows: nothing can be read from the request.
        ("reject_once", &[("deny", "allow_once"), ("r8", "reject_once")], "r8", "r8", 2),
        ("reject_once", &[("r2", "reject_always"), ("r3", "reject_once"), ("a", "allow_once")], "a", "r3", 1),
        ("reject_once", &[("r2", "reject_always"), ("a", "allow_once")], "a", "a", 2),
        ("reject_always", &[("r3", "reject_once"), ("r2", "reject_always")], "r3", "r2", 1),
        ("reject_always", &[("r3", "reject_once"), ("a", "allow_once")], "a", "a", 2),
        ("reject_once", &[("deny", ""), ("a", "allow_once")], "a", "a", 2),
    ];
    for (first, offered, person, sent, asked) in cases {
        let db = Db::new("approval-scope");
        let runs = db.open();
        let id = working(&runs);
        assert_eq!(acp_asks(&runs, edit_call(), &[("a1", "allow_once"), ("r7", first)], "r7"), "r7");
        assert_eq!(acp_asks(&runs, edit_call(), offered, person), sent, "{first} {offered:?}");
        assert_eq!(requests(&runs), asked, "{first} {offered:?}");
        assert_eq!(events(&runs, &id, "approval_repeat_denied"), i64::from(asked == 1), "{first} {offered:?}");
    }
}

/// The way on for an ACP agent that asks about a Grimoire tool without offering one call only.
#[test]
fn a_person_can_let_an_own_tool_through_where_no_single_call_is_offered() {
    let db = Db::new("approval-own-tool");
    let runs = db.open();
    working(&runs);
    let call = json!({ "title": "MCP Tool report_task", "kind": "other",
        "rawInput": { "ServerName": "grimoire", "ToolName": "report_task", "Arguments": {} } });
    assert_eq!(acp_asks(&runs, call, &[("always", "allow_always"), ("no", "reject_once")], "always"), "always");
    assert_eq!(requests(&runs), 1);
}

#[test]
fn what_is_recorded_as_refused_goes_by_the_kind_of_the_option_chosen() {
    for (choice, kind, outcome) in [
        ("deny", "allow_once", "answered"),
        ("allow", "reject_once", "denied"),
        ("deny", "", "answered"),
        ("x", "reject_always", "denied"),
    ] {
        let db = Db::new("approval-kind");
        let runs = db.open();
        let id = working(&runs);
        acp_asks(&runs, edit_call(), &[(choice, kind)], choice);
        assert_eq!(sql(&runs, |tx| approval::last_outcome(tx, &id)).as_deref(), Some(outcome), "{choice} {kind}");
    }
}

#[test]
fn a_request_that_does_not_name_its_operation_is_put_to_the_person() {
    let calls = [
        // Two tools that only the title tells apart.
        (json!({ "title": "MCP Tool notes.lookup", "kind": "other", "rawInput": { "key": "demo" } }),
         json!({ "title": "MCP Tool archive.lookup", "kind": "other", "rawInput": { "key": "demo" } })),
        // Two titles, the same target.
        (json!({ "title": "notes.write", "kind": "edit", "rawInput": { "path": "a" } }),
         json!({ "title": "archive.write", "kind": "edit", "rawInput": { "path": "a" } })),
        // Nothing but words about it.
        (json!({ "title": "list drafts", "kind": "execute", "rawInput": { "description": "list drafts" } }),
         json!({ "title": "count notes", "kind": "execute", "rawInput": { "description": "count notes" } })),
        (json!({ "kind": "execute", "rawInput": { "command": "" } }), json!({ "kind": "execute", "rawInput": { "command": "" } })),
        (json!({ "kind": "edit", "rawInput": { "content": "A" } }), json!({ "kind": "edit", "rawInput": { "content": "A" } })),
    ];
    for (one, other) in calls {
        let db = Db::new("approval-unnamed");
        let runs = db.open();
        let id = working(&runs);
        let options: &[(&str, &str)] = &[("a", "allow_once"), ("r", "reject_once")];
        acp_asks(&runs, one.clone(), options, "r");
        acp_asks(&runs, other, options, "r");
        assert_eq!((requests(&runs), events(&runs, &id, "approval_repeat_denied")), (2, 0), "{one}");
    }
}

#[test]
fn a_run_that_goes_on_asking_for_what_was_refused_is_ended() {
    let db = Db::new("approval-run-limit");
    let runs = db.open();
    let id = working(&runs);
    decided(&runs, "one", "deny");
    for repeat in 1..10 {
        assert_eq!(again(&runs, "one").as_deref(), Some("deny"), "{repeat}");
    }
    assert_eq!(again(&runs, "one").as_deref(), Some("end the run"));
    assert_eq!((events(&runs, &id, "approval_run_ended"), events(&runs, &id, "approval_cut_off")), (1, 1));
    assert_eq!((requests(&runs), state(&runs, &id)), (1, TaskState::InputRequired));
    // Sent on again after the run, it does not stop for the repeats of before.
    reply(&runs, &id);
    assert_eq!(ended(&runs, &id), Recovery::Resumed);
}

/// An attempt: nobody answers it.
struct Unattended;

impl ProviderSink for Unattended {
    fn on_process_started(&self, _: Arc<OwnedProcessControl>) {}
    fn on_event(&self, _: ProviderEvent) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn unattended(&self) -> Option<Vec<String>> {
        Some(Vec::new())
    }
    fn request_decision(&self, _: Decision) -> Option<Answer> {
        panic!("an attempt asked a person")
    }
    fn answer_delivered(&self, _: &Answer, _: bool) {}
}

/// The outcome sent back for these options.
fn acp_outcome(sink: &dyn ProviderSink, options: &[(&str, &str)]) -> Value {
    let options: Vec<Value> =
        options.iter().map(|(id, kind)| json!({ "optionId": id, "kind": kind, "name": id })).collect();
    let message = json!({ "id": 1, "method": "session/request_permission",
        "params": { "toolCall": edit_call(), "options": options } });
    let mut request = ProviderRunRequest::full_access();
    request.permission_mode = PermissionMode::ApprovalRequired;
    let mut written = Vec::new();
    assert!(matches!(handle_server_message(&message, &request, false, &mut written, sink, None), Ok(true)));
    serde_json::from_slice::<Value>(&written).unwrap()["result"]["outcome"].clone()
}

#[test]
fn an_id_that_means_two_things_is_never_sent_and_never_recorded_as_a_refusal() {
    let cancelled = json!({ "outcome": "cancelled" });
    for other in ["allow_once", "allow_always", "reject_always", ""] {
        for options in [[("x", other), ("x", "reject_once")], [("x", "reject_once"), ("x", other)]] {
            // Asked of a person, first and again.
            let db = Db::new("approval-same-id");
            let runs = db.open();
            let id = working(&runs);
            let person = Person { runs: &runs, choice: "x" };
            for asked in 1..=2 {
                assert_eq!(acp_outcome(&person, &options), cancelled, "{options:?}");
                assert_eq!(requests(&runs), asked, "{options:?}");
                assert_eq!(sql(&runs, |tx| approval::last_outcome(tx, &id)).as_deref(), Some("answered"), "{options:?}");
            }
            // In an attempt.
            assert_eq!(acp_outcome(&Unattended, &options), cancelled, "{options:?}");
        }
    }
    // A sole refusal under its own id is given as before, also beside the ambiguous one.
    let beside = [("x", "allow_once"), ("x", "reject_once"), ("r", "reject_once")];
    let sent = json!({ "outcome": "selected", "optionId": "r" });
    assert_eq!(acp_outcome(&Unattended, &beside), sent);
    let db = Db::new("approval-same-id-beside");
    let runs = db.open();
    let id = working(&runs);
    assert_eq!(acp_outcome(&Person { runs: &runs, choice: "r" }, &beside), sent);
    assert_eq!(sql(&runs, |tx| approval::last_outcome(tx, &id)).as_deref(), Some("denied"));
}

#[test]
fn a_refusal_is_not_given_again_where_nothing_is_offered() {
    let db = Db::new("approval-nothing-offered");
    let runs = db.open();
    let id = working(&runs);
    let person = Person { runs: &runs, choice: "deny" };
    acp_outcome(&Person { runs: &runs, choice: "r" }, &[("r", "reject_once")]);
    acp_outcome(&person, &[]);
    assert_eq!((requests(&runs), events(&runs, &id, "approval_repeat_denied")), (2, 0));
}
