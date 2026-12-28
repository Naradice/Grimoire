//! Phase 1 completion: Core-only end-to-end tests of
//! task event -> policy decision -> durable action -> executor -> runtime dispatch / escalation.
//!
//! No Obsidian, no provider, no network, no HTTP. The "provider" is `FakeRuntime`, which keeps its
//! own state outside the database exactly as a real provider process would: it survives a Core
//! restart, and it can be asked what it has seen.

use super::decider::PolicyDecider;
use super::dispatch::{self, AgentRuntime, DispatchRequest, Inspection, StartOutcome};
use super::authz::Caller;
use super::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest, StatusReport};
use super::escalation::{self, EscalationItem, EscalationSink, SinkError};
use super::executors::BuiltinExecutor;
use super::manager::{self, A2aError, ApplyStatus, Mechanism, Recovery, Remote, StatusOutcome};
use super::model::{Artifact, Part, TaskState};
use super::outbox::{self, ActionKind, ActionPurpose, ExecError, Executor, NewAction};
use super::policy;
use super::resolver::{self, EndpointKind};
use super::scheduler::{self, Services, Tick};
use super::tests::{
    Db, T0, actions, claim, events, limits, make, message, new_task, register, role, row, run, sql, status, thread,
    timer,
};
use super::waits::{OnDeadline, RegisterWait, WaitKind};
use crate::runs::Runs;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};

// ---- Fakes ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Script {
    /// Nothing started; try later.
    Unavailable,
    /// Nothing started; never.
    Reject,
    /// The call fails and nothing was started.
    LoseCall,
    /// The provider starts and then the call fails: Core cannot tell.
    StartThenLose,
    /// The agent's thread is in a turn.
    Busy,
}

#[derive(Default)]
struct FakeRuntime {
    seen: RefCell<HashMap<String, (DispatchRequest, bool, bool)>>,
    script: RefCell<VecDeque<Script>>,
    blind: Cell<bool>,
    calls: Cell<usize>,
}

impl FakeRuntime {
    fn record(&self, request: &DispatchRequest) -> String {
        let mut seen = self.seen.borrow_mut();
        let n = seen.len();
        seen.entry(request.dispatch_id.clone()).or_insert((request.clone(), false, true));
        format!("proc-{n}")
    }

    fn script(&self, steps: &[Script]) {
        self.script.borrow_mut().extend(steps.iter().copied());
    }

    /// Provider processes that exist: one per distinct dispatch id.
    fn started(&self) -> usize {
        self.seen.borrow().len()
    }

    fn started_for(&self, agent: &str) -> usize {
        self.seen.borrow().values().filter(|(r, _, _)| r.agent_id == agent).count()
    }

    fn reasons(&self, agent: &str) -> Vec<Vec<String>> {
        self.seen
            .borrow()
            .values()
            .filter(|(r, _, _)| r.agent_id == agent)
            .map(|(r, _, _)| {
                r.reasons.iter().filter_map(|x| x["purpose"].as_str().map(str::to_owned)).collect::<Vec<_>>()
            })
            .collect()
    }

    fn finish(&self, dispatch_id: &str, ok: bool) {
        if let Some(entry) = self.seen.borrow_mut().get_mut(dispatch_id) {
            entry.1 = true;
            entry.2 = ok;
        }
    }

    fn forget(&self, dispatch_id: &str) {
        self.seen.borrow_mut().remove(dispatch_id);
    }
}

impl AgentRuntime for FakeRuntime {
    fn start(&self, request: &DispatchRequest) -> StartOutcome {
        self.calls.set(self.calls.get() + 1);
        match self.script.borrow_mut().pop_front() {
            Some(Script::Unavailable) => StartOutcome::Unavailable("no capacity".into()),
            Some(Script::Busy) => StartOutcome::Unavailable(format!("{}thread_busy", dispatch::BUSY)),
            Some(Script::Reject) => StartOutcome::Rejected("agent refused".into()),
            Some(Script::LoseCall) => StartOutcome::Indeterminate("connection reset".into()),
            Some(Script::StartThenLose) => {
                self.record(request);
                StartOutcome::Indeterminate("connection reset after send".into())
            }
            None => StartOutcome::Started { runtime_ref: self.record(request) },
        }
    }

    fn inspect(&self, dispatch_id: &str) -> Inspection {
        if self.blind.get() {
            return Inspection::Unknown;
        }
        match self.seen.borrow().get(dispatch_id) {
            None => Inspection::NotFound,
            Some((_, false, _)) => Inspection::Running { runtime_ref: format!("proc-{dispatch_id}") },
            Some((_, true, ok)) => Inspection::Finished { runtime_ref: format!("proc-{dispatch_id}"), ok: *ok },
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SinkMode {
    Accept,
    Transient,
    Permanent,
}

struct FakeSink {
    mode: Cell<SinkMode>,
    /// Idempotent by id, as the real inbox must be.
    delivered: RefCell<HashMap<String, EscalationItem>>,
    calls: Cell<usize>,
}

impl FakeSink {
    fn new() -> Self {
        Self { mode: Cell::new(SinkMode::Accept), delivered: RefCell::new(HashMap::new()), calls: Cell::new(0) }
    }

    fn reasons(&self) -> Vec<String> {
        let mut all: Vec<String> = self.delivered.borrow().values().map(|i| i.reason.clone()).collect();
        all.sort();
        all
    }
}

impl EscalationSink for FakeSink {
    fn deliver(&self, item: &EscalationItem) -> Result<(), SinkError> {
        self.calls.set(self.calls.get() + 1);
        match self.mode.get() {
            SinkMode::Accept => {
                self.delivered.borrow_mut().insert(item.escalation_id.clone(), item.clone());
                Ok(())
            }
            SinkMode::Transient => Err(SinkError::Transient("inbox unavailable".into())),
            SinkMode::Permanent => Err(SinkError::Permanent("destination refuses".into())),
        }
    }
}

fn tick(runs: &Runs, runtime: &FakeRuntime, sink: &FakeSink, now: i64) -> Tick {
    let services = Services { runtime, sink, decider: &PolicyDecider };
    scheduler::tick(runs, &services, now, &limits()).unwrap()
}

// ---- A world to run in ---------------------------------------------------------------

fn world(runs: &Runs) {
    sql(runs, |tx| {
        tx.execute("INSERT INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        tx.execute(
            "INSERT INTO profiles (id, name, provider_id, updated_at_ms) VALUES ('prof-a', 'A', 'claude', 0), ('prof-b', 'B', 'codex', 0)",
            [],
        )?;
        for (role, profile) in [("pm", "prof-a"), ("developer", "prof-b"), ("qa", "prof-b")] {
            tx.execute(
                "INSERT INTO roles (id, name, default_profile_id, version, updated_at_ms) VALUES (?1, ?1, ?2, 1, 0)",
                [role, profile],
            )?;
        }
        for (agent, role) in [("pm-agent", "pm"), ("dev-agent", "developer"), ("qa-agent", "qa")] {
            tx.execute(
                "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES (?1, ?1, 'p1', ?2, 'active', 0)",
                [agent, role],
            )?;
        }
        Ok(())
    });
}

fn publish(runs: &Runs, role: &str, doc: Value, hash: &str) {
    let result = sql(runs, |tx| Ok(policy::publish(tx, role, &doc, hash, None, T0)));
    assert!(result.is_ok(), "{result:?}");
}

/// A task from pm-agent to dev-agent, created through the decider like any real one.
fn job(runs: &Runs, now: i64) -> String {
    let id = run(runs, now, &PolicyDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some("pm-agent".into());
        new.assignee_agent = Some("dev-agent".into());
        new.message = Some(message("brief", "instruction"));
        manager::create_task(tx, ctx, new)
    })
    .unwrap()
    .task_id;
    id
}

fn set(runs: &Runs, now: i64, id: &str, to: TaskState, reason: Option<&'static str>) -> StatusOutcome {
    run(runs, now, &PolicyDecider, |tx, ctx| {
        manager::apply_status(
            tx,
            ctx,
            ApplyStatus { task_id: id, to, message: None, source: "dev-agent", event_id: None, failure_reason: reason },
        )
    })
    .unwrap()
}

fn say(runs: &Runs, now: i64, id: &str, from: &str, message_id: &str, intent: &str) {
    run(runs, now, &PolicyDecider, |tx, ctx| {
        manager::send_message(tx, ctx, id, message(message_id, intent), from, &Remote::default())
    })
    .unwrap();
}

fn wakes(runs: &Runs, id: &str) -> Vec<outbox::ActionRow> {
    actions(runs, id).into_iter().filter(|a| a.kind == "Wake").collect()
}

fn dispatches(runs: &Runs, id: &str) -> Vec<dispatch::DispatchRow> {
    sql(runs, |tx| dispatch::for_task(tx, id))
}

fn run_actions(runs: &Runs, now: i64) {
    while let Some(claimed) = claim(runs, now, 60_000) {
        sql(runs, |tx| {
            let mut feed = Vec::new();
            outbox::execute_claimed(tx, now, &claimed, &BuiltinExecutor, &mut feed)
        });
    }
}

/// A job whose creation wake has run its action (`created` dispatch) and nothing more.
fn wake_ready(runs: &Runs) -> (String, String) {
    world(runs);
    let id = job(runs, T0);
    run_actions(runs, T0);
    let d = dispatches(runs, &id);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].status, "created");
    (id, d[0].dispatch_id.clone())
}

// ---- P1-01: the Wake path, end to end --------------------------------------------------

#[test]
fn ten_progress_events_wake_nobody_and_one_completion_wakes_the_requester_once() {
    let db = Db::new("e2e-progress");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    assert_eq!((rt.started_for("dev-agent"), rt.started_for("pm-agent")), (1, 0), "the assignee is told of the work");

    set(&runs, T0, &id, TaskState::Working, None);
    for n in 0..10 {
        say(&runs, T0 + n, &id, "dev-agent", &format!("p{n}"), "info");
        run(&runs, T0 + n, &PolicyDecider, |tx, ctx| {
            let chunk = Artifact {
                artifact_id: "log".into(),
                name: None,
                description: None,
                parts: vec![Part::text("tick")],
                metadata: None,
                extensions: Vec::new(),
            };
            manager::add_artifact(tx, ctx, &id, chunk, true, false, "dev-agent", None)
        })
        .unwrap();
    }
    tick(&runs, &rt, &sink, T0 + 100);
    assert_eq!(rt.started_for("pm-agent"), 0, "ten progress events, zero parent wakes");
    assert!(wakes(&runs, &id).iter().all(|a| a.target["agent"] == "dev-agent"));

    assert!(matches!(set(&runs, T0 + 200, &id, TaskState::Completed, None), StatusOutcome::Applied(_)));
    let report = tick(&runs, &rt, &sink, T0 + 300);
    assert_eq!(report.dispatches_started, 1);
    assert_eq!(rt.started_for("pm-agent"), 1, "one completion, one parent wake");
    assert_eq!(rt.reasons("pm-agent"), vec![vec!["completion_notice".to_owned()]]);
    let d = dispatches(&runs, &id);
    let notice = d.iter().find(|x| x.agent_id == "pm-agent").unwrap();
    assert_eq!(notice.status, "started");
    assert_eq!(row(&runs, &id).state, TaskState::Completed, "a wake never changes the task");
}

#[test]
fn a_completion_reported_again_in_every_form_wakes_the_parent_once() {
    let db = Db::new("e2e-dup-complete");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    let report = |event: Option<&str>| {
        run(&runs, T0 + 5, &PolicyDecider, |tx, ctx| {
            manager::apply_status(
                tx,
                ctx,
                ApplyStatus {
                    task_id: &id,
                    to: TaskState::Completed,
                    message: None,
                    source: "dev-agent",
                    event_id: event.map(str::to_owned),
                    failure_reason: None,
                },
            )
        })
        .unwrap()
    };
    assert!(matches!(report(Some("evt-done")), StatusOutcome::Applied(_)));
    assert!(matches!(report(Some("evt-done")), StatusOutcome::Replayed(_)), "the same event");
    assert!(matches!(report(None), StatusOutcome::NoOp(_)), "the same fact under a new event id");
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    assert_eq!(rt.started_for("pm-agent"), 1);
    assert_eq!(wakes(&runs, &id).iter().filter(|a| a.target["agent"] == "pm-agent").count(), 1);
}

#[test]
fn a_question_sent_twice_and_every_overlapping_reason_make_one_wake() {
    let db = Db::new("e2e-dup-question");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    say(&runs, T0, &id, "pm-agent", "q1", "question");
    say(&runs, T0, &id, "pm-agent", "q1", "question");
    let pending = wakes(&runs, &id);
    assert_eq!(pending.len(), 1, "creation, the question and its replay are one wake");
    assert_eq!(events(&runs, &id, "message"), 2, "the replay is not stored again: brief + q1");
    tick(&runs, &rt, &sink, T0 + 10);
    assert_eq!(rt.started_for("dev-agent"), 1);
    assert_eq!(rt.reasons("dev-agent")[0], vec!["assignee_input".to_owned(), "assignee_input".to_owned()]);
}

#[test]
fn overlapping_reasons_for_one_agent_merge_while_pending_and_never_into_a_wake_already_running() {
    let db = Db::new("e2e-aggregate");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    set(&runs, T0, &id, TaskState::Working, None);

    // Three different reasons to wake the same assignee, from three different events.
    say(&runs, T0 + 1, &id, "pm-agent", "q1", "question");
    run(&runs, T0 + 1, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap();
    // turn_ended registered nothing; now a wait that is satisfied by an answer.
    let _ = (register as fn(&Runs, i64, RegisterWait) -> Result<String, A2aError>, WaitKind::Timer);
    let pending: Vec<_> = wakes(&runs, &id).into_iter().filter(|a| a.status == "pending").collect();
    assert_eq!(pending.len(), 1, "one pending wake for one agent on one task");
    let purposes: Vec<String> =
        pending[0].target["reasons"].as_array().unwrap().iter().filter_map(|r| r["purpose"].as_str().map(str::to_owned)).collect();
    assert_eq!(purposes, vec!["assignee_input".to_owned(), "stall_resume".to_owned()]);

    // It runs once with all reasons.
    tick(&runs, &rt, &sink, T0 + 100_000);
    assert_eq!(rt.started_for("dev-agent"), 2);
    assert_eq!(rt.reasons("dev-agent").iter().map(Vec::len).max(), Some(2));

    // The wake is now running: a later event starts a new one, it does not vanish into it.
    say(&runs, T0 + 200_000, &id, "pm-agent", "q2", "question");
    tick(&runs, &rt, &sink, T0 + 300_000);
    assert_eq!(rt.started_for("dev-agent"), 3);

    // And the parent's notice is its own wake: a different agent is a different effect.
    set(&runs, T0 + 400_000, &id, TaskState::Completed, None);
    tick(&runs, &rt, &sink, T0 + 500_000);
    assert_eq!((rt.started_for("dev-agent"), rt.started_for("pm-agent")), (3, 1));
}

// ---- Wakes that wait for a busy agent ---------------------------------------------------

/// A job whose assignee has been started once and is working.
fn working_job(runs: &Runs, rt: &FakeRuntime, sink: &FakeSink) -> String {
    world(runs);
    let id = job(runs, T0);
    tick(runs, rt, sink, T0);
    set(runs, T0, &id, TaskState::Working, None);
    id
}

#[test]
fn what_is_said_while_the_agent_is_busy_joins_the_wake_already_waiting_for_it() {
    let db = Db::new("e2e-busy-merge");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);

    for (n, message_id) in ["q1", "q2", "q3"].into_iter().enumerate() {
        let now = T0 + 10_000 * (n as i64 + 1);
        say(&runs, now, &id, "pm-agent", message_id, "question");
        rt.script(&[Script::Busy]);
        tick(&runs, &rt, &sink, now);
    }
    assert_eq!(dispatches(&runs, &id).len(), 2, "the first turn, and one wake waiting for it to end");

    tick(&runs, &rt, &sink, T0 + 100_000);
    assert_eq!(rt.started_for("dev-agent"), 2, "three messages, one turn");
    assert_eq!(rt.reasons("dev-agent").iter().map(Vec::len).max(), Some(3));
}

#[test]
fn a_wake_never_starts_before_an_older_one_for_the_same_agent() {
    let db = Db::new("e2e-busy-order");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);

    // The older wake is being attempted when the newer one is made, so the two cannot merge.
    say(&runs, T0 + 1, &id, "pm-agent", "q1", "question");
    run_actions(&runs, T0 + 1);
    let older = sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 1)).expect("the older wake");
    say(&runs, T0 + 2, &id, "pm-agent", "q2", "question");
    run_actions(&runs, T0 + 2);
    let busy = StartOutcome::Unavailable(format!("{}thread_busy", dispatch::BUSY));
    assert!(sql(&runs, |tx| dispatch::record_start(tx, T0 + 3, &older, busy)));

    // The newer one is due now, the older one in five seconds.
    assert!(sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 10)).is_none(), "the newer wake waits its turn");
    let next = sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 60_000)).expect("a wake");
    assert_eq!(next.dispatch_id, older.dispatch_id);
}

#[test]
fn a_notice_does_not_join_a_waiting_wake_that_ends_with_the_task() {
    let db = Db::new("e2e-busy-notice");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);

    say(&runs, T0 + 1, &id, "dev-agent", "q1", "question");
    rt.script(&[Script::Busy]);
    tick(&runs, &rt, &sink, T0 + 1);
    set(&runs, T0 + 2, &id, TaskState::Completed, None);
    tick(&runs, &rt, &sink, T0 + 100_000);
    assert_eq!(rt.reasons("pm-agent"), vec![vec!["completion_notice".to_owned()]]);
}

#[test]
fn a_resumed_agent_is_told_what_is_new_first_and_is_not_given_the_task_again() {
    let db = Db::new("e2e-wake-text");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let long_brief = format!("{}END-OF-BRIEF", "brief ".repeat(80));
    let long_news = format!("{}END-OF-NEWS", "news ".repeat(200));
    world(&runs);
    let id = run(&runs, T0, &PolicyDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some("pm-agent".into());
        new.assignee_agent = Some("dev-agent".into());
        let mut brief = message("brief", "instruction");
        brief.parts = vec![Part::text(&long_brief)];
        new.message = Some(brief);
        manager::create_task(tx, ctx, new)
    })
    .unwrap()
    .task_id;
    tick(&runs, &rt, &sink, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    run(&runs, T0 + 1, &PolicyDecider, |tx, ctx| {
        let mut said = message("q1", "question");
        said.parts = vec![Part::text(&long_news)];
        manager::send_message(tx, ctx, &id, said, "pm-agent", &Remote::default())
    })
    .unwrap();
    tick(&runs, &rt, &sink, T0 + 2);

    let first = dispatches(&runs, &id).first().unwrap().dispatch_id.clone();
    ran(&runs, &first, "th-dev", "s1");
    let request = dispatches(&runs, &id).last().unwrap().request();
    let told = |session| sql(&runs, |tx| crate::a2a_service::wake_context(tx, &request, session));
    let resumed = told(Some(("th-dev", "s1")));
    assert!(resumed.contains("END-OF-NEWS"), "a message is not cut at the summary length: {resumed}");
    assert!(!resumed.contains("END-OF-BRIEF"), "{resumed}");
    assert!(resumed.find("Message: ").unwrap() < resumed.find("\nTask (given to you before)").unwrap(), "{resumed}");
    for elsewhere in [None, Some(("th-dev", "s2")), Some(("th-other", "s1"))] {
        let text = told(elsewhere);
        assert!(text.contains("END-OF-BRIEF"), "a session that was not given the task is: {elsewhere:?} {text}");
    }
}

#[test]
fn an_agent_resumed_after_a_silent_turn_is_told_why_and_how_to_end_the_task() {
    let db = Db::new("e2e-stall-text");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    let mut request = dispatches(&runs, &id).last().unwrap().request();
    let told = |request: &_| sql(&runs, |tx| crate::a2a_service::wake_context(tx, request, None));
    const WHY: &str = "Your last turn ended with the task still open";

    let first = told(&request);
    assert!(!first.contains(WHY), "{first}");
    request.reasons = vec![json!({ "purpose": "stall_resume", "event": "evt-x" })];
    let resumed = told(&request);
    assert!(resumed.contains(WHY), "{resumed}");
    for text in [first, resumed] {
        assert!(text.contains("told to stop or stand by, report TASK_STATE_COMPLETED"), "{text}");
    }
}

#[test]
fn a_waiting_task_told_to_stand_by_stays_waiting_until_something_else_is_said() {
    let db = Db::new("stand-by-waiting");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    set(&runs, T0 + 10, &id, TaskState::InputRequired, None);
    tick(&runs, &rt, &sink, T0 + 20);
    let before = wakes(&runs, &id).len();

    say(&runs, T0 + 30, &id, "pm-agent", "stop", "stand_by");
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
    assert_eq!(wakes(&runs, &id).len(), before);

    say(&runs, T0 + 40, &id, "pm-agent", "go", "answer");
    assert_eq!(row(&runs, &id).state, TaskState::Working);
    assert_eq!(wakes(&runs, &id).len(), before + 1);
}

#[test]
fn a_working_task_told_to_stand_by_waits_when_its_turn_ends_and_is_not_resumed() {
    let db = Db::new("stand-by-working");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    let before = wakes(&runs, &id).len();

    // The turn still runs, and may yet report.
    say(&runs, T0 + 10, &id, "pm-agent", "stop", "stand_by");
    assert_eq!(row(&runs, &id).state, TaskState::Working);
    let ended = run(&runs, T0 + 20, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap();
    assert_eq!(ended, Recovery::NotNeeded);
    let task = row(&runs, &id);
    assert_eq!((task.state, task.recovery_total), (TaskState::InputRequired, 0));
    assert_eq!(wakes(&runs, &id).len(), before, "neither the agent nor the requester");
}

#[test]
fn standing_by_drops_the_resume_of_a_stalled_task() {
    let db = Db::new("stand-by-stalled");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    run(&runs, T0 + 10, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap();
    let started = rt.started_for("dev-agent");

    say(&runs, T0 + 20, &id, "pm-agent", "stop", "stand_by");
    assert_eq!(row(&runs, &id).state, TaskState::InputRequired);
    tick(&runs, &rt, &sink, T0 + 10_000_000);
    assert_eq!(rt.started_for("dev-agent"), started);
    assert_eq!(rt.started_for("pm-agent"), 0);
}

#[test]
fn delegating_a_piece_drops_the_resume_of_a_stalled_task() {
    let db = Db::new("delegate-stalled");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    run(&runs, T0 + 10, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap();
    let started = rt.started_for("dev-agent");

    // Its assignee gives a piece away between turns.
    let piece = |requester: &str| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some(requester.into());
        new.assignee_agent = Some("qa-agent".into());
        new.parent_task_id = Some(id.clone());
        new.root_task_id = Some(id.clone());
        run(&runs, T0 + 20, &PolicyDecider, |tx, ctx| manager::create_task(tx, ctx, new)).unwrap()
    };
    let resume = || wakes(&runs, &id).into_iter().find(|a| a.purpose == "stall_resume").unwrap();
    piece("pm-agent");
    assert_eq!(resume().status, "pending", "somebody else's piece is not what it waits for");
    piece("dev-agent");
    assert_eq!((resume().status.as_str(), resume().abandon_reason.as_deref()), ("abandoned", Some("delegated")));
    tick(&runs, &rt, &sink, T0 + 10_000_000);
    assert_eq!(rt.started_for("dev-agent"), started, "it waits for the piece");
}

#[test]
fn a_task_not_yet_started_cannot_stand_by_and_an_assignee_cannot_say_it() {
    let db = Db::new("stand-by-refused");
    let runs = db.open();
    world(&runs);
    let id = job(&runs, T0);
    for source in ["pm-agent", "dev-agent"] {
        let refused = run(&runs, T0, &PolicyDecider, |tx, ctx| {
            manager::send_message(tx, ctx, &id, message("m", "stand_by"), source, &Remote::default())
        });
        assert!(refused.is_err(), "{source}");
    }
}

/// Records that a dispatch ran as a turn of `thread` in the provider session `session`.
fn ran(runs: &Runs, dispatch_id: &str, thread_id: &str, session: &str) {
    thread(runs, thread_id);
    sql(runs, |tx| {
        let run_id = format!("run-{dispatch_id}");
        tx.execute(
            "INSERT INTO runs (id, thread_id, status, session_id) VALUES (?1, ?2, 'completed', ?3)",
            [run_id.as_str(), thread_id, session],
        )?;
        tx.execute(
            "INSERT INTO workflow_operations (operation_id, action, scope, subject_id) VALUES (?1, 'start_run', ?2, ?3)",
            [dispatch_id, thread_id, run_id.as_str()],
        )
    });
}

#[test]
fn an_early_report_is_taken_only_where_the_run_did_start() {
    let start = |runs: &Runs| assert!(runs.mark_run_running("run-early", "synthetic", 1).unwrap());
    let fail = |runs: &Runs| assert!(runs.fail_provider_run("run-early", "launch", "no process").unwrap());
    let cancel = |runs: &Runs| assert!(runs.cancel_run("run-early").is_ok_and(|run| run.status == "cancelled"));
    let restart = |runs: &Runs| assert_eq!(runs.reconcile_orphan_provider_runs().unwrap(), 1);
    type Steps<'a> = Vec<&'a dyn Fn(&Runs)>;
    let cases: [(&str, Steps<'_>, bool); 8] = [
        ("queued", vec![], false),
        ("failed in the queue", vec![&fail], false),
        ("cancelled in the queue", vec![&cancel], false),
        ("orphaned in the queue", vec![&restart], false),
        ("running", vec![&start], true),
        ("started, then failed", vec![&start, &fail], true),
        ("started, then cancelled", vec![&start, &cancel], true),
        ("started, then orphaned", vec![&start, &restart], true),
    ];
    for (n, (what, steps, taken)) in cases.iter().enumerate() {
        for to in [TaskState::Completed, TaskState::InputRequired] {
            let db = Db::new(&format!("early-report-{n}-{}", to.as_str()));
            let runs = db.open();
            world(&runs);
            let id = job(&runs, T0);
            tick(&runs, &FakeRuntime::default(), &FakeSink::new(), T0);
            let dispatch = dispatches(&runs, &id).remove(0).dispatch_id;
            thread(&runs, "th-early");
            sql(&runs, |tx| {
                tx.execute("INSERT INTO runs (id, thread_id, status, provider_id) VALUES ('run-early', 'th-early', 'queued', 'synthetic')", [])?;
                tx.execute(
                    "INSERT INTO workflow_operations (operation_id, action, scope, subject_id) VALUES (?1, 'start_run', 'th-early', 'run-early')",
                    [&dispatch],
                )
            });
            for step in steps {
                step(&runs);
            }
            let report = StatusReport { task_id: id.clone(), to, message: None, event_id: None, failure_reason: None };
            let answer = LocalEndpoint::new(&runs).report_status(&Caller::Agent("dev-agent".into()), report);
            assert_eq!(answer.is_ok(), *taken, "{what}, {to:?}: {:?}", answer.err());
            assert_eq!(row(&runs, &id).state, if *taken { to } else { TaskState::Submitted }, "{what}");
            assert_eq!(events(&runs, &id, "status_update"), if *taken { 2 } else { 0 }, "{what}: to WORKING, then as reported");
        }
    }
}

#[test]
fn a_wake_does_not_join_one_that_is_older_than_a_wake_it_cannot_join() {
    let db = Db::new("e2e-busy-alternate");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    let keep = |dispatch_id: &str, validity: &str| {
        sql(&runs, |tx| {
            tx.execute(
                "UPDATE scheduler_actions SET validity = ?2
                  WHERE action_id = (SELECT action_id FROM wake_dispatches WHERE dispatch_id = ?1)",
                [dispatch_id, validity],
            )
        });
    };
    let speak = |n: i64, message_id: &str| {
        say(&runs, T0 + n, &id, "pm-agent", message_id, "question");
        run_actions(&runs, T0 + n);
        dispatches(&runs, &id).last().unwrap().dispatch_id.clone()
    };

    let a = speak(1, "q1");
    // Made to differ from the next one, then from the one after it: A and C alike, B not.
    keep(&a, "survives_terminal");
    let b = speak(2, "q2");
    assert_ne!(a, b);
    keep(&a, "obsolete_on_terminal");
    keep(&b, "survives_terminal");
    speak(3, "q3");

    assert_eq!(dispatches(&runs, &id).len(), 4, "the first turn, then three wakes in the order said");
}

#[test]
fn an_instruction_sent_again_in_the_same_words_is_delivered() {
    let db = Db::new("e2e-resend");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    // The same words as the brief.
    say(&runs, T0 + 1, &id, "pm-agent", "again", "question");
    tick(&runs, &rt, &sink, T0 + 2);

    let request = dispatches(&runs, &id).last().unwrap().request();
    let text = sql(&runs, |tx| crate::a2a_service::wake_context(tx, &request, None));
    assert!(text.contains("Message: hello"), "{text}");
}

#[test]
fn a_wake_with_very_much_to_say_keeps_the_newest_and_says_what_it_left_out() {
    let db = Db::new("e2e-much-said");
    let runs = db.open();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = working_job(&runs, &rt, &sink);
    for n in 0..6 {
        run(&runs, T0 + 1 + n, &PolicyDecider, |tx, ctx| {
            let mut said = message(&format!("m{n}"), "question");
            said.parts = vec![Part::text(&format!("NEWS-{n} {}", "x".repeat(3_900)))];
            manager::send_message(tx, ctx, &id, said, "pm-agent", &Remote::default())
        })
        .unwrap();
    }
    tick(&runs, &rt, &sink, T0 + 100);

    let request = dispatches(&runs, &id).last().unwrap().request();
    let text = sql(&runs, |tx| crate::a2a_service::wake_context(tx, &request, None));
    assert!(text.contains("NEWS-5") && !text.contains("NEWS-0"), "{text}");
    assert!(text.contains("2 earlier messages are left out"), "{text}");
}

#[test]
fn a_merged_wake_that_includes_a_notice_survives_the_end_of_the_task() {
    let db = Db::new("e2e-merge-validity");
    let runs = db.open();
    world(&runs);
    // A task whose requester and assignee are the same agent: its input wake and its completion
    // notice are for one agent and merge. Ending the task must not take the notice with it.
    let id = run(&runs, T0, &PolicyDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some("dev-agent".into());
        new.assignee_agent = Some("dev-agent".into());
        manager::create_task(tx, ctx, new)
    })
    .unwrap()
    .task_id;
    set(&runs, T0, &id, TaskState::Working, None);
    say(&runs, T0, &id, "pm-agent", "q1", "question");
    set(&runs, T0 + 1, &id, TaskState::Completed, None);
    let live: Vec<_> = wakes(&runs, &id).into_iter().filter(|a| a.status == "pending").collect();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].validity, "survives_terminal");
}

#[test]
fn pending_wakes_survive_a_core_restart_and_start_the_agent_once() {
    let db = Db::new("e2e-restart");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id;
    {
        let runs = db.open();
        world(&runs);
        id = job(&runs, T0);
        set(&runs, T0, &id, TaskState::Working, None);
        say(&runs, T0, &id, "pm-agent", "q1", "question");
        assert_eq!(wakes(&runs, &id).len(), 1);
        // Core stops here: nothing was dispatched.
    }
    let runs = db.open();
    super::recover_at_startup(&runs).unwrap();
    assert_eq!(rt.started(), 0);
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    assert_eq!(rt.started_for("dev-agent"), 1);
    // A second restart changes nothing.
    drop(runs);
    let runs = db.open();
    super::recover_at_startup(&runs).unwrap();
    tick(&runs, &rt, &sink, T0 + 30);
    assert_eq!(rt.started(), 1);
}

#[test]
fn a_satisfied_wait_resumes_the_agent_that_registered_it() {
    let db = Db::new("e2e-wait");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    let mut wait = timer(&id, T0 + 3_600_000, OnDeadline::WakeAssignee);
    wait.kind = WaitKind::MessageFrom;
    wait.target_ref = Some("qa-agent".into());
    register(&runs, T0, wait).unwrap();
    assert_eq!(run(&runs, T0, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap(), Recovery::NotNeeded);
    // Nothing is waking dev-agent while it waits.
    tick(&runs, &rt, &sink, T0 + 500);
    assert_eq!(rt.started_for("dev-agent"), 1);

    say(&runs, T0 + 1_000, &id, "qa-agent", "a1", "answer");
    tick(&runs, &rt, &sink, T0 + 1_100);
    assert_eq!(rt.started_for("dev-agent"), 2);
    assert!(rt.reasons("dev-agent").iter().any(|r| r == &vec!["wait_satisfied".to_owned()]));
    // Satisfied once: the same answer again does nothing more.
    say(&runs, T0 + 2_000, &id, "qa-agent", "a1", "answer");
    tick(&runs, &rt, &sink, T0 + 2_100);
    assert_eq!(rt.started_for("dev-agent"), 2);
}

#[test]
fn a_new_task_wakes_its_assignee_and_a_held_task_waits_until_released() {
    let db = Db::new("e2e-held");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let held = run(&runs, T0, &PolicyDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some("pm-agent".into());
        new.assignee_agent = Some("dev-agent".into());
        new.hold_reason = Some("manual".into());
        manager::create_task(tx, ctx, new)
    })
    .unwrap()
    .task_id;
    tick(&runs, &rt, &sink, T0);
    assert_eq!(rt.started(), 0, "held: nobody is told");
    assert!(matches!(
        run(&runs, T0, &PolicyDecider, |tx, ctx| manager::apply_status(
            tx,
            ctx,
            ApplyStatus { task_id: &held, to: TaskState::Working, message: None, source: "dev-agent", event_id: None, failure_reason: None }
        )),
        Err(A2aError::Held)
    ));
    // Releasing is an action like any other.
    sql(&runs, |tx| {
        let mut release = NewAction::new(ActionKind::StartHeldTask, ActionPurpose::Dependency, &held);
        release.trigger_event_id = "manual-release".into();
        outbox::enqueue(tx, T0, &release)
    });
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    assert_eq!(row(&runs, &held).hold_reason, None);
    assert_eq!(rt.started_for("dev-agent"), 1, "released: now the assignee is told");
    assert!(matches!(set(&runs, T0 + 30, &held, TaskState::Working, None), StatusOutcome::Applied(_)));
}

#[test]
fn a_role_can_route_a_finished_task_onward_once() {
    let db = Db::new("e2e-routing");
    let runs = db.open();
    world(&runs);
    publish(&runs, "developer", json!({ "routing": { "on_complete": { "assigneeAgent": "qa-agent" } } }), "h-route");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    set(&runs, T0 + 1, &id, TaskState::Completed, None);
    set(&runs, T0 + 2, &id, TaskState::Completed, None);
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    let routed: Vec<String> = sql(&runs, |tx| {
        Ok(tx
            .prepare("SELECT task_id FROM tasks WHERE routed_from_task_id = ?1")?
            .query_map([&id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    });
    assert_eq!(routed.len(), 1);
    let next = row(&runs, &routed[0]);
    assert_eq!((next.assignee_agent.as_deref(), next.state), (Some("qa-agent"), TaskState::Submitted));
    assert_eq!(rt.started_for("qa-agent"), 1, "the next stage's agent is woken");
    assert_eq!(rt.started_for("pm-agent"), 0, "the requester hears when the last stage ends");
}

// ---- P1-03: the dispatch boundary ----------------------------------------------------

#[test]
fn a_crash_between_run_creation_and_the_dispatch_attempt_is_safe_to_dispatch_after() {
    let db = Db::new("disp-created");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id;
    {
        let runs = db.open();
        (id, _) = wake_ready(&runs);
    }
    let runs = db.open();
    tick(&runs, &rt, &sink, T0 + 1);
    assert_eq!(rt.started(), 1);
    assert_eq!(dispatches(&runs, &id)[0].status, "started");
}

#[test]
fn a_crash_after_the_attempt_was_recorded_and_before_the_call_is_retried_only_after_the_runtime_says_it_never_saw_it() {
    let db = Db::new("disp-attempted-lost");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id;
    {
        let runs = db.open();
        (id, _) = wake_ready(&runs);
        let attempt = sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 1)).unwrap();
        assert_eq!(attempt.status, "attempted");
        // The process dies before it calls the runtime.
    }
    let runs = db.open();
    // Too soon to say anything: the attempt may still be in flight somewhere.
    tick(&runs, &rt, &sink, T0 + 5_000);
    assert_eq!((dispatches(&runs, &id)[0].status.as_str(), rt.calls.get()), ("attempted", 0));
    // Past the grace period the runtime is asked, and it has never heard of the dispatch.
    tick(&runs, &rt, &sink, T0 + 40_000);
    assert_eq!(dispatches(&runs, &id)[0].status, "created");
    assert_eq!(rt.started(), 0);
    tick(&runs, &rt, &sink, T0 + 50_000);
    assert_eq!((rt.started(), dispatches(&runs, &id)[0].status.as_str()), (1, "started"));
}

#[test]
fn a_crash_after_the_provider_started_and_before_it_was_recorded_adopts_the_run_and_never_starts_another() {
    let db = Db::new("disp-started-unrecorded");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id;
    {
        let runs = db.open();
        (id, _) = wake_ready(&runs);
        let attempt = sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 1)).unwrap();
        assert!(matches!(rt.start(&attempt.request()), StartOutcome::Started { .. }));
        // Core dies before `record_start`.
    }
    let runs = db.open();
    tick(&runs, &rt, &sink, T0 + 40_000);
    tick(&runs, &rt, &sink, T0 + 100_000);
    assert_eq!(rt.started(), 1);
    assert_eq!(rt.calls.get(), 1, "the runtime was never asked to start it again");
    let d = &dispatches(&runs, &id)[0];
    assert_eq!(d.status, "started");

    // Confirmed completion is the last step.
    rt.finish(&d.dispatch_id, true);
    tick(&runs, &rt, &sink, T0 + 200_000);
    let d = &dispatches(&runs, &id)[0];
    assert_eq!((d.status.as_str(), d.outcome.as_deref()), ("completed", Some("ok")));
}

#[test]
fn a_run_the_runtime_confirmed_and_then_lost_is_unknown_never_started_again_and_a_person_is_told() {
    let db = Db::new("disp-lost");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    let dispatch_id = dispatches(&runs, &id)[0].dispatch_id.clone();
    rt.forget(&dispatch_id);
    for n in 1..6 {
        tick(&runs, &rt, &sink, T0 + n * 100_000);
    }
    assert_eq!(dispatches(&runs, &id)[0].status, "unknown");
    assert_eq!(rt.calls.get(), 1, "no second attempt, however long we wait");
    assert_eq!(sink.reasons(), vec!["dispatch_outcome_unknown".to_owned()]);
}

#[test]
fn an_indeterminate_start_is_unknown_not_retried_and_escalated_whether_or_not_the_provider_ran() {
    for (label, script, started) in [("lost", Script::LoseCall, 0), ("sent", Script::StartThenLose, 1)] {
        let db = Db::new(&format!("disp-indeterminate-{label}"));
        let runs = db.open();
        world(&runs);
        let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
        rt.script(&[script]);
        let id = job(&runs, T0);
        for n in 0..8 {
            tick(&runs, &rt, &sink, T0 + n * 500_000);
        }
        assert_eq!(dispatches(&runs, &id)[0].status, "unknown", "{label}");
        assert_eq!((rt.calls.get(), rt.started()), (1, started), "{label}: exactly one call, never another");
        assert_eq!(sink.reasons(), vec!["dispatch_outcome_unknown".to_owned()], "{label}");
    }
}

#[test]
fn a_runtime_that_cannot_answer_gets_the_conservative_reading() {
    let db = Db::new("disp-blind");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id;
    {
        let runs = db.open();
        (id, _) = wake_ready(&runs);
        sql(&runs, |tx| dispatch::begin_attempt(tx, T0 + 1)).unwrap();
    }
    rt.blind.set(true);
    let runs = db.open();
    tick(&runs, &rt, &sink, T0 + 100_000);
    tick(&runs, &rt, &sink, T0 + 200_000);
    assert_eq!(dispatches(&runs, &id)[0].status, "unknown");
    assert_eq!(rt.calls.get(), 0);
    assert_eq!(sink.reasons(), vec!["dispatch_outcome_unknown".to_owned()]);
}

#[test]
fn an_unavailable_runtime_is_retried_with_backoff_and_then_given_up_loudly() {
    let db = Db::new("disp-unavailable");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    rt.script(&[Script::Unavailable, Script::Unavailable]);
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    let d = &dispatches(&runs, &id)[0];
    assert_eq!((d.status.as_str(), d.attempts, d.next_attempt_at_ms), ("created", 1, T0 + outbox::backoff_ms(1)));
    tick(&runs, &rt, &sink, T0 + 500);
    assert_eq!(rt.calls.get(), 1, "backed off");
    tick(&runs, &rt, &sink, T0 + 1_000);
    assert_eq!(dispatches(&runs, &id)[0].attempts, 2);
    tick(&runs, &rt, &sink, T0 + 100_000);
    assert_eq!((rt.started(), dispatches(&runs, &id)[0].status.as_str()), (1, "started"));

    // Never available: gives up after the attempt budget and tells a person.
    let id2 = job(&runs, T0 + 200_000);
    rt.script(&[Script::Unavailable; 5]);
    for n in 0..8 {
        tick(&runs, &rt, &sink, T0 + 1_000_000 + n * 400_000);
    }
    assert_eq!(dispatches(&runs, &id2)[0].status, "failed");
    assert_eq!(sink.reasons(), vec!["dispatch_exhausted".to_owned()]);
}

#[test]
fn a_rejected_dispatch_fails_at_once_and_escalates() {
    let db = Db::new("disp-rejected");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    rt.script(&[Script::Reject]);
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    tick(&runs, &rt, &sink, T0 + 1);
    assert_eq!(dispatches(&runs, &id)[0].status, "failed");
    assert_eq!((rt.calls.get(), sink.reasons()), (1, vec!["dispatch_rejected".to_owned()]));
}

#[test]
fn a_wake_that_stopped_mattering_is_not_dispatched_but_a_notice_that_follows_the_end_is() {
    let db = Db::new("disp-obsolete");
    let runs = db.open();
    let (id, _) = wake_ready(&runs);
    // The requester cancels before the assignee was ever started.
    run(&runs, T0 + 1, &PolicyDecider, |tx, ctx| manager::cancel_task(tx, ctx, &id, "pm-agent")).unwrap();
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    tick(&runs, &rt, &sink, T0 + 10);
    assert_eq!(rt.started(), 0);
    assert_eq!(dispatches(&runs, &id)[0].status, "cancelled");

    // A notice is the other way round: made because the task ended.
    let other = job(&runs, T0 + 20);
    set(&runs, T0 + 20, &other, TaskState::Working, None);
    set(&runs, T0 + 21, &other, TaskState::Completed, None);
    tick(&runs, &rt, &sink, T0 + 30);
    tick(&runs, &rt, &sink, T0 + 40);
    assert_eq!(rt.started_for("pm-agent"), 1);
    assert_eq!(rt.started_for("dev-agent"), 0, "the assignee's creation wake died with its task's end");
}

#[test]
fn a_dispatch_made_under_an_ownership_that_has_since_changed_is_fenced() {
    let db = Db::new("disp-fence");
    let runs = db.open();
    let (id, _) = wake_ready(&runs);
    sql(&runs, |tx| tx.execute("UPDATE tasks SET mechanism_epoch = mechanism_epoch + 1 WHERE task_id = ?1", [&id]));
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    tick(&runs, &rt, &sink, T0 + 10);
    assert_eq!(rt.started(), 0);
    let d = &dispatches(&runs, &id)[0];
    assert_eq!((d.status.as_str(), d.last_error.as_deref()), ("cancelled", Some("fenced")));
}

#[test]
fn an_unregistered_agent_cannot_be_woken_and_the_failure_reaches_a_person() {
    let db = Db::new("disp-ghost");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    sql(&runs, |tx| {
        let mut action = NewAction::new(ActionKind::Wake, ActionPurpose::CompletionNotice, &id);
        action.trigger_event_id = "ghost".into();
        action.target = json!({ "agent": "ghost-agent" });
        outbox::enqueue(tx, T0, &action)
    });
    tick(&runs, &rt, &sink, T0);
    tick(&runs, &rt, &sink, T0 + 1);
    assert_eq!(rt.started_for("ghost-agent"), 0);
    let failed = actions(&runs, &id).into_iter().find(|a| a.status == "failed").unwrap();
    assert!(failed.target["agent"] == "ghost-agent");
    assert_eq!(sink.reasons(), vec!["action_failed".to_owned()]);
}

// ---- P1-02: escalation ---------------------------------------------------------------

#[test]
fn exhausted_stall_recovery_fails_the_task_tells_the_requester_and_a_person() {
    let db = Db::new("esc-stall");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    let mut outcomes = Vec::new();
    for n in 0..3 {
        outcomes.push(run(&runs, T0 + n, &PolicyDecider, |tx, ctx| manager::turn_ended(tx, ctx, &id, &limits())).unwrap());
    }
    assert_eq!(outcomes, vec![Recovery::Resumed, Recovery::Resumed, Recovery::Failed("stalled")]);
    for n in 1..5 {
        tick(&runs, &rt, &sink, T0 + n * 1_000_000);
    }
    assert_eq!(sink.reasons(), vec!["task_failed".to_owned()]);
    let item = sink.delivered.borrow().values().next().cloned().unwrap();
    assert_eq!(item.detail["detail"]["failureReason"], "stalled");
    assert_eq!(rt.reasons("pm-agent"), vec![vec!["failure_notice".to_owned()]]);
}

#[test]
fn exhausted_action_retries_escalate() {
    struct Failing(RefCell<u32>);
    impl Executor for Failing {
        fn apply(&self, _: &rusqlite::Transaction<'_>, _: &outbox::ActionRow, _: i64, _: &mut Vec<crate::events::DurableEvent>) -> Result<outbox::Applied, ExecError> {
            *self.0.borrow_mut() += 1;
            Err(ExecError::Retry("downstream down".into()))
        }
    }
    let db = Db::new("esc-retries");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    run_actions(&runs, T0);
    sql(&runs, |tx| {
        let mut action = NewAction::new(ActionKind::StartHeldTask, ActionPurpose::Dependency, &id);
        action.trigger_event_id = "x".into();
        action.max_attempts = Some(2);
        outbox::enqueue(tx, T0, &action)
    });
    let failing = Failing(RefCell::new(0));
    let mut now = T0;
    for _ in 0..2 {
        let claimed = claim(&runs, now, 60_000).unwrap();
        sql(&runs, |tx| outbox::execute_claimed(tx, now, &claimed, &failing, &mut Vec::new()));
        now += 100_000;
    }
    assert_eq!(*failing.0.borrow(), 2);
    tick(&runs, &rt, &sink, now);
    assert_eq!(sink.reasons(), vec!["action_failed".to_owned()]);
}

#[test]
fn an_expired_wait_that_asks_for_escalation_reaches_a_person() {
    let db = Db::new("esc-wait");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    register(&runs, T0, timer(&id, T0 + 100, OnDeadline::Escalate)).unwrap();
    tick(&runs, &rt, &sink, T0 + 50);
    assert!(sink.reasons().is_empty());
    tick(&runs, &rt, &sink, T0 + 200);
    assert_eq!(sink.reasons(), vec!["wait_expired".to_owned()]);
    tick(&runs, &rt, &sink, T0 + 300);
    assert_eq!(sink.delivered.borrow().len(), 1, "once");
}

#[test]
fn a_task_failure_reaches_a_person_when_nobody_would_hear_of_it_or_the_requester_asked() {
    let db = Db::new("esc-failure");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    // An ordinary failure is the requester's to hear of.
    let ordinary = job(&runs, T0);
    set(&runs, T0, &ordinary, TaskState::Working, None);
    set(&runs, T0 + 1, &ordinary, TaskState::Failed, Some("tool_error"));
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    assert!(sink.reasons().is_empty());
    assert_eq!(rt.started_for("pm-agent"), 1);

    // The requester's role asks for a person on failure.
    publish(&runs, "pm", json!({ "escalation": { "on_failed": "person" } }), "h-esc");
    let asked = job(&runs, T0 + 30);
    set(&runs, T0 + 30, &asked, TaskState::Working, None);
    set(&runs, T0 + 31, &asked, TaskState::Failed, Some("tool_error"));
    tick(&runs, &rt, &sink, T0 + 40);
    tick(&runs, &rt, &sink, T0 + 50);
    assert_eq!(sink.reasons(), vec!["task_failed".to_owned()]);

    // No requester at all: no one else to tell.
    let orphan = run(&runs, T0 + 60, &PolicyDecider, |tx, ctx| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = None;
        new.assignee_agent = Some("dev-agent".into());
        manager::create_task(tx, ctx, new)
    })
    .unwrap()
    .task_id;
    set(&runs, T0 + 60, &orphan, TaskState::Working, None);
    set(&runs, T0 + 61, &orphan, TaskState::Failed, Some("tool_error"));
    tick(&runs, &rt, &sink, T0 + 70);
    tick(&runs, &rt, &sink, T0 + 80);
    assert_eq!(sink.reasons(), vec!["task_failed".to_owned(), "task_failed".to_owned()]);
}

fn failing_escalation(label: &str, mode: SinkMode) -> (Db, Runs, FakeRuntime, FakeSink, String) {
    let db = Db::new(label);
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    sink.mode.set(mode);
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    register(&runs, T0, timer(&id, T0 + 10, OnDeadline::Escalate)).unwrap();
    (db, runs, rt, sink, id)
}

#[test]
fn an_escalation_nobody_accepts_ends_undeliverable_and_never_escalates_itself() {
    for (label, mode) in [("permanent", SinkMode::Permanent), ("transient", SinkMode::Transient)] {
        let (_db, runs, rt, sink, id) = failing_escalation(&format!("esc-undeliverable-{label}"), mode);
        for n in 1..20 {
            tick(&runs, &rt, &sink, T0 + n * 1_000_000);
        }
        let found = sql(&runs, |tx| escalation::for_task(tx, &id));
        assert_eq!(found.len(), 1, "{label}: one escalation, however long it fails");
        assert_eq!(found[0].1, "undeliverable", "{label}");
        let expected_calls = if mode == SinkMode::Permanent { 1 } else { usize::try_from(escalation::MAX_DELIVERY_ATTEMPTS).unwrap() };
        assert_eq!(sink.calls.get(), expected_calls, "{label}");
        let escalate_actions = actions(&runs, &id).into_iter().filter(|a| a.kind == "Escalate").count();
        assert_eq!(escalate_actions, 1, "{label}: failing to deliver creates no further escalation");
    }
}

#[test]
fn a_delivery_interrupted_by_a_crash_is_delivered_again_and_the_sink_sees_one_item() {
    let db = Db::new("esc-crash");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    {
        let runs = db.open();
        world(&runs);
        let id = job(&runs, T0);
        set(&runs, T0, &id, TaskState::Working, None);
        register(&runs, T0, timer(&id, T0 + 10, OnDeadline::Escalate)).unwrap();
        // Do everything but the last step by hand: the sink accepts, Core dies before it records that.
        run(&runs, T0 + 20, &PolicyDecider, |tx, ctx| {
            super::waits::expire_due(tx, ctx, &limits()).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(())
        })
        .unwrap();
        run_actions(&runs, T0 + 20);
        let item = sql(&runs, |tx| escalation::begin_delivery(tx, T0 + 21)).unwrap();
        sink.deliver(&item).unwrap();
    }
    let runs = db.open();
    // Startup recovery on the test's clock: the interrupted delivery is queued again.
    assert_eq!(sql(&runs, |tx| escalation::recover(tx, T0 + 50)), 1);
    tick(&runs, &rt, &sink, T0 + 100);
    assert_eq!(sink.calls.get(), 2, "at least once");
    assert_eq!(sink.delivered.borrow().len(), 1, "and idempotent by id");
    assert_eq!(sql(&runs, |tx| escalation::for_task(tx, &sink.delivered.borrow().values().next().unwrap().task_id))[0].1, "delivered");
}

#[test]
fn an_escalation_to_an_unsupported_destination_fails_once_and_does_not_recurse() {
    let db = Db::new("esc-destination");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    sql(&runs, |tx| {
        let mut action = NewAction::new(ActionKind::Escalate, ActionPurpose::Escalation, &id);
        action.trigger_event_id = "x".into();
        action.target = json!({ "to": "mars", "reason": "test" });
        outbox::enqueue(tx, T0, &action)
    });
    for n in 0..4 {
        tick(&runs, &rt, &sink, T0 + n * 10_000);
    }
    let all: Vec<_> = actions(&runs, &id).into_iter().filter(|a| a.kind == "Escalate").collect();
    assert_eq!((all.len(), all[0].status.as_str()), (1, "failed"));
    assert!(sink.delivered.borrow().is_empty());
}

// ---- P1-04: local agent resolution -------------------------------------------------------

#[test]
fn an_agent_resolves_to_its_role_runtime_and_local_endpoint() {
    let db = Db::new("resolve");
    let runs = db.open();
    world(&runs);
    let endpoint = LocalEndpoint::new(&runs);
    let dev = endpoint.resolve_agent("dev-agent").unwrap().unwrap();
    assert_eq!(dev.endpoint, EndpointKind::Local);
    assert_eq!((dev.role_id.as_deref(), dev.role_version), (Some("developer"), Some(1)));
    assert_eq!(dev.provider_id.as_deref(), Some("codex"), "the role's default profile names the runtime");
    assert_eq!(endpoint.resolve_agent("pm-agent").unwrap().unwrap().provider_id.as_deref(), Some("claude"));
    assert_eq!(endpoint.resolve_agent("nobody").unwrap(), None);
    // An agent's own profile wins over its role's.
    sql(&runs, |tx| tx.execute("UPDATE agents SET profile_id = 'prof-a' WHERE id = 'dev-agent'", []));
    assert_eq!(endpoint.resolve_agent("dev-agent").unwrap().unwrap().provider_id.as_deref(), Some("claude"));
    // The wake carries that runtime.
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    job(&runs, T0);
    tick(&runs, &rt, &sink, T0);
    assert_eq!(rt.seen.borrow().values().next().unwrap().0.provider_id.as_deref(), Some("claude"));
}

#[test]
fn delegation_and_messaging_follow_the_role_policy_and_default_closed() {
    let db = Db::new("permissions");
    let runs = db.open();
    world(&runs);
    let can_delegate = |from: &str, to: &str| sql(&runs, |tx| resolver::can_delegate(tx, from, to));
    assert!(!can_delegate("pm-agent", "developer"), "closed unless a role opens it");
    publish(&runs, "pm", json!({ "delegation": { "allowed_roles": ["developer", "qa"], "denied_roles": ["qa"] } }), "h-d");
    assert!(can_delegate("pm-agent", "developer"));
    assert!(!can_delegate("pm-agent", "qa"), "a deny wins");
    assert!(!can_delegate("dev-agent", "developer"));

    let id = job(&runs, T0);
    let task = row(&runs, &id);
    let can_message = |from: &str, to: &str, task: Option<&manager::TaskRow>| sql(&runs, |tx| resolver::can_message(tx, from, to, task));
    // Default: the other party of the task, nobody else.
    assert!(can_message("dev-agent", "pm-agent", Some(&task)));
    assert!(can_message("pm-agent", "dev-agent", Some(&task)));
    assert!(!can_message("dev-agent", "qa-agent", Some(&task)));
    assert!(!can_message("dev-agent", "pm-agent", None));
    // An allow-list is exclusive; a deny beats it; roles and agent ids both match.
    publish(&runs, "developer", json!({ "communication": { "allowed_targets": ["qa"], "denied_targets": ["pm-agent"] } }), "h-m");
    assert!(can_message("dev-agent", "qa-agent", Some(&task)), "by role");
    assert!(!can_message("dev-agent", "pm-agent", Some(&task)), "the default no longer applies, and it is denied");

    // The endpoint enforces it for a registered sender.
    let endpoint = LocalEndpoint::new(&runs);
    let denied = endpoint.send_message(
        &Caller::agent("dev-agent"),
        SendRequest { task_id: Some(id.clone()), parent_task_id: None, new_task: None, message: message("x1", "info"), remote: Remote::default() },
    );
    assert!(matches!(denied, Err(A2aError::Denied)));
    assert_eq!(events(&runs, &id, "message"), 1, "only the brief");
    let allowed = endpoint.send_message(
        &Caller::agent("pm-agent"),
        SendRequest { task_id: Some(id), parent_task_id: None, new_task: None, message: message("x2", "info"), remote: Remote::default() },
    );
    assert!(allowed.is_ok());
}

#[test]
fn a_roles_recovery_limits_can_lower_the_defaults_and_never_raise_them() {
    let db = Db::new("recovery-limits");
    let runs = db.open();
    world(&runs);
    let limits_of = |agent: &str| sql(&runs, |tx| resolver::recovery_limits_for(tx, Some(agent)));
    assert_eq!(limits_of("dev-agent").max_consecutive, 2);
    publish(&runs, "developer", json!({ "execution": { "max_stall_resumes": 1, "max_recovery_total": 50, "root_budget": 5 } }), "h-l");
    let lowered = limits_of("dev-agent");
    assert_eq!((lowered.max_consecutive, lowered.max_total, lowered.root_budget), (1, 6, Some(5)));
}

// ---- P1-05: what is not supported is refused, not ignored ------------------------------

#[test]
fn policy_features_that_nothing_acts_on_yet_are_rejected_by_name() {
    let db = Db::new("unsupported");
    let runs = db.open();
    world(&runs);
    for (n, (doc, mention)) in [
        (json!({ "synchronization": { "priority_events": ["failed"] } }), "synchronization.priority_events"),
        (json!({ "wake": { "debounce_ms": 600_000 } }), "wake.debounce_ms"),
        (json!({ "execution": { "max_children": 3 } }), "max_children"),
        (json!({ "delegation": { "max_delegation_depth": 1 } }), "max_delegation_depth"),
        (json!({ "human_wait": "forever" }), "human_wait"),
        (json!({ "routing": { "on_complete": "qa-agent" } }), "routing.on_complete"),
        (json!({ "routing": { "fan_in": { "all": true } } }), "routing.fan_in"),
        (json!({ "notification": { "completed": "notify:everyone" } }), "notification.completed"),
        (json!({ "notification": { "progress": "none" } }), "notification.progress"),
    ]
    .into_iter()
    .enumerate()
    {
        let result = sql(&runs, |tx| Ok(policy::publish(tx, "developer", &doc, &format!("h{n}"), None, T0)));
        match result {
            Err(policy::PublishError::Invalid(problems)) => {
                assert!(problems.join(" | ").contains(mention), "{mention}: {problems:?}");
            }
            other => panic!("{mention} was accepted: {other:?}"),
        }
    }
    // Rejected means rejected whole: the role is still at version 1 with no snapshot.
    assert_eq!(sql(&runs, |tx| tx.query_row("SELECT version FROM roles WHERE id = 'developer'", [], |r| r.get::<_, i64>(0))), 1);
    // What is supported goes through.
    publish(
        &runs,
        "developer",
        json!({
            "notification": { "completed": "notify:workflow_owner", "failed": "escalate" },
            "wake": { "question": "wake", "info": "no_wake" },
            "synchronization": { "default": "immediate" },
            "escalation": { "on_failed": "person" },
            "human_wait": "bounded",
            "routing": { "on_complete": { "assigneeAgent": "qa-agent" } },
            "delegation": { "allowed_roles": ["qa"] },
            "communication": { "allowed_targets": ["qa"] },
            "execution": { "max_stall_resumes": 1 }
        }),
        "h-ok",
    );
}

#[test]
fn nothing_makes_a_group_a_dependency_or_a_routed_task_implicitly() {
    let db = Db::new("deferred-boundary");
    let runs = db.open();
    world(&runs);
    // No policy key creates a hold: only an explicit `hold_reason` does, and only a StartHeldTask
    // action releases it. With no role policy, completing a task creates no routed task.
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    set(&runs, T0 + 1, &id, TaskState::Completed, None);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    tick(&runs, &rt, &sink, T0 + 10);
    tick(&runs, &rt, &sink, T0 + 20);
    let count: i64 = sql(&runs, |tx| tx.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get(0)));
    assert_eq!(count, 1);
    assert_eq!(sql(&runs, |tx| tx.query_row("SELECT COUNT(*) FROM tasks WHERE hold_reason IS NOT NULL", [], |r| r.get::<_, i64>(0))), 0);
    // A task made on its own is in no group and waits for no other.
    let rows: i64 = sql(&runs, |tx| {
        tx.query_row("SELECT (SELECT COUNT(*) FROM task_groups) + (SELECT COUNT(*) FROM task_dependencies)", [], |r| r.get(0))
    });
    assert_eq!(rows, 0);
}

#[test]
fn the_a2a_module_starts_nothing_by_itself() {
    // Opening the database and recovering at start executes no action and starts no agent: only a
    // call to `scheduler::tick` does. That is what makes this build inert until Phase 2 drives it.
    let db = Db::new("inert");
    let runs = db.open();
    world(&runs);
    let id = job(&runs, T0);
    drop(runs);
    let runs = db.open();
    super::recover_at_startup(&runs).unwrap();
    assert!(actions(&runs, &id).iter().all(|a| a.status == "pending"));
    assert!(dispatches(&runs, &id).is_empty());
    thread(&runs, "unused");
    let _ = (role as fn(&Runs, &str), status as fn(&Runs, i64, &str, TaskState) -> StatusOutcome, make as fn(&Runs, Mechanism, Option<&str>) -> manager::TaskRow);
}

/// Active-path cost, on this machine, with the fakes (so it measures Core, not a provider).
/// `cargo test --release active_path -- --ignored --nocapture`
#[test]
#[ignore = "timing measurement, not a pass/fail check"]
fn active_path_timing() {
    use std::time::Instant;
    let db = Db::new("timing");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    const TASKS: i64 = 200;
    // What one durable write costs on this disk (an fsync): ingest below is bounded by it, as is every other Core write.
    let started = Instant::now();
    for _ in 0..50 {
        sql(&runs, |tx| crate::events::append(tx, "probe", "t", "r", json!({})).map(|_| ()));
    }
    let commit_ms = started.elapsed().as_secs_f64() * 1000.0 / 50.0;
    let started = Instant::now();
    let mut ids = Vec::new();
    for n in 0..TASKS {
        ids.push(job(&runs, T0 + n));
    }
    let created = started.elapsed();
    let started = Instant::now();
    for (n, id) in ids.iter().enumerate() {
        let now = T0 + i64::try_from(n).unwrap();
        set(&runs, now, id, TaskState::Working, None);
        for m in 0..5 {
            say(&runs, now, id, "dev-agent", &format!("m{n}-{m}"), "info");
        }
        set(&runs, now, id, TaskState::Completed, None);
    }
    let events = started.elapsed();
    let started = Instant::now();
    let mut passes = 0;
    loop {
        let report = tick(&runs, &rt, &sink, T0 + 1_000_000 + passes * 100_000);
        passes += 1;
        if (report.actions_done == 0 && report.dispatches_started == 0) || passes >= 60 {
            break;
        }
    }
    // An idle pass over everything now in the database.
    let idle = Instant::now();
    tick(&runs, &rt, &sink, T0 + 1_000_000 + (passes + 5) * 100_000);
    let idle_ms = idle.elapsed().as_secs_f64() * 1000.0;
    let ticking = started.elapsed();
    let size = std::fs::metadata(&db.path).map(|m| m.len()).unwrap_or(0);
    println!(
        "ACTIVE-PATH commit {commit_ms:.2} ms; idle pass {idle_ms:.1} ms; {TASKS} tasks: create {:.2} ms/task, 7 events {:.2} ms/task ({:.3} ms/event), drain {} wakes in {passes} passes {:.0} ms ({:.2} ms/wake), db {:.1} MiB",
        created.as_secs_f64() * 1000.0 / TASKS as f64,
        events.as_secs_f64() * 1000.0 / TASKS as f64,
        events.as_secs_f64() * 1000.0 / (TASKS * 7) as f64,
        rt.started(),
        ticking.as_secs_f64() * 1000.0,
        ticking.as_secs_f64() * 1000.0 / rt.started().max(1) as f64,
        size as f64 / 1_048_576.0,
    );
    assert_eq!(rt.started_for("pm-agent"), usize::try_from(TASKS).unwrap());
}


// ---- Review 4 (R3-01 .. R3-05) ------------------------------------------------------------

use super::authz::Op;
use super::manager::TaskFilter;
use crate::events::DurableEvent;
use rusqlite::Transaction;

/// R3-05: an effect that appends an event and then fails leaves nothing in the feed.
struct EmitThen(bool);

impl Executor for EmitThen {
    fn apply(
        &self,
        tx: &Transaction<'_>,
        _action: &outbox::ActionRow,
        _now: i64,
        feed: &mut Vec<DurableEvent>,
    ) -> Result<outbox::Applied, ExecError> {
        let event = crate::events::append(tx, "probe", "t", "r", json!({})).map_err(|e| ExecError::Retry(e.to_string()))?;
        feed.push(event);
        if self.0 { Err(ExecError::Retry("boom".into())) } else { Ok(outbox::Applied { result_ref: None }) }
    }
}

#[test]
fn an_event_appended_by_an_effect_that_then_fails_is_not_published() {
    let db = Db::new("r3-05");
    let runs = db.open();
    world(&runs);
    job(&runs, T0);
    let probes = |runs: &Runs| -> i64 {
        sql(runs, |tx| tx.query_row("SELECT COUNT(*) FROM durable_events WHERE event_type = 'probe'", [], |r| r.get(0)))
    };
    let claimed = claim(&runs, T0, 60_000).unwrap();
    let mut feed = Vec::new();
    let finish = sql(&runs, |tx| outbox::execute_claimed(tx, T0, &claimed, &EmitThen(true), &mut feed));
    assert_eq!(finish, outbox::Finish::Retried);
    assert!(feed.is_empty(), "the failed effect's event must not reach subscribers");
    assert_eq!(probes(&runs), 0, "and was rolled back with the effect");

    let claimed = claim(&runs, T0 + 10_000_000, 60_000).unwrap();
    let finish = sql(&runs, |tx| outbox::execute_claimed(tx, T0 + 10_000_000, &claimed, &EmitThen(false), &mut feed));
    assert_eq!(finish, outbox::Finish::Done);
    assert_eq!(feed.len(), 1, "a kept effect's event is published");
    assert_eq!(probes(&runs), 1);
}

/// R3-01: a task keeps the defaults it was bound to; a later policy changes only later tasks.
#[test]
fn a_task_keeps_the_policy_version_it_was_bound_to_and_a_new_task_gets_the_new_one() {
    let db = Db::new("r3-01-bind");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    // Version 1 of pm: nothing special. The first task is bound to it.
    publish(&runs, "pm", json!({ "escalation": { "on_failed": "none" } }), "pm-v1");
    let old = job(&runs, T0);
    // Version 2 asks for a person on failure. The second task is bound to it.
    publish(&runs, "pm", json!({ "escalation": { "on_failed": "person" } }), "pm-v2");
    let new = job(&runs, T0 + 1);
    let bound = |id: &str| -> i64 {
        sql(&runs, |tx| {
            tx.query_row(
                "SELECT role_version FROM task_policy_bindings WHERE task_id = ?1 AND agent_id = 'pm-agent'",
                [id],
                |r| r.get(0),
            )
        })
    };
    assert!(bound(&old) < bound(&new), "each task is bound to the version in force when it was made");

    for id in [&old, &new] {
        set(&runs, T0 + 5, id, TaskState::Working, None);
        set(&runs, T0 + 6, id, TaskState::Failed, Some("tests failed"));
    }
    tick(&runs, &rt, &sink, T0 + 100);
    tick(&runs, &rt, &sink, T0 + 200);
    let escalated = |id: &str| actions(&runs, id).iter().any(|a| a.kind == "Escalate");
    assert!(!escalated(&old), "the task bound to version 1 does not reach a person");
    assert!(escalated(&new), "the task bound to version 2 does");

    // Publishing version 3 (no escalation at all) does not change either existing task.
    publish(&runs, "pm", json!({}), "pm-v3");
    let resolved = |id: &str| {
        sql(&runs, |tx| resolver::policy_for_task(tx, id, Some("pm-agent")))
    };
    assert_eq!(resolved(&old).defaults.get("escalation.on_failed"), Some(&json!("none")));
    assert_eq!(resolved(&new).defaults.get("escalation.on_failed"), Some(&json!("person")));
}

/// R3-01: a tightening applies to a task already running, a loosening does not widen it.
#[test]
fn a_tightened_constraint_applies_to_running_tasks_and_a_loosened_one_does_not() {
    let db = Db::new("r3-01-constraints");
    let runs = db.open();
    world(&runs);
    publish(&runs, "developer", json!({ "communication": { "allowed_targets": ["pm-agent", "qa-agent"] } }), "d-v1");
    let id = job(&runs, T0);
    let task = row(&runs, &id);
    let can = |to: &str| sql(&runs, |tx| resolver::can_message(tx, "dev-agent", to, Some(&task)));
    assert!(can("pm-agent") && can("qa-agent"));
    publish(&runs, "developer", json!({ "communication": { "allowed_targets": ["pm-agent"] } }), "d-v2");
    assert!(can("pm-agent") && !can("qa-agent"), "tightened: takes effect on the running task");
    publish(&runs, "developer", json!({ "communication": { "allowed_targets": ["pm-agent", "qa-agent", "dev-agent"] } }), "d-v3");
    assert!(!can("dev-agent"), "loosened: never wider than what the task was bound to");
    assert!(can("qa-agent"), "and what the task was bound to is available again once the tightening is lifted");
}

/// R3-03: a wake decided under a permission that has since been withdrawn is refused at execution.
#[test]
fn a_wake_caused_by_a_message_that_is_no_longer_permitted_is_refused_when_it_executes() {
    let db = Db::new("r3-03-wake");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    run_actions(&runs, T0);
    tick(&runs, &rt, &sink, T0 + 1); // the assignee's creation wake is dispatched
    set(&runs, T0 + 2, &id, TaskState::Working, None);
    say(&runs, T0 + 3, &id, "dev-agent", "q1", "question");
    assert!(wakes(&runs, &id).iter().any(|a| a.target["agent"] == "pm-agent" && a.status == "pending"));
    // Between the decision and the execution the developer role may no longer talk to the PM.
    publish(&runs, "developer", json!({ "communication": { "denied_targets": ["pm-agent"] } }), "d-deny");
    tick(&runs, &rt, &sink, T0 + 100);
    assert_eq!(rt.started_for("pm-agent"), 0, "the wake did not bypass the new restriction");
    let a = wakes(&runs, &id).into_iter().find(|a| a.target["agent"] == "pm-agent").unwrap();
    assert_ne!(a.status, "pending");
}

/// R3-03: routing to a role the finishing stage may no longer delegate to is refused.
#[test]
fn a_routing_rule_is_checked_against_the_constraints_in_force_when_it_executes() {
    let db = Db::new("r3-03-route");
    let runs = db.open();
    world(&runs);
    publish(&runs, "developer", json!({ "routing": { "on_complete": { "assigneeAgent": "qa-agent" } } }), "d-route");
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let id = job(&runs, T0);
    set(&runs, T0, &id, TaskState::Working, None);
    set(&runs, T0 + 1, &id, TaskState::Completed, None);
    publish(&runs, "developer", json!({ "routing": { "on_complete": { "assigneeAgent": "qa-agent" } }, "delegation": { "denied_roles": ["qa"] } }), "d-route-deny");
    tick(&runs, &rt, &sink, T0 + 10);
    let routed: i64 = sql(&runs, |tx| tx.query_row("SELECT COUNT(*) FROM tasks WHERE routed_from_task_id = ?1", [&id], |r| r.get(0)));
    assert_eq!(routed, 0, "no task was made for a role that is now denied");
}

// ---- R3-04: stale runtime answers never overwrite newer state --------------------------------

fn attempted(runs: &Runs, now: i64) -> dispatch::DispatchRow {
    sql(runs, |tx| dispatch::begin_attempt(tx, now)).unwrap()
}

#[test]
fn a_start_answer_that_arrives_after_the_dispatch_was_retried_changes_nothing() {
    let db = Db::new("r3-04-stale-start");
    let runs = db.open();
    let _ = wake_ready(&runs);
    let first = attempted(&runs, T0 + 1);
    // Another tick saw the attempt hang, asked the runtime, was told it never arrived, and retried.
    sql(&runs, |tx| dispatch::reconcile_one(tx, T0 + 100_000, &first, Inspection::NotFound));
    let second = attempted(&runs, T0 + 1_000_000);
    assert_eq!((second.attempts, first.attempts), (2, 1));
    // The first call's late answer now arrives.
    let applied = sql(&runs, |tx| dispatch::record_start(tx, T0 + 1_000_001, &first, StartOutcome::Started { runtime_ref: "late".into() }));
    assert!(!applied, "an answer to attempt 1 is not an answer to attempt 2");
    let now = &dispatches(&runs, &second.task_id)[0];
    assert_eq!((now.status.as_str(), now.attempts), ("attempted", 2));
    // Attempt 2's own answer applies.
    assert!(sql(&runs, |tx| dispatch::record_start(tx, T0 + 1_000_002, &second, StartOutcome::Started { runtime_ref: "p2".into() })));
}

#[test]
fn a_completion_that_wins_the_race_with_an_inspection_is_not_overwritten() {
    let db = Db::new("r3-04-complete-race");
    let runs = db.open();
    let _ = wake_ready(&runs);
    let started = attempted(&runs, T0 + 1);
    sql(&runs, |tx| dispatch::record_start(tx, T0 + 2, &started, StartOutcome::Started { runtime_ref: "p".into() }));
    // The inspector read the row as `started`; before it applies "lost", the run completes.
    let stale_read = sql(&runs, |tx| dispatch::read(tx, &started.dispatch_id)).unwrap();
    assert!(sql(&runs, |tx| dispatch::record_completion(tx, T0 + 3, &started.dispatch_id, true)));
    let outcome = sql(&runs, |tx| dispatch::reconcile_one(tx, T0 + 4, &stale_read, Inspection::NotFound));
    assert_eq!(outcome, "stale");
    let d = &dispatches(&runs, &started.task_id)[0];
    assert_eq!((d.status.as_str(), d.outcome.as_deref()), ("completed", Some("ok")));
    assert!(actions(&runs, &started.task_id).iter().all(|a| a.kind != "Escalate"), "no false alarm");
}

#[test]
fn a_dispatch_cancelled_between_preparation_and_the_call_is_never_called() {
    let db = Db::new("r3-04-cancel");
    let runs = db.open();
    let (id, _) = wake_ready(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let prepared = attempted(&runs, T0 + 1);
    run(&runs, T0 + 2, &PolicyDecider, |tx, ctx| manager::cancel_task(tx, ctx, &id, "pm-agent")).unwrap();
    let still = sql(&runs, |tx| dispatch::confirm_before_call(tx, T0 + 3, &prepared));
    assert!(still.is_none(), "the task ended and the wake only mattered while it ran");
    assert_eq!(rt.started(), 0);
    assert_eq!(dispatches(&runs, &id)[0].status, "cancelled");
    tick(&runs, &rt, &sink, T0 + 10);
    assert_eq!(rt.started(), 0);
}

#[test]
fn a_dispatch_whose_ownership_moved_between_preparation_and_the_call_is_not_called() {
    let db = Db::new("r3-04-handoff");
    let runs = db.open();
    let (id, _) = wake_ready(&runs);
    let prepared = attempted(&runs, T0 + 1);
    sql(&runs, |tx| tx.execute("UPDATE tasks SET mechanism_epoch = mechanism_epoch + 1 WHERE task_id = ?1", [&id]));
    assert!(sql(&runs, |tx| dispatch::confirm_before_call(tx, T0 + 2, &prepared)).is_none());
    let d = &dispatches(&runs, &id)[0];
    assert_eq!((d.status.as_str(), d.last_error.as_deref()), ("cancelled", Some("fenced")));
}

#[test]
fn repeated_ticks_start_each_dispatch_once_and_keep_the_state_machine_consistent() {
    let db = Db::new("r3-04-ticks");
    let runs = db.open();
    world(&runs);
    let (rt, sink) = (FakeRuntime::default(), FakeSink::new());
    let ids: Vec<String> = (0..5).map(|n| job(&runs, T0 + n)).collect();
    for n in 0..6 {
        tick(&runs, &rt, &sink, T0 + 10 + n);
    }
    assert_eq!(rt.started_for("dev-agent"), 5);
    for id in &ids {
        let d = dispatches(&runs, id);
        assert_eq!(d.len(), 1);
        assert_eq!((d[0].status.as_str(), d[0].attempts), ("started", 1));
    }
    // Inspect-and-complete is idempotent however often it runs.
    for d in ids.iter().flat_map(|id| dispatches(&runs, id)) {
        rt.finish(&d.dispatch_id, true);
    }
    for n in 0..3 {
        tick(&runs, &rt, &sink, T0 + 1_000_000 + n);
    }
    for id in &ids {
        assert_eq!(dispatches(&runs, id)[0].status, "completed");
    }
    assert_eq!(rt.started_for("dev-agent"), 5);
}

// ---- R3-02: who may do what --------------------------------------------------------------

#[test]
fn every_endpoint_operation_checks_the_caller() {
    let db = Db::new("r3-02");
    let runs = db.open();
    world(&runs);
    let id = job(&runs, T0);
    let endpoint = LocalEndpoint::new(&runs);
    let (pm, dev, qa, ghost) = (Caller::agent("pm-agent"), Caller::agent("dev-agent"), Caller::agent("qa-agent"), Caller::agent("nobody"));
    let msg = |text: &str| SendRequest { task_id: Some(id.clone()), parent_task_id: None, new_task: None, message: message(text, "info"), remote: Remote::default() };
    let report = |to: TaskState| super::endpoint::StatusReport { task_id: id.clone(), to, message: None, event_id: None, failure_reason: None };

    // An unregistered identity is refused everywhere, and a registered stranger to the task too.
    assert!(matches!(endpoint.send_message(&ghost, msg("g")), Err(A2aError::Denied)));
    assert!(matches!(endpoint.get_task(&ghost, &id, None), Err(A2aError::Denied)));
    assert!(matches!(endpoint.list_tasks(&ghost, TaskFilter::default()), Err(A2aError::Denied)));
    assert!(matches!(endpoint.send_message(&qa, msg("s")), Err(A2aError::Denied)));
    assert!(matches!(endpoint.get_task(&qa, &id, None), Err(A2aError::Denied)));
    assert!(endpoint.list_tasks(&qa, TaskFilter::default()).unwrap().tasks.is_empty(), "a list shows only what the caller may read");
    assert_eq!(endpoint.list_tasks(&pm, TaskFilter::default()).unwrap().tasks.len(), 1);
    assert!(matches!(endpoint.cancel_task(&qa, &id), Err(A2aError::Denied)));
    assert!(matches!(endpoint.reassign_task(&qa, &id, None, Some("qa-agent")), Err(A2aError::Denied)));
    assert!(matches!(endpoint.report_status(&qa, report(TaskState::Working)), Err(A2aError::Denied)));
    assert!(matches!(endpoint.subscribe(&dev), Err(A2aError::Denied)));
    assert!(endpoint.subscribe(&Caller::System).is_ok());

    // Only the assignee reports status; only the requester cancels.
    assert!(matches!(endpoint.report_status(&pm, report(TaskState::Working)), Err(A2aError::Denied)));
    assert!(endpoint.report_status(&dev, report(TaskState::Working)).is_ok());
    assert!(matches!(endpoint.cancel_task(&dev, &id), Err(A2aError::Denied)));
    // A party may message the other party.
    assert!(endpoint.send_message(&dev, msg("ok")).is_ok());

    // An agent creates tasks only as itself, and only for a role it may delegate to (closed by default).
    let create = |as_agent: &str, to: &str| {
        let mut new = new_task(Mechanism::Managed, None);
        new.requester_agent = Some(as_agent.into());
        new.assignee_agent = Some(to.into());
        SendRequest { task_id: None, parent_task_id: None, new_task: Some(new), message: message("n", "instruction"), remote: Remote::default() }
    };
    assert!(matches!(endpoint.send_message(&pm, create("pm-agent", "dev-agent")), Err(A2aError::Denied)), "delegation is closed by default");
    publish(&runs, "pm", json!({ "delegation": { "allowed_roles": ["developer"] } }), "pm-d");
    assert!(endpoint.send_message(&pm, create("pm-agent", "dev-agent")).is_ok());
    assert!(matches!(endpoint.send_message(&pm, create("pm-agent", "qa-agent")), Err(A2aError::Denied)));
    assert!(matches!(endpoint.send_message(&pm, create("dev-agent", "dev-agent")), Err(A2aError::Denied)), "not as someone else");
    assert!(matches!(endpoint.reassign_task(&pm, &id, None, Some("qa-agent")), Err(A2aError::Denied)));
    let _ = Op::Read;
}
