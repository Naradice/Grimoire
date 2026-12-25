//! The rules for a network that fails, with a scripted remote. The same rules against a real agent
//! are in `tests/a2a.rs`.

use super::client::{self, CallError, Remote};
use super::http::{Register, keep, offered, unchanged};
use super::sync::step;
use super::{RemoteAgent, queue};
use crate::a2a::decider::PolicyDecider;
use crate::a2a::manager::{self, Ctx, Mechanism, NewTask};
use crate::a2a::model::{Message, Part, Role};
use crate::runs::Runs;
use rusqlite::Transaction;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;

#[derive(Default)]
struct Fake {
    sends: RefCell<VecDeque<Result<Value, CallError>>>,
    gets: RefCell<VecDeque<Result<Value, CallError>>>,
    lists: RefCell<VecDeque<Result<Value, CallError>>>,
    cancels: RefCell<VecDeque<Result<Value, CallError>>>,
    sent: RefCell<Vec<Value>>,
    canceled: RefCell<Vec<String>>,
    /// The address of every call, and the context of every list.
    called: RefCell<Vec<String>>,
    listed: RefCell<Vec<String>>,
}

impl Remote for Fake {
    fn send(&self, agent: &RemoteAgent, message: &Value) -> Result<Value, CallError> {
        self.called.borrow_mut().push(agent.endpoint_url.clone());
        self.sent.borrow_mut().push(message.clone());
        self.sends.borrow_mut().pop_front().expect("an unexpected send")
    }

    fn get(&self, agent: &RemoteAgent, _: &str) -> Result<Value, CallError> {
        self.called.borrow_mut().push(agent.endpoint_url.clone());
        self.gets.borrow_mut().pop_front().expect("an unexpected read")
    }

    fn list(&self, agent: &RemoteAgent, context: &str) -> Result<Value, CallError> {
        self.called.borrow_mut().push(agent.endpoint_url.clone());
        self.listed.borrow_mut().push(context.to_owned());
        self.lists.borrow_mut().pop_front().expect("an unexpected list")
    }

    fn cancel(&self, agent: &RemoteAgent, task_id: &str) -> Result<Value, CallError> {
        self.called.borrow_mut().push(agent.endpoint_url.clone());
        self.canceled.borrow_mut().push(task_id.to_owned());
        self.cancels.borrow_mut().pop_front().unwrap_or_else(|| Ok(task("TASK_STATE_CANCELED", &[])))
    }
}

struct World {
    path: std::path::PathBuf,
    runs: Option<Runs>,
    task: String,
}

impl Drop for World {
    fn drop(&mut self) {
        self.runs = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl World {
    fn new(label: &str) -> Self {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("grimoire-remote-{label}-{}-{stamp}.sqlite", std::process::id()));
        let runs = Runs::open(&path, 1024).unwrap();
        let mut world = Self { path, runs: Some(runs), task: String::new() };
        world.task = world.sql(|tx| {
            tx.execute_batch(
                "INSERT INTO projects (id, name, updated_at_ms) VALUES ('p', 'P', 0);
                 INSERT INTO roles (id, name, updated_at_ms) VALUES ('pm', 'pm', 0), ('ext', 'ext', 0);
                 INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms)
                   VALUES ('pm-a', 'pm', 'p', 'pm', 'active', 0), ('ext-a', 'ext', 'p', 'ext', 'active', 0);
                 INSERT INTO remote_agents (agent_id, name, role_id, card_url, card_json, endpoint_url, status, created_ms, updated_ms)
                   VALUES ('ext-a', 'ext', 'ext', 'https://agent.example/card.json', '{}', 'https://agent.example', 'active', 0, 0);",
            )?;
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &PolicyDecider);
            let mut new = NewTask::new(Mechanism::Managed);
            new.requester_agent = Some("pm-a".into());
            new.assignee_agent = Some("ext-a".into());
            new.message = Some(Message {
                message_id: "brief".into(),
                context_id: None,
                task_id: None,
                role: Role::Agent,
                parts: vec![Part::text("do it")],
                metadata: Some(json!({ "grimoire.intent": "instruction" })),
                extensions: Vec::new(),
                reference_task_ids: Vec::new(),
            });
            let task = manager::create_task(tx, &mut ctx, new).unwrap().task_id;
            queue(tx, &task, "ext-a", ctx.now)?;
            Ok(task)
        });
        world
    }

    fn runs(&self) -> &Runs {
        self.runs.as_ref().unwrap()
    }

    fn sql<T>(&self, change: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>) -> T {
        self.runs().with_transaction(|tx| Ok::<_, rusqlite::Error>((change(tx)?, Vec::new()))).unwrap()
    }

    fn text(&self, sql: &str) -> String {
        self.sql(|tx| tx.query_row(sql, [], |r| r.get::<_, Option<String>>(0)).map(Option::unwrap_or_default))
    }

    fn count(&self, sql: &str) -> i64 {
        self.sql(|tx| tx.query_row(sql, [], |r| r.get(0)))
    }

    fn state(&self) -> String {
        self.text("SELECT state FROM tasks")
    }

    fn step(&self, remote: &Fake) {
        // Due now, whatever the back-off said.
        self.sql(|tx| {
            tx.execute("UPDATE remote_tasks SET next_poll_ms = 0", [])?;
            tx.execute("UPDATE remote_sends SET next_attempt_ms = 0", []).map(drop)
        });
        step(self.runs(), remote, &self.task, false).unwrap();
    }

    /// As if the send had been made long enough ago for a missing message to mean something.
    fn age_sends(&self) {
        self.sql(|tx| tx.execute("UPDATE remote_sends SET created_ms = created_ms - 120000, started_ms = started_ms - 120000", []).map(drop));
    }
}

fn task(state: &str, history: &[&str]) -> Value {
    let history: Vec<Value> = history.iter().map(|id| json!({ "messageId": id, "role": "ROLE_USER", "parts": [{ "text": "x" }] })).collect();
    json!({ "id": "r1", "contextId": "c1", "status": { "state": state, "timestamp": "2026-12-25T00:00:00Z" }, "history": history })
}

fn answer(state: &str) -> Result<Value, CallError> {
    Ok(json!({ "task": task(state, &[]) }))
}

#[test]
fn a_send_of_unknown_fate_is_looked_for_and_never_sent_again() {
    let world = World::new("unknown");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(Err(CallError::Unknown("timed out".into())));
    world.step(&remote);
    assert_eq!(world.text("SELECT state FROM remote_sends"), "unknown");
    // Soon after, not having it says nothing: the request may still arrive.
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [] })));
    world.step(&remote);
    assert_eq!(world.state(), "TASK_STATE_SUBMITTED");
    world.age_sends();
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [] })));
    world.step(&remote);
    assert_eq!(world.state(), "TASK_STATE_FAILED");
    assert_eq!(world.text("SELECT failure_reason FROM tasks"), "delivery_unknown");
    assert_eq!(remote.sent.borrow().len(), 1);
}

#[test]
fn a_send_that_did_arrive_is_adopted_from_the_agents_record() {
    let world = World::new("adopt");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(Err(CallError::Unknown("reset".into())));
    world.step(&remote);
    let message_id = remote.sent.borrow()[0]["messageId"].as_str().unwrap().to_owned();
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [task("TASK_STATE_WORKING", &[&message_id])] })));
    world.step(&remote);
    assert_eq!(world.state(), "TASK_STATE_WORKING");
    assert_eq!(world.text("SELECT state FROM remote_sends"), "sent");
    assert_eq!(world.text("SELECT remote_task_id FROM tasks"), "r1");
    assert_eq!(remote.sent.borrow().len(), 1);
}

#[test]
fn a_send_that_never_left_is_tried_again_and_an_agent_gone_for_a_day_fails_the_task() {
    let world = World::new("unreachable");
    let remote = Fake::default();
    for _ in 0..3 {
        remote.sends.borrow_mut().push_back(Err(CallError::NotSent("refused".into())));
    }
    world.step(&remote);
    assert_eq!((world.state().as_str(), world.text("SELECT state FROM remote_sends").as_str()), ("TASK_STATE_SUBMITTED", "pending"));
    world.sql(|tx| tx.execute("UPDATE remote_tasks SET failing_since_ms = failing_since_ms - 7200000", []).map(drop));
    world.step(&remote);
    assert_eq!(world.count("SELECT COUNT(*) FROM scheduler_actions WHERE target_json LIKE '%remote_unreachable%'"), 1);
    assert_eq!(world.state(), "TASK_STATE_SUBMITTED");
    world.sql(|tx| tx.execute("UPDATE remote_tasks SET failing_since_ms = failing_since_ms - 86400000", []).map(drop));
    world.step(&remote);
    assert_eq!(world.text("SELECT failure_reason FROM tasks"), "remote_unreachable");
    let sent = remote.sent.borrow();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|m| m["messageId"] == sent[0]["messageId"]), "one message, one id");
}

#[test]
fn the_same_record_read_twice_changes_nothing_and_a_lost_task_fails() {
    let world = World::new("twice");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(answer("TASK_STATE_INPUT_REQUIRED"));
    world.step(&remote);
    assert_eq!(world.state(), "TASK_STATE_INPUT_REQUIRED");
    let events = world.count("SELECT COUNT(*) FROM task_events");
    remote.gets.borrow_mut().push_back(Ok(task("TASK_STATE_INPUT_REQUIRED", &[])));
    world.step(&remote);
    assert_eq!(world.count("SELECT COUNT(*) FROM task_events"), events);
    remote.gets.borrow_mut().push_back(Err(CallError::Refused { status: 404, reason: "TASK_NOT_FOUND".into() }));
    world.step(&remote);
    assert_eq!(world.text("SELECT failure_reason FROM tasks"), "remote_task_lost");
}

#[test]
fn a_task_ended_here_is_canceled_there() {
    let world = World::new("cancel");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(answer("TASK_STATE_WORKING"));
    world.step(&remote);
    world.sql(|tx| {
        let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &PolicyDecider);
        manager::cancel_task(tx, &mut ctx, &world.task, "human").unwrap();
        Ok(())
    });
    world.step(&remote);
    assert_eq!(*remote.canceled.borrow(), ["r1"]);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 1);
}

#[test]
fn a_removed_agents_open_task_fails() {
    let world = World::new("removed");
    let remote = Fake::default();
    world.sql(|tx| {
        tx.execute("UPDATE remote_agents SET status = 'removed'", [])?;
        super::detach(tx, "ext-a", "remote_removed")
    });
    world.step(&remote);
    assert_eq!(world.text("SELECT failure_reason FROM tasks"), "remote_removed");
}

#[test]
fn only_https_or_this_machine_is_called_and_no_credential_in_a_url() {
    assert!(client::checked_url("https://agent.example/a", false).is_ok());
    assert!(client::checked_url("http://127.0.0.1:8/a", false).is_ok());
    assert!(client::checked_url("http://[::1]:8/a", false).is_ok());
    assert_eq!(client::checked_url("http://agent.example", false), Err("http_not_allowed"));
    assert!(client::checked_url("http://agent.example", true).is_ok());
    assert_eq!(client::checked_url("https://user:pw@agent.example", false), Err("url_with_credentials"));
    assert_eq!(client::checked_url("file:///c:/x", false), Err("invalid_url"));
    let card = client::card_location("https://agent.example/base/", false).unwrap();
    assert_eq!(card.as_str(), "https://agent.example/base/.well-known/agent-card.json");
}

#[test]
fn a_card_must_offer_http_json_of_version_one_at_a_url_core_will_call() {
    let interface = |binding: &str, version: &str, url: &str| {
        json!({ "supportedInterfaces": [{ "protocolBinding": binding, "protocolVersion": version, "url": url }] })
    };
    assert!(client::read_card(&interface("HTTP+JSON", "1.0", "https://a.example/x/"), false).is_ok());
    assert_eq!(client::read_card(&interface("JSONRPC", "1.0", "https://a.example"), false), Err("card_without_http_json_1"));
    assert_eq!(client::read_card(&interface("HTTP+JSON", "0.3", "https://a.example"), false), Err("card_without_http_json_1"));
    assert_eq!(client::read_card(&interface("HTTP+JSON", "1.0", "http://a.example"), false), Err("http_not_allowed"));
    assert_eq!(client::secret("env:PATH"), Err("secret_variable_not_allowed"));
    assert_eq!(client::secret("literal"), Err("secret_reference"));
}

impl World {
    fn cancel_here(&self) {
        self.sql(|tx| {
            let mut ctx = Ctx::new(crate::a2a::endpoint::now_ms(), &PolicyDecider);
            manager::cancel_task(tx, &mut ctx, &self.task, "human").unwrap();
            Ok(())
        });
    }

    /// Registers the agent `ext-a` again, at `endpoint`.
    fn register_again(&self, endpoint: &str) {
        self.sql(|tx| {
            let request = Register { name: "ext".into(), card_url: "https://agent.example/card.json".into(), auth: None, allow_http: false };
            let card = client::Card { endpoint: endpoint.to_owned(), tenant: None, streaming: false };
            // As `keep` finds it: the registration of this name.
            tx.execute("UPDATE remote_agents SET agent_id = ?1", [super::agent_id("ext")])?;
            tx.execute("UPDATE remote_tasks SET agent_id = ?1", [super::agent_id("ext")])?;
            keep(tx, "ext", &request, "https://agent.example/card.json", &json!({}), &card)
        });
    }

    fn alerts(&self, reason: &str) -> i64 {
        self.count(&format!("SELECT COUNT(*) FROM scheduler_actions WHERE target_json LIKE '%{reason}%'"))
    }
}

#[test]
fn a_task_given_to_one_address_is_never_taken_to_another() {
    let world = World::new("replaced");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(answer("TASK_STATE_WORKING"));
    world.step(&remote);
    world.register_again("https://other.example");
    world.step(&remote);
    assert_eq!(world.text("SELECT failure_reason FROM tasks"), "remote_replaced");
    assert_eq!(*remote.canceled.borrow(), ["r1"]);
    assert!(remote.called.borrow().iter().all(|at| at == "https://agent.example"), "{:?}", remote.called.borrow());
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 1);
}

#[test]
fn a_refresh_does_not_bring_back_a_registration_removed_while_it_fetched() {
    let world = World::new("refresh");
    let was = world.sql(|tx| super::read(tx, "ext-a")).unwrap();
    assert!(world.sql(|tx| unchanged(tx, &was)));
    world.sql(|tx| tx.execute("UPDATE remote_agents SET status = 'removed'", []).map(drop));
    assert!(!world.sql(|tx| unchanged(tx, &was)));
}

#[test]
fn an_unknown_send_is_looked_for_in_the_context_it_named_counted_from_when_it_began() {
    let world = World::new("context");
    let remote = Fake::default();
    // Queued long ago, sent only now.
    world.sql(|tx| tx.execute("UPDATE remote_sends SET created_ms = created_ms - 600000", []).map(drop));
    remote.sends.borrow_mut().push_back(Err(CallError::Unknown("timed out".into())));
    world.step(&remote);
    // What was sent is what is kept: a follow-up names the earlier task's context.
    world.sql(|tx| tx.execute("UPDATE remote_sends SET context_id = 'followed'", []).map(drop));
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [] })));
    world.step(&remote);
    assert_eq!(*remote.listed.borrow(), ["followed"]);
    assert_eq!(world.state(), "TASK_STATE_SUBMITTED", "it has only just been sent");
    // A stop during the call leaves it `sending`: read the same way, and not sent again.
    world.sql(|tx| tx.execute("UPDATE remote_sends SET state = 'sending'", []).map(drop));
    world.step(&remote);
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [] })));
    world.step(&remote);
    assert_eq!(*remote.listed.borrow(), ["followed", "followed"]);
    assert_eq!(remote.sent.borrow().len(), 1);
}

#[test]
fn a_time_out_or_a_rate_limit_does_not_prove_a_request_was_not_taken() {
    for status in [408, 425, 429, 500, 503] {
        assert!(matches!(client::of_status(status, String::new()), CallError::Unknown(_)), "{status}");
    }
    assert!(matches!(client::of_status(400, String::new()), CallError::Refused { .. }));
}

#[test]
fn a_task_canceled_while_its_send_is_unknown_is_found_canceled_and_confirmed() {
    let world = World::new("cancel-unknown");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(Err(CallError::Unknown("reset".into())));
    world.step(&remote);
    let message_id = remote.sent.borrow()[0]["messageId"].as_str().unwrap().to_owned();
    world.cancel_here();
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [task("TASK_STATE_WORKING", &[&message_id])] })));
    world.step(&remote);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 0);
    // Taken and still working: not done with.
    remote.cancels.borrow_mut().push_back(Ok(task("TASK_STATE_WORKING", &[])));
    world.step(&remote);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 0);
    remote.gets.borrow_mut().push_back(Ok(task("TASK_STATE_CANCELED", &[])));
    world.step(&remote);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 1);
    assert_eq!(remote.sent.borrow().len(), 1);
    assert_eq!(world.alerts("remote_cancel"), 0);
}

#[test]
fn a_cancel_that_cannot_be_confirmed_is_said_to_a_person() {
    let world = World::new("cancel-never");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(Err(CallError::Unknown("reset".into())));
    world.step(&remote);
    world.cancel_here();
    world.age_sends();
    remote.lists.borrow_mut().push_back(Ok(json!({ "tasks": [] })));
    world.step(&remote);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 1);
    assert_eq!(world.alerts("remote_cancel_unknown"), 1);
}

#[test]
fn a_directory_offers_nothing_at_another_origin() {
    let at = client::checked_url("https://core.example/agents", false).unwrap();
    let listed = json!({ "agents": [
        { "name": "here", "cardUrl": "https://core.example/agents/here/.well-known/agent-card.json" },
        { "name": "host", "cardUrl": "https://other.example/card.json" },
        { "name": "port", "cardUrl": "https://core.example:8443/card.json" },
        { "name": "plain", "cardUrl": "http://core.example/card.json" },
    ] });
    let names: Vec<Value> = offered(&listed, &at, false).iter().map(|agent| agent["name"].clone()).collect();
    assert_eq!(names, [json!("here")]);
}

#[test]
fn a_refresh_is_stale_after_a_removal_and_the_same_registration_again() {
    let world = World::new("aba");
    world.register_again("https://agent.example");
    let id = super::agent_id("ext");
    let was = world.sql(|tx| super::read(tx, &id)).unwrap();
    assert!(world.sql(|tx| unchanged(tx, &was)));
    world.sql(|tx| tx.execute("UPDATE remote_agents SET status = 'removed', generation = generation + 1", []).map(drop));
    world.register_again("https://agent.example");
    assert!(!world.sql(|tx| unchanged(tx, &was)), "the same values, another registration");
}

#[test]
fn a_refused_cancel_and_a_task_that_is_not_found_are_not_a_confirmed_end() {
    let world = World::new("cancel-404");
    let remote = Fake::default();
    remote.sends.borrow_mut().push_back(answer("TASK_STATE_WORKING"));
    world.step(&remote);
    world.cancel_here();
    let gone = || CallError::Refused { status: 404, reason: "TASK_NOT_FOUND".into() };
    remote.cancels.borrow_mut().push_back(Err(gone()));
    remote.gets.borrow_mut().push_back(Err(gone()));
    world.step(&remote);
    assert_eq!(world.count("SELECT closed FROM remote_tasks"), 1);
    assert_eq!(world.alerts("remote_cancel_refused"), 1);
}
