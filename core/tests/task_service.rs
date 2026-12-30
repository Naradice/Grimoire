//! P1a: the Task service's holds, wakes and tool proxy against the real Core binary, the synthetic
//! ACP provider and a fake Task service (`docs/task-service.md`).
//! Windows only, like the other tests that start provider processes.
#![cfg(windows)]
#![allow(dead_code)]

use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Long enough for several scheduler passes: what has not happened by now is not going to.
const QUIET: Duration = Duration::from_secs(5);

struct Core {
    child: Child,
    address: SocketAddr,
}

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Fixture {
    root: PathBuf,
    db: PathBuf,
    /// Set on the Core started next, after everything else.
    env: Vec<(&'static str, String)>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("grimoire-core-wait-{label}-{}-{stamp}", std::process::id()));
        let dir = root.join("Grimoire-next-dev").join("db");
        fs::create_dir_all(&dir).unwrap();
        Self { db: dir.join("core.sqlite"), root, env: Vec::new() }
    }

    fn start(&self) -> Core {
        self.start_with_inbox(None)
    }

    fn start_with_inbox(&self, inbox: Option<SocketAddr>) -> Core {
        self.start_with(inbox, None)
    }

    fn start_with(&self, inbox: Option<SocketAddr>, tool_server: Option<(&PathBuf, &PathBuf)>) -> Core {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grimoire-core"));
        command
            .arg("127.0.0.1:0")
            .env("LOCALAPPDATA", &self.root)
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &self.db)
            .env_remove("GRIMOIRE_CORE_A2A")
            .env_remove("GRIMOIRE_CORE_WORK_DIR")
            .env_remove("GRIMOIRE_CORE_ENABLE_AGY_ACP")
            .env_remove("GRIMOIRE_CORE_WORDSTATION_URL")
            .env_remove("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE")
            .env_remove("GRIMOIRE_CORE_TEST_PLACE_RUNS")
            .env_remove("GRIMOIRE_CORE_TEST_AS_RELEASE")
            .env_remove("GRIMOIRE_CORE_TEST_PAUSE")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(inbox) = inbox {
            let token = self.root.join("inbox-token");
            fs::write(&token, "inbox-test-token").unwrap();
            command
                .env("GRIMOIRE_CORE_WORDSTATION_URL", format!("http://{inbox}"))
                .env("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE", token);
        }
        for name in ["GRIMOIRE_CORE_TOOLS_NODE", "GRIMOIRE_CORE_TOOLS_SCRIPT", "GRIMOIRE_CORE_TOOLS_CONNECTION_FILE"] {
            command.env_remove(name);
        }
        if let Some((node, script)) = tool_server {
            command
                .env("GRIMOIRE_CORE_TOOLS_NODE", node)
                .env("GRIMOIRE_CORE_TOOLS_SCRIPT", script)
                .env("GRIMOIRE_CORE_TOOLS_CONNECTION_FILE", self.root.join("core-connection.json"));
        }
        command.envs(self.env.iter().map(|(name, value)| (*name, value)));
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        Core { address: line.trim().parse().unwrap(), child }
    }

    fn sql<T>(&self, query: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> T {
        let db = Connection::open(&self.db).unwrap();
        db.busy_timeout(TIMEOUT).unwrap();
        query(&db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.sql(|db| db.query_row(sql, [], |r| r.get(0)))
    }

    fn runs_of(&self, agent: &str) -> i64 {
        self.count(&format!("SELECT COUNT(*) FROM runs WHERE agent_id = '{agent}'"))
    }

    /// The key of a thread's tools, giving the thread one if the plugin never described it.
    /// The thread the agent last ran on.
    fn serving(&self, agent: &str) -> String {
        self.sql(|db| db.query_row("SELECT thread_id FROM runs WHERE agent_id = ?1 ORDER BY rowid DESC LIMIT 1", [agent], |r| r.get(0)))
    }

    fn key_of(&self, thread: &str) -> String {
        let key = format!("{:0>64}", thread.bytes().map(|b| format!("{b:02x}")).collect::<String>());
        let key = key[key.len() - 64..].to_owned();
        self.sql(|db| {
            db.execute(
                "INSERT OR IGNORE INTO grimoire_tool_threads (thread_id, key, context, registered_at) VALUES (?1, ?2, ?3, CAST(unixepoch() AS INTEGER) * 1000)",
                [thread, &key, r#"{"tools":["get_task"],"origin":{"conversationId":"x","providerId":"x","threadTitle":"x"},"openItems":[],"openInVault":0}"#],
            )?;
            db.query_row("SELECT key FROM grimoire_tool_threads WHERE thread_id = ?1", [thread], |r| r.get(0))
        })
    }
}

fn http(address: SocketAddr, method: &str, path: &str, bearer: &str, body: Option<Value>) -> (u16, Value) {
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {bearer}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn operator(core: &Core, method: &str, path: &str, body: Value) -> Value {
    let (status, answer) = http(core.address, method, path, TOKEN, (!body.is_null()).then_some(body));
    assert!((200..300).contains(&status), "{method} {path}: {status} {answer}");
    answer
}

fn tool(core: &Core, key: &str, path: &str, body: Value) -> (u16, Value) {
    http(core.address, "POST", &format!("/tools/tasks/{path}"), key, Some(body))
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A project, a synthetic provider profile, the roles pm / developer / qa with one agent each, and
/// a pm that may delegate to developers only.
fn world(core: &Core) {
    operator(core, "PUT", "/a2a/settings", json!({ "enabled": true }));
    operator(core, "POST", "/projects", json!({ "id": "p1", "name": "P" }));
    operator(core, "POST", "/profiles", json!({ "id": "prof", "name": "Synthetic", "providerId": "acp-synthetic", "permissionMode": "read_only" }));
    for (role, agent) in [("pm", "pm-a"), ("developer", "dev-a"), ("qa", "qa-a")] {
        operator(core, "POST", "/roles", json!({ "id": role, "name": role, "defaultProfileId": "prof" }));
        operator(core, "POST", "/agents", json!({ "id": agent, "name": agent, "projectId": "p1", "roleId": role, "status": "active" }));
    }
    operator(core, "PUT", "/a2a/roles/pm/policy", json!({ "document": { "delegation": { "allowed_roles": ["developer"] } }, "sourceHash": "pm-1" }));
}

fn thread(core: &Core, agent: &str) -> String {
    operator(core, "POST", "/threads", json!({ "projectId": "p1", "agentId": agent }))["id"].as_str().unwrap().to_owned()
}

fn state_of(core: &Core, task: &str) -> String {
    operator(core, "GET", &format!("/a2a/tasks/{task}"), Value::Null)["task"]["status"]["state"].as_str().unwrap().to_owned()
}

/// pm delegates to dev through the pm thread's tool; dev's run is held open so it can report.
fn delegated(fixture: &Fixture, core: &Core, operation: &str, brief: &str) -> (String, String, String) {
    let pm_thread = thread(core, "pm-a");
    let pm_key = fixture.key_of(&pm_thread);
    let (status, answer) = tool(core, &pm_key, "delegate", json!({ "operationId": operation, "assigneeAgent": "dev-a", "text": brief }));
    assert_eq!(status, 200, "{answer}");
    let task = answer["task"]["id"].as_str().unwrap().to_owned();
    (task, pm_thread, pm_key)
}

fn spawn(core: &Core, parent: &str, operation: &str, child: &str, text: &str) -> Value {
    operator(core, "POST", "/a2a/spawn", json!({
        "operationId": operation, "parentThreadId": parent, "childThreadId": child,
        "childRoleId": "developer", "childName": "Developer", "text": text,
        "execution": { "providerId": "acp-synthetic", "permissionMode": "read_only" }
    }))
}

fn limited(core: &Core) -> String {
    world(core);
    operator(core, "PUT", "/a2a/roles/pm/policy", json!({ "document": {
        "delegation": { "allowed_roles": [{ "role": "developer", "max": 1 }] },
        "execution": { "spawn_budget": 2 }
    }, "sourceHash": "pm-2" }));
    thread(core, "pm-a")
}

const CORE_TOKEN_OF_SERVICE: &str = "service-core-token";
const TOOL_TOKEN: &str = "service-tool-token";

fn configure(fixture: &Fixture, url: &str) {
    let config = json!({ "url": url, "toolToken": TOOL_TOKEN, "coreToken": CORE_TOKEN_OF_SERVICE });
    fs::write(fixture.db.parent().unwrap().join("task-service.json"), config.to_string()).unwrap();
}

/// A Core with the service set up (at an address nothing listens on) and the world of roles.
fn started(label: &str) -> (Fixture, Core) {
    let fixture = Fixture::new(label);
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();
    world(&core);
    (fixture, core)
}

/// As the service calls Core.
fn service(core: &Core, method: &str, path: &str, body: Value) -> (u16, Value) {
    http(core.address, method, path, CORE_TOKEN_OF_SERVICE, (!body.is_null()).then_some(body))
}

fn done(core: &Core, method: &str, path: &str, body: Value) -> Value {
    let (status, answer) = service(core, method, path, body);
    assert!((200..300).contains(&status), "{method} {path}: {status} {answer}");
    answer
}

fn wake(core: &Core, thread: &str, key: &str, text: &str) -> Value {
    done(core, "POST", &format!("/a2a/threads/{thread}/wakes"), json!({ "idempotencyKey": key, "text": text }))
}

fn wake_of(core: &Core, thread: &str, key: &str) -> Value {
    done(core, "GET", &format!("/a2a/threads/{thread}/wakes/{key}"), Value::Null)
}

fn wait_for_wake(core: &Core, thread: &str, key: &str, state: &str) {
    wait_for(&format!("the wake {key} to be {state}"), || wake_of(core, thread, key)["state"] == state);
}

fn invalidate(core: &Core, thread: &str, key: &str) -> Value {
    done(core, "POST", &format!("/a2a/threads/{thread}/wakes/{key}/invalidate"), json!({}))
}

fn hold(core: &Core, thread: &str, wait: &str) -> Value {
    done(core, "PUT", &format!("/a2a/threads/{thread}/holds/{wait}"), Value::Null)
}

fn release(core: &Core, thread: &str, wait: &str, body: Value) -> (u16, Value) {
    service(core, "POST", &format!("/a2a/threads/{thread}/holds/{wait}/release"), body)
}

/// A thread that has had one turn, so it has settings and a provider session.
fn talked(fixture: &Fixture, core: &Core, agent: &str) -> String {
    let thread = thread(core, agent);
    assert_eq!(turn(core, &thread, &format!("first-{thread}"), "hello", json!({})).0, 201);
    wait_for("the first turn", || runs_in(fixture, &thread, "completed") == 1);
    thread
}

fn turn(core: &Core, thread: &str, operation: &str, prompt: &str, extra: Value) -> (u16, Value) {
    let mut body = json!({ "operationId": operation, "providerId": "acp-synthetic", "prompt": prompt, "permissionMode": "read_only" });
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        body[key] = value;
    }
    http(core.address, "POST", &format!("/threads/{thread}/runs"), TOKEN, Some(body))
}

fn runs_in(fixture: &Fixture, thread: &str, status: &str) -> i64 {
    fixture.count(&format!("SELECT COUNT(*) FROM runs WHERE thread_id = '{thread}' AND status = '{status}'"))
}

fn all_runs(fixture: &Fixture, thread: &str) -> i64 {
    fixture.count(&format!("SELECT COUNT(*) FROM runs WHERE thread_id = '{thread}'"))
}

fn stop_live_run(fixture: &Fixture, core: &Core, thread: &str) {
    let run: String = fixture.sql(|db| db.query_row(
        "SELECT id FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running')", [thread], |r| r.get(0)));
    operator(core, "POST", &format!("/runs/{run}/cancel"), json!({}));
}

/// The developer at work on a task of the PM's, its turn held open: (task, pm thread, dev thread).
fn developing(fixture: &Fixture, core: &Core) -> (String, String, String) {
    let (task, pm_thread, _) = delegated(fixture, core, "op-1", &format!("build {} [slow-cancel]", "carefully ".repeat(20)));
    wait_for("the developer to be working", || state_of(core, &task) == "TASK_STATE_WORKING");
    wait_for("the developer's turn", || fixture.count("SELECT COUNT(*) FROM runs WHERE agent_id = 'dev-a' AND status = 'running'") == 1);
    let dev_thread = fixture.serving("dev-a");
    (task, pm_thread, dev_thread)
}

fn stall_resumes(fixture: &Fixture) -> i64 {
    fixture.count("SELECT COUNT(*) FROM scheduler_actions WHERE purpose = 'stall_resume' AND status != 'abandoned'")
}

#[test]
fn the_service_credential_opens_its_routes_and_nothing_else() {
    let fixture = Fixture::new("credential");
    let core = fixture.start();
    world(&core);
    let loose = thread(&core, "dev-a");
    // Off: the routes are not there, whoever asks.
    assert_eq!(service(&core, "GET", "/a2a/holds", Value::Null).0, 404);
    assert_eq!(http(core.address, "GET", "/a2a/holds", TOKEN, None).0, 404);
    drop(core);
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();

    assert_eq!(service(&core, "GET", "/a2a/holds", Value::Null), (200, json!({ "holds": [] })));
    let key = fixture.key_of(&loose);
    for other in [TOKEN, &key, TOOL_TOKEN] {
        assert_eq!(http(core.address, "GET", "/a2a/holds", other, None).0, 401);
    }
    for (method, path) in [
        ("GET", "/a2a/tasks"), ("GET", "/a2a/status"), ("GET", "/snapshot"), ("GET", "/version"),
        ("POST", "/admin/shutdown"), ("GET", "/a2a/notices"),
    ] {
        assert_eq!(service(&core, method, path, Value::Null).0, 401, "{path}");
    }
    let retired = format!("/a2a/threads/{loose}/retired");
    assert_eq!(service(&core, "PUT", &retired, json!({ "reason": "deleted" })).0, 401);
    assert_eq!(service(&core, "POST", "/threads", json!({})).0, 401);
    assert_eq!(service(&core, "POST", "/tools/tasks/list", json!({})).0, 401);
    assert_eq!(service(&core, "GET", "/tools/service/tools", Value::Null).0, 401);
    assert_eq!(http(core.address, "GET", "/tools/service/tools", TOKEN, None).0, 401);
}

#[test]
fn a_held_task_survives_the_end_of_its_turn_however_it_ends() {
    let fixture = Fixture::new("held-end");
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();
    let pm_thread = limited(&core);
    // A started thread's task ends with its turn's last words, or fails with it, unless held.
    for (n, brief) in ["[pause] answered", "[pause] [crash-midstream] broke"].into_iter().enumerate() {
        let child = format!("chat-conversation-c{n}");
        let task = spawn(&core, &pm_thread, &format!("s{n}"), &child, brief)["taskId"].as_str().unwrap().to_owned();
        wait_for("the child to be working", || state_of(&core, &task) == "TASK_STATE_WORKING");
        assert_eq!(hold(&core, &child, &format!("w{n}")), json!({ "waitId": format!("w{n}"), "threadId": child, "a2aTaskId": task }));
        assert_eq!(hold(&core, &child, &format!("w{n}"))["a2aTaskId"], task.as_str(), "placing it again changes nothing");
        assert_eq!(state_of(&core, &task), "TASK_STATE_INPUT_REQUIRED");
        wait_for("the turn to end", || runs_in(&fixture, &child, "completed") + runs_in(&fixture, &child, "failed") == 1);
        std::thread::sleep(QUIET);
        assert_eq!(state_of(&core, &task), "TASK_STATE_INPUT_REQUIRED", "{brief}");
        assert_eq!(all_runs(&fixture, &child), 1);
    }
    assert_eq!(fixture.runs_of("pm-a"), 0, "the requester is not told that input is wanted");
    assert_eq!(stall_resumes(&fixture), 0);
    let holds = done(&core, "GET", "/a2a/holds", Value::Null)["holds"].as_array().unwrap().clone();
    assert_eq!(holds.len(), 2);
    assert!(holds[0]["createdAt"].as_str().unwrap().ends_with('Z'), "{holds:?}");
}

#[test]
fn a_report_refused_because_the_task_is_held_says_to_end_the_turn() {
    let (fixture, core) = started("held-report");
    let (task, _, dev_thread) = developing(&fixture, &core);
    hold(&core, &dev_thread, "w1");
    let key = fixture.key_of(&dev_thread);
    for state in ["TASK_STATE_WORKING", "TASK_STATE_INPUT_REQUIRED", "TASK_STATE_COMPLETED"] {
        let report = json!({ "operationId": state, "taskId": task, "state": state, "text": "registered" });
        let (status, answer) = tool(&core, &key, "report", report);
        assert_eq!(status, 400, "{state}: {answer}");
        assert!(answer["error"].as_str().unwrap().contains("end your turn"), "{state}: {answer}");
    }
    assert_eq!(state_of(&core, &task), "TASK_STATE_INPUT_REQUIRED");
    stop_live_run(&fixture, &core, &dev_thread);
}

#[test]
fn a_report_refused_for_another_reason_keeps_its_wording() {
    let (fixture, core) = started("unheld-report");
    let (task, _, dev_thread) = developing(&fixture, &core);
    let key = fixture.key_of(&dev_thread);
    let report = |operation: &str| {
        let body = json!({ "operationId": operation, "taskId": task, "state": "TASK_STATE_INPUT_REQUIRED", "text": "which?" });
        tool(&core, &key, "report", body)
    };
    assert_eq!(report("first").0, 200);
    assert_eq!(report("again"), (400, json!({ "error": "transition not allowed" })));
    stop_live_run(&fixture, &core, &dev_thread);
}

#[test]
fn a_release_stores_everything_or_nothing_and_repeating_it_is_harmless() {
    let (fixture, core) = started("release");
    let (task, pm_thread, dev_thread) = developing(&fixture, &core);
    hold(&core, &dev_thread, "w1");
    stop_live_run(&fixture, &core, &dev_thread);
    let held = || {
        assert_eq!(state_of(&core, &task), "TASK_STATE_INPUT_REQUIRED");
        assert_eq!(done(&core, "GET", "/a2a/holds", Value::Null)["holds"].as_array().unwrap().len(), 1);
        assert_eq!(fixture.count("SELECT COUNT(*) FROM thread_wakes WHERE key != 'taken'"), 0);
    };
    let one = |thread: &str, key: &str| json!({ "threadId": thread, "idempotencyKey": key, "text": "approved" });

    // A wake that cannot be stored: nothing happens.
    let paused = json!({ "paused": true });
    operator(&core, "PUT", "/a2a/pause", paused);
    wake(&core, &pm_thread, "taken", "something else");
    let (status, answer) = release(&core, &dev_thread, "w1", json!({ "action": "complete", "wakes": [one(&pm_thread, "a"), one(&pm_thread, "taken")] }));
    assert_eq!((status, answer["error"]["code"].as_str()), (409, Some("idempotency_conflict")), "{answer}");
    held();

    let body = json!({ "action": "complete", "completionText": "approved: https://example.test/1", "wakes": [one(&pm_thread, "a")] });
    let (status, first) = release(&core, &dev_thread, "w1", body.clone());
    assert_eq!(status, 200, "{first}");
    assert_eq!(state_of(&core, &task), "TASK_STATE_COMPLETED");
    assert_eq!(wake_of(&core, &pm_thread, "a")["state"], "registered");
    // The reply was lost: asked again, the same answer and nothing more, also with fewer wakes.
    assert_eq!(release(&core, &dev_thread, "w1", body.clone()), (200, first.clone()));
    assert_eq!(release(&core, &dev_thread, "w1", json!({ "action": "complete", "wakes": [] })), (200, first));
    assert_eq!(fixture.count("SELECT COUNT(*) FROM thread_wakes"), 2);
    let said: String = fixture.sql(|db| db.query_row("SELECT status_message_json FROM tasks WHERE task_id = ?1", [&task], |r| r.get(0)));
    assert!(said.contains("approved: https://example.test/1") && said.contains("grimoire.writtenBy"), "{said}");
    operator(&core, "PUT", "/a2a/pause", json!({ "paused": false }));
    wait_for_wake(&core, &pm_thread, "a", "completed");
    wait_for("the completion notice", || {
        fixture.count(&format!("SELECT COUNT(*) FROM runs WHERE thread_id = '{pm_thread}' AND output_text LIKE '%completion_notice%'")) == 1
    });

    // Never placed as far as Core knows: released, and a late `PUT` holds nothing.
    assert_eq!(release(&core, &dev_thread, "lost", json!({ "action": "resume" })).0, 200);
    let (status, late) = service(&core, "PUT", &format!("/a2a/threads/{dev_thread}/holds/lost"), Value::Null);
    assert_eq!((status, late["error"]["code"].as_str()), (409, Some("hold_released")));
}

#[test]
fn a_resumed_task_waits_for_its_notice_and_the_woken_turn_is_a_turn_of_it() {
    let (fixture, core) = started("resumed");
    let (task, _, dev_thread) = developing(&fixture, &core);
    hold(&core, &dev_thread, "w1");
    // Released while the turn that registered the wait is still running.
    let body = json!({ "action": "resume", "wakes": [{ "threadId": dev_thread, "idempotencyKey": "k", "text": "[pause] changes requested" }] });
    assert_eq!(release(&core, &dev_thread, "w1", body).0, 200);
    assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING");
    assert_eq!(wake_of(&core, &dev_thread, "k")["state"], "registered", "not while the thread runs");
    stop_live_run(&fixture, &core, &dev_thread);
    wait_for_wake(&core, &dev_thread, "k", "running");
    assert_eq!(stall_resumes(&fixture), 0, "the notice is what resumes it");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM a2a_resumed"), 1);
    wait_for_wake(&core, &dev_thread, "k", "completed");
    wait_for("the woken turn to end as a turn of the task", || stall_resumes(&fixture) == 1);
    assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING");
    let output: String = fixture.sql(|db| db.query_row("SELECT output_text FROM runs WHERE output_text IS NOT NULL ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)));
    assert!(output.contains("changes requested"), "{output}");
}

#[test]
fn a_wake_waits_for_a_busy_thread_without_using_attempts() {
    let (fixture, core) = started("busy");
    let dev_thread = talked(&fixture, &core, "dev-a");
    assert_eq!(turn(&core, &dev_thread, "u2", "[slow-cancel] the person is talking", json!({})).0, 201);
    let registered = wake(&core, &dev_thread, "k", "review arrived");
    assert_eq!(wake(&core, &dev_thread, "k", "review arrived")["registeredAt"], registered["registeredAt"]);
    let (status, conflict) = service(&core, "POST", &format!("/a2a/threads/{dev_thread}/wakes"), json!({ "idempotencyKey": "k", "text": "other" }));
    assert_eq!((status, conflict["error"]["code"].as_str()), (409, Some("idempotency_conflict")));
    std::thread::sleep(QUIET);
    assert_eq!(wake_of(&core, &dev_thread, "k")["state"], "registered");
    assert_eq!(fixture.count("SELECT failures FROM thread_wakes"), 0);
    assert_eq!(all_runs(&fixture, &dev_thread), 2);
    stop_live_run(&fixture, &core, &dev_thread);
    wait_for_wake(&core, &dev_thread, "k", "completed");
    let (output, session): (String, String) = fixture.sql(|db| db.query_row(
        "SELECT output_text, session_id FROM runs WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1", [&dev_thread], |r| Ok((r.get(0)?, r.get(1)?))));
    assert!(output.starts_with(&format!("resumed({session})")) && output.contains("review arrived"), "{output}");
}

#[test]
fn an_invalidated_wake_never_runs_and_a_started_one_says_so() {
    let (fixture, core) = started("invalidate");
    let dev_thread = talked(&fixture, &core, "dev-a");

    // Invalidation first.
    assert_eq!(turn(&core, &dev_thread, "u2", "[slow-cancel] busy", json!({})).0, 201);
    wake(&core, &dev_thread, "before", "old head");
    let answer = invalidate(&core, &dev_thread, "before");
    assert_eq!((answer["invalidated"].as_bool(), answer["state"].as_str()), (Some(true), Some("invalidated")));
    assert_eq!(invalidate(&core, &dev_thread, "before")["invalidated"], true);
    stop_live_run(&fixture, &core, &dev_thread);
    std::thread::sleep(QUIET);
    assert_eq!(all_runs(&fixture, &dev_thread), 2);

    // Start first.
    wake(&core, &dev_thread, "after", "[slow-cancel] notice");
    wait_for_wake(&core, &dev_thread, "after", "running");
    let answer = invalidate(&core, &dev_thread, "after");
    assert_eq!((answer["invalidated"].as_bool(), answer["state"].as_str()), (Some(false), Some("running")));
    stop_live_run(&fixture, &core, &dev_thread);
    wait_for_wake(&core, &dev_thread, "after", "failed");

    // Racing the start: whichever won, the answer and the runs agree.
    for n in 0..6 {
        let key = format!("race{n}");
        let before = all_runs(&fixture, &dev_thread);
        wake(&core, &dev_thread, &key, "notice");
        std::thread::sleep(Duration::from_millis(n * 110));
        let ran = invalidate(&core, &dev_thread, &key)["invalidated"] == false;
        if ran {
            wait_for_wake(&core, &dev_thread, &key, "completed");
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
        assert_eq!(all_runs(&fixture, &dev_thread) - before, i64::from(ran), "{key}");
    }
}

#[test]
fn a_restart_during_a_wakes_run_queues_it_once_more_and_no_further() {
    let (fixture, core) = started("restart");
    let dev_thread = talked(&fixture, &core, "dev-a");
    // A pause rather than an endless turn: the provider outlives the killed Core and ends by itself.
    wake(&core, &dev_thread, "k", "[pause] apply the review");
    wait_for_wake(&core, &dev_thread, "k", "running");
    drop(core);
    let core = fixture.start();
    wait_for("the second run", || wake_of(&core, &dev_thread, "k")["state"] == "running" && all_runs(&fixture, &dev_thread) == 3);
    assert_eq!(wake_of(&core, &dev_thread, "k")["interruptions"], 1);
    let shown: String = fixture.sql(|db| db.query_row("SELECT display FROM a2a_runs ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)));
    assert!(shown.contains("Check what was already done before acting") && shown.contains("apply the review"), "{shown}");
    drop(core);
    let core = fixture.start();
    let ended = wake_of(&core, &dev_thread, "k");
    assert_eq!((ended["state"].as_str(), ended["reason"].as_str()), (Some("failed"), Some("interrupted")), "{ended}");
    std::thread::sleep(QUIET);
    assert_eq!(all_runs(&fixture, &dev_thread), 3);
}

#[test]
fn nothing_is_delivered_to_a_deleted_thread_and_no_other_takes_its_place() {
    let (fixture, core) = started("deleted");
    let dev_thread = talked(&fixture, &core, "dev-a");
    assert_eq!(turn(&core, &dev_thread, "u2", "[slow-cancel] busy", json!({})).0, 201);
    wake(&core, &dev_thread, "queued", "notice");
    let threads = fixture.count("SELECT COUNT(*) FROM threads");
    operator(&core, "PUT", &format!("/a2a/threads/{dev_thread}/retired"), json!({ "reason": "deleted" }));
    stop_live_run(&fixture, &core, &dev_thread);
    let queued = wake_of(&core, &dev_thread, "queued");
    assert_eq!((queued["state"].as_str(), queued["reason"].as_str()), (Some("undeliverable"), Some("thread_deleted")));
    assert_eq!(wake(&core, &dev_thread, "later", "notice")["state"], "undeliverable");
    for (method, path) in [("PUT", format!("/a2a/threads/{dev_thread}/holds/w")), ("GET", format!("/a2a/threads/{dev_thread}/notify-targets"))] {
        let (status, answer) = service(&core, method, &path, Value::Null);
        assert_eq!((status, answer["error"]["code"].as_str()), (404, Some("thread_not_found")), "{path}");
    }
    std::thread::sleep(QUIET);
    assert_eq!(all_runs(&fixture, &dev_thread), 2);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM threads"), threads);
}

#[test]
fn notify_targets_come_from_cores_lineage_and_unattended_full_access_needs_consent() {
    let (fixture, core) = started("targets");
    let (_, pm_thread, dev_thread) = developing(&fixture, &core);
    let targets = done(&core, "GET", &format!("/a2a/threads/{dev_thread}/notify-targets"), Value::Null);
    assert_eq!(targets["targets"], json!([
        { "threadId": dev_thread, "relation": "self" },
        { "threadId": pm_thread, "relation": "requester" },
    ]));
    stop_live_run(&fixture, &core, &dev_thread);

    let open = thread(&core, "qa-a");
    assert_eq!(turn(&core, &open, "u1", "hello", json!({})).0, 201);
    wait_for("the turn", || runs_in(&fixture, &open, "completed") == 1);
    // The synthetic provider takes no full access, so the thread is made to have run with it.
    fixture.sql(|db| db.execute("UPDATE thread_execution SET permission_mode = 'full_access'", []));
    let path = format!("/a2a/threads/{open}/holds/w");
    let (status, answer) = service(&core, "PUT", &path, Value::Null);
    assert_eq!((status, answer["error"]["code"].as_str()), (409, Some("thread_not_resumable")), "{answer}");
    wake(&core, &open, "k", "notice");
    wait_for_wake(&core, &open, "k", "failed");
    assert_eq!(wake_of(&core, &open, "k")["reason"], "full_access_not_allowed");
    operator(&core, "PUT", "/a2a/settings", json!({ "enabled": true, "allowFullAccess": true }));
    assert_eq!(service(&core, "PUT", &path, Value::Null).0, 200);

    // A thread nothing is known of has nothing to resume with.
    let fresh = operator(&core, "POST", "/threads", json!({}))["id"].as_str().unwrap().to_owned();
    let (status, answer) = service(&core, "PUT", &format!("/a2a/threads/{fresh}/holds/w2"), Value::Null);
    assert_eq!((status, answer["error"]["code"].as_str()), (409, Some("thread_not_resumable")), "{answer}");
}

#[test]
fn releasing_what_core_never_stored_succeeds_and_keeps_the_wakes() {
    let (fixture, core) = started("never-stored");
    let dev_thread = talked(&fixture, &core, "dev-a");
    let one = |thread: &str| json!({ "threadId": thread, "idempotencyKey": "k", "text": "notice" });
    let body = json!({ "action": "resume", "wakes": [one(&dev_thread), one("nobody")] });
    assert_eq!(release(&core, &dev_thread, "lost", body).0, 200);
    wait_for_wake(&core, &dev_thread, "k", "completed");
    let gone = wake_of(&core, "nobody", "k");
    assert_eq!((gone["state"].as_str(), gone["reason"].as_str()), (Some("undeliverable"), Some("thread_not_found")));
    let (status, answer) = release(&core, "nobody", "lost-too", json!({ "action": "complete" }));
    assert_eq!(status, 200, "{answer}");
}

#[test]
fn a_task_stays_held_while_any_of_its_holds_remains() {
    let (fixture, core) = started("two-holds");
    let (task, _, dev_thread) = developing(&fixture, &core);
    let waiting = || http(core.address, "GET", &format!("/a2a/threads/{dev_thread}/managed"), TOKEN, None).1["waiting"].clone();
    assert_eq!(waiting(), false);
    hold(&core, &dev_thread, "w0");
    assert_eq!(waiting(), true);
    assert_eq!(release(&core, &dev_thread, "w0", json!({ "action": "resume" })).0, 200);
    for (action, older, newer) in [("resume", "w1", "w2"), ("complete", "w3", "w4")] {
        hold(&core, &dev_thread, older);
        hold(&core, &dev_thread, newer);
        assert_eq!(release(&core, &dev_thread, older, json!({ "action": action })).0, 200);
        assert_eq!(state_of(&core, &task), "TASK_STATE_INPUT_REQUIRED", "{action}");
        assert_eq!(release(&core, &dev_thread, newer, json!({ "action": "resume" })).0, 200);
        assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING", "{action}");
    }
    stop_live_run(&fixture, &core, &dev_thread);
}

#[test]
fn a_notice_sent_on_its_own_to_a_held_thread_keeps_the_task_open_until_acted_on() {
    let fixture = Fixture::new("lone-notice");
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();
    let pm_thread = limited(&core);
    let child = "chat-conversation-c0";
    let task = spawn(&core, &pm_thread, "s0", child, "[pause] answered")["taskId"].as_str().unwrap().to_owned();
    wait_for("the child to be working", || state_of(&core, &task) == "TASK_STATE_WORKING");
    hold(&core, child, "w1");
    assert_eq!(release(&core, child, "w1", json!({ "action": "resume" })).0, 200);
    wake(&core, child, "again", "[pause] the head moved");
    wait_for_wake(&core, child, "again", "running");
    assert_eq!(runs_in(&fixture, child, "completed"), 1, "the turn that asked has ended");
    assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING");
    // The woken turn is a turn of the task, and ends it.
    wait_for_wake(&core, child, "again", "completed");
    wait_for("the task to end", || state_of(&core, &task) == "TASK_STATE_COMPLETED");
}

#[test]
fn an_invalidation_stores_its_follow_up_with_it() {
    let fixture = Fixture::new("replace");
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();
    let pm_thread = limited(&core);
    let child = "chat-conversation-c0";
    let task = spawn(&core, &pm_thread, "s0", child, "[pause] answered")["taskId"].as_str().unwrap().to_owned();
    wait_for("the child to be working", || state_of(&core, &task) == "TASK_STATE_WORKING");
    hold(&core, child, "w1");
    let notice = json!({ "action": "resume", "wakes": [{ "threadId": child, "idempotencyKey": "old", "text": "changes" }] });
    assert_eq!(release(&core, child, "w1", notice).0, 200);
    let body = json!({
        "ifInvalidated": { "idempotencyKey": "again", "text": "[pause] the head moved" },
        "ifStarted": { "idempotencyKey": "void", "text": "void" },
    });
    let path = format!("/a2a/threads/{child}/wakes/old/invalidate");
    let first = done(&core, "POST", &path, body.clone());
    assert_eq!(first["invalidated"], true, "{first}");
    assert_eq!(done(&core, "POST", &path, body)["invalidated"], true, "a repeat stores nothing more");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM thread_wakes WHERE key != 'old'"), 1);
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM thread_wakes WHERE key = 'again' AND resumes_task IS NOT NULL"), 1,
    );

    wait_for_wake(&core, child, "again", "running");
    assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING", "the turn that asked ended without ending the task");
    let started = done(&core, "POST", &format!("/a2a/threads/{child}/wakes/again/invalidate"), json!({
        "ifInvalidated": { "idempotencyKey": "never", "text": "never" },
        "ifStarted": { "idempotencyKey": "void", "text": "that notice is void" },
    }));
    assert_eq!(started["invalidated"], false, "{started}");
    wait_for_wake(&core, child, "void", "completed");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM thread_wakes WHERE key = 'never'"), 0);
}

type DuringCall = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// A fake Task service: what it was asked, and whether it answers calls.
fn task_service(answering: Arc<Mutex<bool>>, during_call: DuringCall) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut reader = BufReader::new(stream);
            let (mut head, mut line, mut length) = (String::new(), String::new(), 0usize);
            while reader.read_line(&mut line).unwrap_or(0) > 2 {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                head.push_str(&line);
                line.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            log.lock().unwrap().push(format!("{head}\n{}", String::from_utf8_lossy(&body)));
            let answer = if head.starts_with("GET /core/tools") {
                json!({ "tools": [
                    { "name": "await_review", "description": "wait", "inputSchema": { "type": "object" }, "readOnly": false },
                    { "name": "list_waits", "description": "list", "inputSchema": { "type": "object" }, "readOnly": true },
                ] })
            } else if !*answering.lock().unwrap() {
                continue;
            } else {
                if let Some(call) = during_call.lock().unwrap().take() {
                    call();
                }
                json!({ "result": { "state": "watching" } })
            };
            let answer = answer.to_string();
            let _ = write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
        }
    });
    (address, seen)
}

#[test]
fn the_services_tools_follow_the_permission_mode_and_an_unreachable_service_is_not_an_unknown_outcome() {
    let answering = Arc::new(Mutex::new(true));
    let during_call: DuringCall = Arc::new(Mutex::new(None));
    let (address, seen) = task_service(answering.clone(), during_call.clone());
    let fixture = Fixture::new("proxy");
    configure(&fixture, &format!("http://{address}"));
    let core = fixture.start();
    world(&core);
    fixture.sql(|db| db.execute("UPDATE profiles SET permission_mode = 'workspace_write'", []));
    let dev_thread = talked(&fixture, &core, "dev-a");
    let key = fixture.key_of(&dev_thread);
    let call = |core: &Core, name: &str| {
        http(core.address, "POST", &format!("/tools/service/call/{name}"), &key,
            Some(json!({ "arguments": { "requestId": "r1", "caller": { "threadId": "forged" } } })))
    };
    let code = |answer: &(u16, Value)| answer.1["error"]["code"].as_str().map(str::to_owned);

    let listed = http(core.address, "GET", "/tools/service/tools", &key, None).1;
    assert_eq!(listed["tools"].as_array().unwrap().len(), 2, "{listed}");
    // The thread's last turn was read only.
    let refused = call(&core, "await_review");
    assert_eq!((refused.0, code(&refused).as_deref()), (403, Some("permission_mode")));
    assert_eq!(call(&core, "list_waits"), (200, json!({ "result": { "state": "watching" } })));
    assert_eq!(turn(&core, &dev_thread, "u2", "go on", json!({ "permissionMode": "workspace_write" })).0, 201);
    wait_for("the turn", || runs_in(&fixture, &dev_thread, "completed") == 2);
    // The service calls Core back while Core waits for it.
    let (core_address, held_thread, held) = (core.address, dev_thread.clone(), Arc::new(Mutex::new(0)));
    let answered = held.clone();
    *during_call.lock().unwrap() = Some(Box::new(move || {
        let path = format!("/a2a/threads/{held_thread}/holds/during");
        *answered.lock().unwrap() = http(core_address, "PUT", &path, CORE_TOKEN_OF_SERVICE, None).0;
    }));
    assert_eq!(call(&core, "await_review").0, 200);
    assert_eq!(*held.lock().unwrap(), 200);
    let sent = seen.lock().unwrap().last().unwrap().clone();
    assert!(sent.starts_with("POST /core/tools/await_review ") && sent.contains(&format!("Bearer {TOOL_TOKEN}")), "{sent}");
    let body: Value = serde_json::from_str(sent.rsplit('\n').next().unwrap()).unwrap();
    assert_eq!(body["caller"], json!({ "threadId": dev_thread, "agentId": "dev-a", "a2aTaskId": null }), "{body}");
    assert_eq!(call(&core, "no_such_tool").0, 404);

    *answering.lock().unwrap() = false;
    assert_eq!(code(&call(&core, "await_review")).as_deref(), Some("task_service_unknown"));
    configure(&fixture, "http://127.0.0.1:9");
    assert_eq!(code(&call(&core, "await_review")).as_deref(), Some("task_service_unreachable"));
    // Offered still, as last listed.
    let listed = http(core.address, "GET", "/tools/service/tools", &key, None).1;
    assert_eq!(listed["tools"].as_array().unwrap().len(), 2, "{listed}");
}

// ---- Attempts (P2a) ----------------------------------------------------------------------------

fn attempt(core: &Core, key: &str, agent: &str, brief: &str, execution: Value, extra: Value) -> (u16, Value) {
    let mut body = json!({ "key": key, "agentId": agent, "brief": brief, "execution": execution });
    for (name, value) in extra.as_object().cloned().unwrap_or_default() {
        body[name] = value;
    }
    service(core, "POST", "/a2a/attempts", body)
}

fn read_only() -> Value {
    json!({ "providerId": "acp-synthetic", "permissionMode": "read_only" })
}

fn made(core: &Core, key: &str, agent: &str, brief: &str, execution: Value) -> Value {
    let (status, answer) = attempt(core, key, agent, brief, execution, json!({}));
    assert_eq!(status, 200, "{answer}");
    answer
}

fn attempt_of(core: &Core, key: &str) -> Value {
    done(core, "GET", &format!("/a2a/attempts/{key}"), Value::Null)
}

fn ended(core: &Core, key: &str) -> Value {
    wait_for(&format!("the attempt {key} to end"), || attempt_of(core, key)["ended"] == true);
    attempt_of(core, key)
}

fn output_of(fixture: &Fixture, run: &Value) -> String {
    let run = run["id"].as_str().unwrap().to_owned();
    fixture.sql(|db| db.query_row("SELECT output_text FROM runs WHERE id = ?1", [&run], |r| r.get(0)))
}

fn error_code(answer: &(u16, Value)) -> (u16, String) {
    (answer.0, answer.1["error"]["code"].as_str().unwrap_or_default().to_owned())
}

#[test]
fn an_attempt_is_one_task_and_one_turn_and_its_end_is_the_outcome() {
    let (fixture, core) = started("attempt-turn");
    let brief = format!("{} [tokens] the-end-of-the-brief", "a long brief ".repeat(100));
    let first = made(&core, "run:s1:1:1", "dev-a", &brief, read_only());
    let again = made(&core, "run:s1:1:1", "dev-a", &brief, read_only());
    assert_eq!(first["taskId"], again["taskId"]);
    assert_eq!(
        error_code(&attempt(&core, "run:s1:1:1", "dev-a", "another brief", read_only(), json!({}))),
        (409, "idempotency_conflict".to_owned())
    );

    let over = ended(&core, "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    assert_eq!(over["runs"].as_array().unwrap().len(), 1, "{over}");
    assert_eq!(over["runs"][0]["usage"],
        json!({ "inputTokens": 1, "outputTokens": 2, "cacheWriteTokens": 3, "cacheReadTokens": 4 }));
    assert_eq!((over["interrupted"].clone(), over["waitingForApproval"].clone()), (json!(false), json!(false)));
    // The whole brief, and the closing instruction of an attempt.
    let said = output_of(&fixture, &over["runs"][0]);
    assert!(said.contains("the-end-of-the-brief") && said.contains("Call submit_step_result"), "{said}");
    assert!(!said.contains("report_task"), "{said}");

    // A send-back in the same thread is resumed, and still gets all of it.
    let back = format!("{} findings-at-the-end", "x ".repeat(700));
    let (status, answer) = attempt(&core, "run:s1:2:2", "dev-a", &back, read_only(), json!({ "threadId": over["threadId"] }));
    assert_eq!(status, 200, "{answer}");
    let second = ended(&core, "run:s1:2:2");
    assert_eq!(second["threadId"], over["threadId"]);
    assert_eq!(second["runs"].as_array().unwrap().len(), 1, "{second}");
    let said = output_of(&fixture, &second["runs"][0]);
    assert!(said.starts_with("resumed(") && said.contains("findings-at-the-end"), "{said}");

    // A turn that fails is the outcome too: nothing resumes it and Core tells nobody.
    made(&core, "run:s2:1:1", "qa-a", "[crash-midstream]", read_only());
    let failed = ended(&core, "run:s2:1:1");
    assert_eq!(failed["state"], "TASK_STATE_FAILED", "{failed}");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM runs"), 3);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM scheduler_actions WHERE kind != 'Wake'"), 0);
}

#[test]
fn a_cancel_by_key_stops_the_turn_and_also_holds_off_a_create_that_comes_later() {
    let (fixture, core) = started("attempt-cancel");
    let early = done(&core, "POST", "/a2a/attempts/run:s1:1:1/cancel", json!({}));
    assert_eq!((early["cancelled"].clone(), early["ended"].clone(), early["taskId"].clone()),
        (json!(true), json!(true), Value::Null));
    let late = made(&core, "run:s1:1:1", "dev-a", "build", read_only());
    assert_eq!((late["cancelled"].clone(), late["runs"].clone()), (json!(true), json!([])));

    made(&core, "run:s2:1:1", "dev-a", "[slow-cancel]", read_only());
    wait_for("the turn", || attempt_of(&core, "run:s2:1:1")["runs"][0]["status"] == "running");
    done(&core, "POST", "/a2a/attempts/run:s2:1:1/cancel", json!({}));
    let over = ended(&core, "run:s2:1:1");
    assert_eq!(over["state"], "TASK_STATE_CANCELED", "{over}");
    assert_eq!(over["runs"][0]["status"], "cancelled", "{over}");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM runs"), 1);
    assert_eq!(error_code(&service(&core, "GET", "/a2a/attempts/unknown", Value::Null)).0, 404);
}

#[test]
fn a_restart_leaves_an_attempt_marked_as_interrupted() {
    let (fixture, core) = started("attempt-restart");
    made(&core, "run:s1:1:1", "dev-a", "[slow-cancel]", read_only());
    wait_for("the turn", || attempt_of(&core, "run:s1:1:1")["runs"][0]["status"] == "running");
    drop(core);
    let core = fixture.start();
    let over = ended(&core, "run:s1:1:1");
    assert_eq!(over["interrupted"], true, "{over}");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM runs"), 1);
}

#[test]
fn an_attempt_runs_with_what_it_was_given_and_is_refused_what_core_will_not_run() {
    let (fixture, core) = started("attempt-execution");
    let folder = fixture.root.join("Grimoire-next-dev").join("vault").join("work");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(folder.parent().unwrap().join("published")).unwrap();
    // The role's own settings say another folder, another model, and forbid a command.
    operator(&core, "PUT", "/a2a/roles/developer/execution", json!({
        "providerId": "acp-synthetic", "permissionMode": "read_only", "model": "role-model",
        "project": { "workingFolder": "published", "deny": ["Bash(rm:*)"], "ask": [] }
    }));
    let listed = done(&core, "GET", "/a2a/agents", Value::Null);
    let dev = listed["agents"].as_array().unwrap().iter().find(|a| a["id"] == "dev-a").unwrap().clone();
    assert_eq!((dev["providerId"].clone(), dev["permissionMode"].clone(), dev["folderRules"].clone()),
        (json!("acp-synthetic"), json!("read_only"), json!({ "deny": 1, "ask": 0 })));
    let session = listed["providers"].as_array().unwrap().iter().find(|p| p["id"] == "session-synthetic").unwrap();
    assert_eq!(session["appliesFolderRules"], true, "{listed}");
    let synthetic = listed["providers"].as_array().unwrap().iter().find(|p| p["id"] == "acp-synthetic").unwrap();
    assert_eq!(synthetic["models"], json!(["role-model"]), "{listed}");

    // An agent made through the service has no role and no profile.
    let new = service(&core, "POST", "/a2a/agents", json!({ "id": "free", "name": "Free", "projectId": "p1" }));
    assert_eq!((new.0, new.1["agent"]["roleId"].clone()), (201, Value::Null), "{new:?}");

    let code = |agent: &str, execution: Value| error_code(&attempt(&core, "refused", agent, "x", execution, json!({}))).1;
    let session = |mode: &str| json!({ "providerId": "session-synthetic", "permissionMode": mode });
    assert_eq!(code("dev-a", session("workspace_write")), "provider_not_allowed");
    assert_eq!(code("qa-a", json!({ "providerId": "acp-synthetic", "permissionMode": "workspace_write" })), "mode_not_allowed");
    assert_eq!(code("free", session("full_access")), "mode_not_allowed");
    assert_eq!(code("dev-a", read_only()), "folder_rules_not_applicable");
    assert_eq!(code("nobody", read_only()), "agent_not_available");
    assert_eq!(
        code("free", json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "../missing" })),
        "working_folder_unavailable"
    );
    assert_eq!(fixture.count("SELECT COUNT(*) FROM a2a_attempts"), 0);

    // Only the folder rules of the role are taken; the folder, model and mode are the attempt's.
    operator(&core, "POST", "/roles", json!({ "id": "writer", "name": "writer" }));
    operator(&core, "POST", "/agents", json!({ "id": "wr-a", "name": "wr", "projectId": "p1", "roleId": "writer", "status": "active" }));
    operator(&core, "PUT", "/a2a/roles/writer/execution", json!({
        "providerId": "session-synthetic", "permissionMode": "approval_required", "model": "role-model",
        "project": { "workingFolder": "published", "deny": ["Bash(rm:*)"], "ask": [] }
    }));
    made(&core, "run:s1:1:1", "wr-a", "[launch]", json!({
        "providerId": "session-synthetic", "permissionMode": "workspace_write",
        "model": "assigned-model", "reasoning": "high", "workingFolder": "work"
    }));
    let over = ended(&core, "run:s1:1:1");
    let said = output_of(&fixture, &over["runs"][0]);
    for part in ["model=assigned-model", "reasoning=high", "mode=workspace_write", "Bash(rm:*)"] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(said.trim_end().ends_with("work"), "{said}");
    assert_eq!(over["folderRules"], json!({ "deny": 1, "ask": 0 }), "{over}");

    // `.` is the root Core serves.
    made(&core, "run:s2:1:1", "free", "[launch]", json!({
        "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "."
    }));
    let at_root = ended(&core, "run:s2:1:1");
    assert_eq!(at_root["state"], "TASK_STATE_COMPLETED", "{at_root}");
    let refused = attempt(&core, "refused", "wr-a", "x",
        json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "." }), json!({}));
    assert_eq!(error_code(&refused).1, "working_folder_unavailable");
}

#[test]
fn an_attempt_that_may_change_nothing_can_report_and_delegates_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut reader = BufReader::new(stream);
            let (mut head, mut line, mut length) = (String::new(), String::new(), 0usize);
            while reader.read_line(&mut line).unwrap_or(0) > 2 {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                head.push_str(&line);
                line.clear();
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let answer = if head.starts_with("GET /core/tools") {
                json!({ "tools": [
                    { "name": "submit_step_result", "description": "report", "inputSchema": { "type": "object" },
                      "readOnly": false, "attemptReport": true },
                    { "name": "await_review", "description": "wait", "inputSchema": { "type": "object" }, "readOnly": false },
                ] })
            } else {
                json!({ "result": { "kept": true } })
            }
            .to_string();
            let _ = write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
        }
    });
    let fixture = Fixture::new("attempt-report");
    configure(&fixture, &format!("http://{address}"));
    let core = fixture.start();
    world(&core);
    let call = |key: &str, name: &str| {
        http(core.address, "POST", &format!("/tools/service/call/{name}"), key, Some(json!({ "arguments": {} })))
    };

    // pm-a's role may delegate to developers; in an attempt it does not.
    made(&core, "run:s1:1:1", "pm-a", "[slow-cancel]", read_only());
    wait_for("the turn", || attempt_of(&core, "run:s1:1:1")["runs"][0]["status"] == "running");
    let thread_of_attempt = attempt_of(&core, "run:s1:1:1")["threadId"].as_str().unwrap().to_owned();
    let key = fixture.key_of(&thread_of_attempt);
    assert_eq!(http(core.address, "GET", "/tools/service/tools", &key, None).0, 200);
    let reported = call(&key, "submit_step_result");
    assert_eq!(reported.0, 200, "{reported:?}");
    assert_eq!(error_code(&call(&key, "await_review")), (403, "permission_mode".to_owned()));
    let (status, answer) = tool(&core, &key, "delegate",
        json!({ "operationId": "d1", "assigneeAgent": "dev-a", "text": "help" }));
    assert!(status != 200 || answer["task"].is_null(), "{status} {answer}");
    assert!(answer.to_string().contains("does not delegate"), "{answer}");

    // The mark opens nothing for a thread that is not in an attempt.
    let plain = talked(&fixture, &core, "dev-a");
    let key = fixture.key_of(&plain);
    assert_eq!(error_code(&call(&key, "submit_step_result")), (403, "permission_mode".to_owned()));

    // The service credential reaches no other task.
    assert_eq!(service(&core, "GET", "/a2a/tasks", Value::Null).0, 401);
    done(&core, "POST", "/a2a/attempts/run:s1:1:1/cancel", json!({}));
}

#[test]
fn an_attempt_is_not_over_while_its_background_work_runs() {
    let (fixture, core) = started("attempt-background");
    let execution = json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write" });
    done_created(&core, "free");

    made(&core, "run:s1:1:1", "free", "[task] [wake]", execution.clone());
    let over = ended(&core, "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    assert_eq!(over["runs"].as_array().unwrap().len(), 2, "{over}");

    made(&core, "run:s2:1:1", "free", "[task] [tokens]", execution);
    wait_for("the turn to end with work left", || {
        let now = attempt_of(&core, "run:s2:1:1");
        now["runs"][0]["status"] == "completed" && now["backgroundRunning"] == 1
    });
    let now = attempt_of(&core, "run:s2:1:1");
    assert_eq!((now["ended"].clone(), now["state"].clone()), (json!(false), json!("TASK_STATE_WORKING")), "{now}");
    assert_eq!(now["runs"][0]["usage"]["costUsd"], 0.5, "{now}");
    done(&core, "POST", "/a2a/attempts/run:s2:1:1/cancel", json!({}));
    let over = ended(&core, "run:s2:1:1");
    assert_eq!((over["backgroundRunning"].clone(), over["state"].clone()), (json!(0), json!("TASK_STATE_CANCELED")), "{over}");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM scheduler_actions WHERE kind != 'Wake'"), 0);
}

#[test]
fn an_attempt_runs_the_listed_commands_and_is_refused_the_rest_without_asking() {
    let (fixture, core) = started("attempt-commands");
    done_created(&core, "free");
    let execution = |mode: &str, commands: Value| {
        json!({ "providerId": "session-synthetic", "permissionMode": mode, "commands": commands })
    };

    made(&core, "run:s1:1:1", "free",
        "[run npm test] [run npm test -- a/b] [run npm test && rm x] [run rm -rf x] [question]",
        execution("workspace_write", json!(["npm test *"])));
    let over = ended(&core, "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    let said = output_of(&fixture, &over["runs"][0]);
    // The brief is echoed after the decisions.
    assert!(said.starts_with("decision:allow;decision:allow;decision:deny;decision:deny;decision:deny;"), "{said}");

    // Without a list, everything asked is refused.
    made(&core, "run:s2:1:1", "free", "[run npm test]",
        json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write" }));
    let over = ended(&core, "run:s2:1:1");
    assert!(output_of(&fixture, &over["runs"][0]).starts_with("decision:deny;"), "{over}");

    // Another kind of provider: its own request is refused, and nobody is asked.
    made(&core, "run:s3:1:1", "free", "[request-permission]",
        json!({ "providerId": "acp-synthetic", "permissionMode": "workspace_write" }));
    let over = ended(&core, "run:s3:1:1");
    assert_eq!(over["waitingForApproval"], false, "{over}");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM local_inbox"), 0);

    let code = |execution: Value| error_code(&attempt(&core, "refused", "free", "x", execution, json!({}))).1;
    for mode in ["plan", "approval_required"] {
        assert_eq!(code(json!({ "providerId": "session-synthetic", "permissionMode": mode })), "mode_not_allowed");
    }
    assert_eq!(code(json!({ "providerId": "acp-synthetic", "permissionMode": "read_only", "commands": ["ls"] })),
        "commands_not_applicable");
    assert_eq!(code(json!({ "providerId": "sdk-worker-synthetic", "permissionMode": "read_only", "commands": ["ls"] })),
        "invalid_request");
    assert_eq!(code(execution("workspace_write", json!(["a && b"]))), "invalid_request");
}

#[test]
fn an_attempt_makes_its_missing_working_folder_unless_it_only_reads() {
    let (fixture, core) = started("attempt-folder");
    done_created(&core, "free");
    let vault = fixture.root.join("Grimoire-next-dev").join("vault");
    fs::create_dir_all(&vault).unwrap();
    let execution = |mode: &str, folder: &str| {
        json!({ "providerId": "session-synthetic", "permissionMode": mode, "workingFolder": folder })
    };
    let code = |key: &str, execution: Value| error_code(&attempt(&core, key, "free", "x", execution, json!({}))).1;

    let read = json!({ "providerId": "sdk-worker-synthetic", "permissionMode": "read_only", "workingFolder": "h2/read" });
    assert_eq!(code("read", read), "working_folder_unavailable");
    assert_eq!(code("out", execution("workspace_write", "h2/../../out")), "working_folder_unavailable");
    assert_eq!(code("hidden", execution("workspace_write", ".grimoire/x")), "working_folder_unavailable");
    // An attempt refused for another reason makes nothing either.
    assert_eq!(code("plan", execution("plan", "h2/plan")), "mode_not_allowed");
    assert!(!vault.join("h2").exists() && !vault.join(".grimoire").join("x").exists());

    made(&core, "run:s1:1:1", "free", "go", execution("workspace_write", "h2/memo"));
    assert!(vault.join("h2").join("memo").is_dir());
    assert_eq!(ended(&core, "run:s1:1:1")["state"], "TASK_STATE_COMPLETED");
}

/// An agent with no role and no profile, as the service makes one.
fn done_created(core: &Core, id: &str) {
    let made = service(core, "POST", "/a2a/agents", json!({ "id": id, "name": id, "projectId": "p1" }));
    assert_eq!(made.0, 201, "{made:?}");
}

// ---- Work places outside the vault (D19) -------------------------------------------------------

/// Folders outside the fixture's application data and vault, where places are.
struct Outside(PathBuf);

impl Drop for Outside {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A Core that may run in places (the tests' switch), with one registered at `repo`.
struct Placed {
    core: Option<Core>,
    fixture: Fixture,
    outside: Outside,
}

impl Placed {
    fn new(label: &str, extra: &[(&'static str, &str)]) -> Self {
        let mut fixture = Fixture::new(label);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let outside = std::env::temp_dir().join(format!("grimoire-core-place-{label}-{}-{stamp}", std::process::id()));
        fs::create_dir_all(outside.join("repo").join("packages").join("web")).unwrap();
        let outside = fs::canonicalize(&outside).unwrap().to_string_lossy().trim_start_matches(r"\\?\").to_owned();
        let outside = Outside(PathBuf::from(outside));
        fs::create_dir_all(fixture.root.join("Grimoire-next-dev").join("vault")).unwrap();
        for (name, folder) in [("APPDATA", "roaming"), ("USERPROFILE", "home")] {
            let folder = fixture.root.join(folder);
            fs::create_dir_all(&folder).unwrap();
            fixture.env.push((name, folder.to_string_lossy().into_owned()));
        }
        fixture.env.push(("GRIMOIRE_CORE_TEST_PLACE_RUNS", "1".to_owned()));
        for (name, value) in extra {
            fixture.env.push((name, (*value).to_owned()));
        }
        configure(&fixture, "http://127.0.0.1:9");
        let mut placed = Self { core: None, fixture, outside };
        placed.register(false);
        placed.restart();
        world(placed.core());
        done_created(placed.core(), "free");
        placed
    }

    fn core(&self) -> &Core {
        self.core.as_ref().unwrap()
    }

    fn restart(&mut self) {
        self.core = None;
        self.core = Some(self.fixture.start());
    }

    fn register(&self, trusted: bool) {
        let file = self.fixture.db.parent().unwrap().join("work-places.json");
        let vault = self.fixture.root.join("Grimoire-next-dev").join("vault");
        let places = json!({ "places": [
            { "name": "repo", "path": self.outside.0.join("repo"), "projectSettings": trusted },
            { "name": "inside-vault", "path": vault },
        ] });
        fs::write(file, places.to_string()).unwrap();
    }

    fn reference(&self) -> String {
        let listed = done(self.core(), "GET", "/a2a/agents", Value::Null);
        listed["places"][0]["reference"].as_str().unwrap().to_owned()
    }

    fn attempt(&self, key: &str, agent: &str, brief: &str, execution: Value, extra: Value) -> (u16, Value) {
        attempt(self.core(), key, agent, brief, execution, extra)
    }

    fn refused(&self, execution: Value, extra: Value) -> String {
        let answer = self.attempt("refused", "free", "x", execution, extra);
        let code = error_code(&answer).1;
        assert!(!code.is_empty(), "admitted: {answer:?}");
        code
    }

    fn nothing_was_made(&self) {
        assert_eq!(self.fixture.count("SELECT COUNT(*) FROM a2a_attempts"), 0);
        assert_eq!(self.fixture.count("SELECT COUNT(*) FROM runs"), 0);
        let vault = self.fixture.root.join("Grimoire-next-dev").join("vault");
        assert_eq!(fs::read_dir(vault).unwrap().count(), 0, "something was made in the vault");
    }

    /// The output of the thread's latest run.
    fn said(&self, thread: &str) -> String {
        self.fixture.sql(|db| db.query_row(
            "SELECT COALESCE(output_text, '') FROM runs WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [thread], |r| r.get(0)))
    }

    /// Wakes the thread and waits for the wake to be over.
    fn woken(&self, thread: &str, key: &str) -> Value {
        wake(self.core(), thread, key, "[launch]");
        wait_for(&format!("the wake {key} to end"), || {
            matches!(wake_of(self.core(), thread, key)["state"].as_str(), Some("completed" | "failed"))
        });
        wake_of(self.core(), thread, key)
    }
}

fn placed_in(folder: &str, reference: &str) -> Value {
    json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write",
        "workingFolder": folder, "placeReference": reference })
}

#[test]
fn without_the_switch_core_lists_places_and_runs_nothing_in_one() {
    let mut placed = Placed::new("place-gate", &[]);
    let reference = placed.reference();
    placed.fixture.env.retain(|(name, _)| *name != "GRIMOIRE_CORE_TEST_PLACE_RUNS");
    placed.restart();

    let listed = done(placed.core(), "GET", "/a2a/agents", Value::Null);
    assert_eq!(listed["places"], json!([{ "name": "repo", "path": placed.outside.0.join("repo"),
        "projectSettings": false, "reference": reference }]), "{listed}");
    assert_eq!(listed["ignoredPlaces"], json!([{ "name": "inside-vault", "reason": "overlaps_application_data" }]), "{listed}");
    assert_eq!(placed.refused(placed_in("repo:new", &reference), json!({})), "places_not_enabled");
    assert!(!placed.outside.0.join("repo").join("new").exists());
    placed.nothing_was_made();
}

#[test]
fn an_attempt_in_a_place_works_there_with_nothing_of_the_vault() {
    let placed = Placed::new("place-run", &[]);
    let reference = placed.reference();
    for (key, folder, ends) in [
        ("run:s1:1:1", "repo:.", r"repo"),
        ("run:s2:1:1", "repo:packages/web", r"repo\packages\web"),
        ("run:s3:1:1", "repo:made/here", r"repo\made\here"),
    ] {
        let (status, answer) = placed.attempt(key, "free", "[launch]", placed_in(folder, &reference), json!({}));
        assert_eq!(status, 200, "{answer}");
        let over = ended(placed.core(), key);
        assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
        assert_eq!(over["execution"]["placeReference"], reference.as_str(), "{over}");
        let said = output_of(&placed.fixture, &over["runs"][0]);
        assert!(said.contains(r#"place={"projectSettings":false}"#) && said.contains("rules=null"), "{said}");
        assert!(said.trim_end().ends_with(&format!(r"{}\{ends}", placed.outside.0.display())), "{said}");
    }
    let vault = placed.fixture.root.join("Grimoire-next-dev").join("vault");
    assert_eq!(fs::read_dir(vault).unwrap().count(), 0);
}

#[test]
fn an_attempt_in_a_place_is_refused_and_creates_nothing_unless_everything_holds() {
    let placed = Placed::new("place-refused", &[]);
    let reference = placed.reference();
    let repo = placed.outside.0.join("repo");
    fs::create_dir_all(placed.outside.0.join("elsewhere")).unwrap();
    assert!(Command::new("cmd").args(["/C", "mklink", "/J"])
        .arg(repo.join("out")).arg(placed.outside.0.join("elsewhere")).output().unwrap().status.success());

    let cases = [
        ("unknown:.", "working_folder_unavailable"),
        // Ignored by its checks.
        ("inside-vault:.", "working_folder_unavailable"),
        ("repo:..", "working_folder_unavailable"),
        ("repo:packages/../..", "working_folder_unavailable"),
        ("repo:/packages", "working_folder_unavailable"),
        ("repo:C:/Windows", "working_folder_unavailable"),
        ("repo:", "working_folder_unavailable"),
        ("repo:out", "working_folder_unavailable"),
        ("repo:out/new", "working_folder_unavailable"),
        ("repo@w1:.", "working_folder_unavailable"),
    ];
    for (folder, code) in cases {
        assert_eq!(placed.refused(placed_in(folder, &reference), json!({})), code, "{folder}");
    }
    assert_eq!(fs::read_dir(placed.outside.0.join("elsewhere")).unwrap().count(), 0);

    assert_eq!(placed.refused(placed_in("repo:new", "another"), json!({})), "place_changed");
    let mut unsaid = placed_in("repo:new", "");
    unsaid.as_object_mut().unwrap().remove("placeReference");
    assert_eq!(placed.refused(unsaid, json!({})), "place_changed");
    // The setting changed under the name after it was approved.
    placed.register(true);
    assert_eq!(placed.refused(placed_in("repo:new", &reference), json!({})), "place_changed");
    placed.register(false);
    assert_eq!(placed.refused(placed_in("packages", &reference), json!({})), "invalid_request");

    let other = json!({ "providerId": "acp-synthetic", "permissionMode": "read_only",
        "workingFolder": "repo:.", "placeReference": reference });
    assert_eq!(placed.refused(other, json!({})), "place_not_supported");

    operator(placed.core(), "POST", "/roles", json!({ "id": "writer", "name": "writer" }));
    operator(placed.core(), "POST", "/agents", json!({ "id": "wr-a", "name": "wr", "projectId": "p1", "roleId": "writer", "status": "active" }));
    for (deny, ask) in [(json!(["Bash(rm:*)"]), json!([])), (json!([]), json!(["Bash(git:*)"]))] {
        operator(placed.core(), "PUT", "/a2a/roles/writer/execution", json!({
            "providerId": "session-synthetic", "permissionMode": "approval_required",
            "project": { "workingFolder": "published", "deny": deny, "ask": ask }
        }));
        let answer = placed.attempt("refused", "wr-a", "x", placed_in("repo:new", &reference), json!({}));
        assert_eq!(error_code(&answer).1, "folder_rules_not_applicable", "{answer:?}");
    }
    assert!(!repo.join("new").exists());
    placed.nothing_was_made();
}

#[test]
fn a_worker_that_does_not_declare_places_is_given_no_turn_in_one() {
    // One that never does: refused before anything exists.
    let placed = Placed::new("place-old-worker", &[("GRIMOIRE_TEST_OLD_WORKER", "1")]);
    let reference = placed.reference();
    assert_eq!(placed.refused(placed_in("repo:new", &reference), json!({})), "place_not_supported");
    assert!(!placed.outside.0.join("repo").join("new").exists());
    placed.nothing_was_made();
    drop(placed);

    // One that did when the attempt was admitted, and whose next process does not.
    let marker = std::env::temp_dir().join(format!("grimoire-core-declared-{}", std::process::id()));
    let _ = fs::remove_file(&marker);
    // The first process asks at admission, the second before the run is created; the third runs the turn.
    let placed = Placed::new("place-replaced-worker",
        &[("GRIMOIRE_TEST_WORKER_DECLARES_TWICE", &marker.to_string_lossy())]);
    let reference = placed.reference();
    let (status, answer) = placed.attempt("run:s1:1:1", "free", "[launch]", placed_in("repo:.", &reference), json!({}));
    assert_eq!(status, 200, "{answer}");
    let over = ended(placed.core(), "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
    let error = over["runs"][0]["error"].as_str().unwrap_or_default();
    assert!(error.contains("place_not_supported"), "{over}");
    assert!(!placed.said(over["threadId"].as_str().unwrap()).contains("cwd="), "{over}");
    let _ = fs::remove_dir_all(&marker);
}

#[test]
fn a_thread_that_worked_in_a_place_is_held_to_it_by_every_later_start() {
    let mut placed = Placed::new("place-thread", &[]);
    let reference = placed.reference();
    operator(placed.core(), "POST", "/roles", json!({ "id": "writer", "name": "writer" }));
    operator(placed.core(), "POST", "/agents", json!({ "id": "wr-a", "name": "wr", "projectId": "p1", "roleId": "writer", "status": "active" }));
    let (status, answer) = placed.attempt("run:s1:1:1", "wr-a", "[launch]", placed_in("repo:packages/web", &reference), json!({}));
    assert_eq!(status, 200, "{answer}");
    let thread = ended(placed.core(), "run:s1:1:1")["threadId"].as_str().unwrap().to_owned();
    let in_place = |said: &str| said.contains(r#"place={"projectSettings":false}"#) && said.trim_end().ends_with(r"repo\packages\web");

    // A wake runs where the attempt did, also after a restart.
    placed.restart();
    assert_eq!(placed.woken(&thread, "k1")["state"], "completed");
    assert!(in_place(&placed.said(&thread)), "{}", placed.said(&thread));

    // A client writes no turn into it, with or without a folder.
    fs::create_dir_all(placed.fixture.root.join("Grimoire-next-dev").join("vault").join("notes")).unwrap();
    for extra in [json!({}), json!({ "project": { "workingFolder": "notes" } })] {
        let answer = turn(placed.core(), &thread, "from-chat", "hello", extra);
        assert_eq!((answer.0, answer.1["error"].as_str()), (403, Some("place_not_supported")), "{answer:?}");
    }
    // And names a place on no thread.
    let loose = thread_of(&placed, "qa-a");
    let answer = turn(placed.core(), &loose, "names-a-place", "hello", json!({ "project": { "workingFolder": "repo:." } }));
    assert_eq!(answer.0, 403, "{answer:?}");
    assert!(answer.1.to_string().contains("working_folder_invalid"), "{answer:?}");

    // Carried on in the vault: not there either.
    let carried = |placed: &Placed, key: &str, execution: Value| {
        placed.attempt(key, "wr-a", "[launch]", execution, json!({ "threadId": thread }))
    };
    let vault = json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "." });
    assert_eq!(error_code(&carried(&placed, "run:s1:2:2", vault)).1, "place_changed");

    // The setting changed: the wake, and a retry with what was approved before, are refused.
    let runs = all_runs(&placed.fixture, &thread);
    placed.register(true);
    let wake = placed.woken(&thread, "k2");
    assert_eq!((wake["state"].as_str(), wake["reason"].as_str()), (Some("failed"), Some("place_changed")), "{wake}");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
    let retry = carried(&placed, "run:s1:3:3", placed_in("repo:packages/web", &reference));
    assert_eq!(error_code(&retry).1, "place_changed");

    // Approved again, it goes on in the same thread.
    let again = placed.reference();
    let retry = carried(&placed, "run:s1:4:4", placed_in("repo:packages/web", &again));
    assert_eq!(retry.0, 200, "{retry:?}");
    let over = ended(placed.core(), "run:s1:4:4");
    assert_eq!(over["threadId"], thread.as_str(), "{over}");
    assert!(placed.said(&thread).contains(r#"place={"projectSettings":true}"#), "{}", placed.said(&thread));

    // Rules published since: the role can no longer work there.
    operator(placed.core(), "PUT", "/a2a/roles/writer/execution", json!({
        "providerId": "session-synthetic", "permissionMode": "approval_required",
        "project": { "workingFolder": "published", "deny": ["Bash(rm:*)"], "ask": [] }
    }));
    let wake = placed.woken(&thread, "k3");
    assert_eq!(wake["reason"], "folder_rules_not_applicable", "{wake}");
}

fn thread_of(placed: &Placed, agent: &str) -> String {
    thread(placed.core(), agent)
}

#[test]
fn a_place_changed_between_the_admission_and_the_start_stops_the_attempt() {
    let mut placed = Placed::new("place-queued", &[("GRIMOIRE_CORE_A2A", "0")]);
    let reference = placed.reference();
    let (status, answer) = placed.attempt("run:s1:1:1", "free", "[launch]", placed_in("repo:.", &reference), json!({}));
    assert_eq!(status, 200, "{answer}");
    placed.register(true);
    placed.fixture.env.retain(|(name, _)| *name != "GRIMOIRE_CORE_A2A");
    placed.restart();
    let over = ended(placed.core(), "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
    assert!(over.to_string().contains("place_changed"), "{over}");
    assert_eq!(over["runs"], json!([]), "{over}");
}

#[test]
fn a_place_is_neither_published_for_a_role_nor_given_to_a_spawned_thread() {
    let placed = Placed::new("place-published", &[]);
    let execution = |folder: &str| json!({ "providerId": "session-synthetic", "permissionMode": "approval_required",
        "project": { "workingFolder": folder, "deny": [], "ask": [] } });
    let publish = |folder: &str| {
        http(placed.core().address, "PUT", "/a2a/roles/developer/execution", TOKEN, Some(execution(folder))).0
    };
    assert_eq!(publish("published"), 200);
    assert_eq!(publish("repo:."), 400);

    let pm = thread(placed.core(), "pm-a");
    let spawned = |folder: &str, operation: &str| {
        let answer = http(placed.core().address, "POST", "/a2a/spawn", TOKEN, Some(json!({
            "operationId": operation, "parentThreadId": pm, "childThreadId": format!("child-{operation}"),
            "childRoleId": "developer", "childName": "Developer", "text": "work", "execution": execution(folder)
        })));
        answer.1.to_string()
    };
    assert!(spawned("repo:.", "op-place").contains("cannot run a thread with these settings"));
    assert!(!spawned("published", "op-vault").contains("cannot run a thread with these settings"));
}

#[test]
fn a_release_build_runs_nothing_in_a_place_whatever_the_environment_says() {
    let placed = Placed::new("place-release", &[("GRIMOIRE_CORE_TEST_AS_RELEASE", "1")]);
    let reference = placed.reference();
    assert_eq!(placed.refused(placed_in("repo:new", &reference), json!({})), "places_not_enabled");
    assert!(!placed.outside.0.join("repo").join("new").exists());
    placed.nothing_was_made();
}

#[test]
fn a_read_only_attempt_makes_no_folder_in_a_place() {
    let placed = Placed::new("place-read-only", &[]);
    let reference = placed.reference();
    let mut execution = placed_in("repo:absent", &reference);
    execution["permissionMode"] = json!("read_only");
    let answer = placed.attempt("refused", "free", "x", execution, json!({}));
    assert_eq!(error_code(&answer).1, "working_folder_unavailable", "{answer:?}");
    assert!(answer.1.to_string().contains("read-only attempt creates nothing"), "{answer:?}");
    assert!(!placed.outside.0.join("repo").join("absent").exists());
    placed.nothing_was_made();
}

/// A Core whose starts can be held between what they read and their admission.
fn pausable(label: &str) -> (Placed, PathBuf) {
    let pause = std::env::temp_dir().join(format!("grimoire-core-pause-{label}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&pause);
    fs::create_dir_all(&pause).unwrap();
    let placed = Placed::new(label, &[("GRIMOIRE_CORE_TEST_PAUSE", &pause.to_string_lossy())]);
    (placed, pause)
}

/// Holds the next start, does `meanwhile` while it is held, and lets it go on.
fn while_starting(pause: &std::path::Path, start: impl FnOnce(), meanwhile: impl FnOnce()) {
    let _ = fs::remove_file(pause.join("reached"));
    fs::write(pause.join("hold"), "").unwrap();
    start();
    wait_for("the start to be held", || pause.join("reached").exists());
    meanwhile();
    fs::remove_file(pause.join("hold")).unwrap();
}

/// Writes a writer role and its agent, with no rules yet.
fn writer(core: &Core) {
    operator(core, "POST", "/roles", json!({ "id": "writer", "name": "writer" }));
    operator(core, "POST", "/agents", json!({ "id": "wr-a", "name": "wr", "projectId": "p1", "roleId": "writer", "status": "active" }));
}

fn forbid(core: &Core) {
    operator(core, "PUT", "/a2a/roles/writer/execution", json!({
        "providerId": "session-synthetic", "permissionMode": "approval_required",
        "project": { "workingFolder": "published", "deny": ["Bash(rm:*)"], "ask": [] }
    }));
}

fn bind(fixture: &Fixture, thread: &str, place: &str, task: &str) {
    fixture.sql(|db| db.execute(
        "INSERT OR REPLACE INTO thread_places (thread_id, place, task_id) VALUES (?1, ?2, ?3)", [thread, place, task]));
}

fn bound_to(fixture: &Fixture, thread: &str) -> String {
    fixture.sql(|db| db.query_row(
        "SELECT place || ' ' || task_id FROM thread_places WHERE thread_id = ?1", [thread], |r| r.get(0)))
}

/// A thread bound to `repo` by a finished attempt of `agent`: (thread, task).
fn bound_thread(placed: &Placed, key: &str, agent: &str) -> (String, String) {
    let reference = placed.reference();
    let (status, answer) = placed.attempt(key, agent, "[launch]", placed_in("repo:.", &reference), json!({}));
    assert_eq!(status, 200, "{answer}");
    let over = ended(placed.core(), key);
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    (over["threadId"].as_str().unwrap().to_owned(), over["taskId"].as_str().unwrap().to_owned())
}

#[test]
fn rules_published_while_a_start_is_under_way_stop_it() {
    let (placed, pause) = pausable("place-late-rules");
    writer(placed.core());
    let reference = placed.reference();
    // An attempt.
    while_starting(&pause, || {
        let (status, answer) = placed.attempt("run:s1:1:1", "wr-a", "[launch]", placed_in("repo:.", &reference), json!({}));
        assert_eq!(status, 200, "{answer}");
    }, || forbid(placed.core()));
    let over = ended(placed.core(), "run:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
    assert!(over.to_string().contains("folder_rules_not_applicable"), "{over}");
    assert_eq!(over["runs"], json!([]), "{over}");

    // A wake.
    operator(placed.core(), "PUT", "/a2a/roles/writer/execution", json!({
        "providerId": "session-synthetic", "permissionMode": "approval_required" }));
    let (thread, _) = bound_thread(&placed, "run:s2:1:1", "wr-a");
    let runs = all_runs(&placed.fixture, &thread);
    while_starting(&pause, || { wake(placed.core(), &thread, "k1", "[launch]"); }, || forbid(placed.core()));
    wait_for_wake(placed.core(), &thread, "k1", "failed");
    assert_eq!(wake_of(placed.core(), &thread, "k1")["reason"], "folder_rules_not_applicable");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_binding_made_while_an_attempt_starts_is_not_overwritten() {
    let (placed, pause) = pausable("place-race-attempt");
    let reference = placed.reference();
    let vault = json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "." });
    // An ordinary attempt and one in a place: another start binds their thread to another place meanwhile.
    for (key, execution) in [("run:s1:1:1", vault), ("run:s2:1:1", placed_in("repo:.", &reference))] {
        let task = format!("attempt of {key}");
        let mut thread = String::new();
        let before: i64 = placed.fixture.count("SELECT COALESCE(MAX(rowid), 0) FROM threads");
        while_starting(&pause, || {
            let (status, answer) = placed.attempt(key, "free", "[launch]", execution, json!({}));
            assert_eq!(status, 200, "{answer}");
        }, || {
            thread = placed.fixture.sql(|db| db.query_row(
                "SELECT id FROM threads WHERE rowid > ?1", [before], |r| r.get(0)));
            bind(&placed.fixture, &thread, "another", &task);
        });
        let over = ended(placed.core(), key);
        assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
        assert!(over.to_string().contains("place_changed"), "{over}");
        assert_eq!(all_runs(&placed.fixture, &thread), 0);
        assert_eq!(bound_to(&placed.fixture, &thread), format!("another {task}"));
    }
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_binding_changed_while_a_wake_starts_is_read_again() {
    let (placed, pause) = pausable("place-race-wake");
    // Bound meanwhile: the wake of an ordinary thread is not run as it was read.
    let plain = talked(&placed.fixture, placed.core(), "qa-a");
    while_starting(&pause, || { wake(placed.core(), &plain, "k1", "hello"); },
        || bind(&placed.fixture, &plain, "repo", "no-such-attempt"));
    wait_for_wake(placed.core(), &plain, "k1", "failed");
    assert_eq!(wake_of(placed.core(), &plain, "k1")["reason"], "not_resumable");
    assert_eq!(all_runs(&placed.fixture, &plain), 1);

    // Bound to another attempt meanwhile: the same.
    let (thread, _) = bound_thread(&placed, "run:s1:1:1", "free");
    let runs = all_runs(&placed.fixture, &thread);
    while_starting(&pause, || { wake(placed.core(), &thread, "k2", "[launch]"); },
        || bind(&placed.fixture, &thread, "repo", "no-such-attempt"));
    wait_for_wake(placed.core(), &thread, "k2", "failed");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_bound_thread_whose_attempt_is_gone_is_not_run_with_anything_else() {
    let placed = Placed::new("place-orphan", &[]);
    // An agent with a profile, so that there is something a wake could wrongly fall back to.
    operator(placed.core(), "POST", "/profiles", json!({ "id": "own", "name": "Own", "providerId": "session-synthetic", "permissionMode": "workspace_write" }));
    operator(placed.core(), "POST", "/roles", json!({ "id": "profiled", "name": "profiled", "defaultProfileId": "own" }));
    operator(placed.core(), "POST", "/agents", json!({ "id": "pr-a", "name": "pr", "projectId": "p1", "roleId": "profiled", "status": "active" }));
    let (thread, _) = bound_thread(&placed, "run:s1:1:1", "pr-a");
    let runs = all_runs(&placed.fixture, &thread);
    bind(&placed.fixture, &thread, "repo", "no-such-attempt");
    let wake = placed.woken(&thread, "k1");
    assert_eq!((wake["state"].as_str(), wake["reason"].as_str()), (Some("failed"), Some("not_resumable")), "{wake}");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
    let held = service(placed.core(), "PUT", &format!("/a2a/threads/{thread}/holds/w1"), Value::Null);
    assert_eq!(error_code(&held), (409, "thread_not_resumable".to_owned()), "{held:?}");
}

#[test]
fn a_start_on_a_bound_thread_that_names_another_folder_is_refused() {
    let mut placed = Placed::new("place-other-folder", &[]);
    let (thread, task) = bound_thread(&placed, "run:s1:1:1", "free");
    let runs = all_runs(&placed.fixture, &thread);
    // Admitted while the thread was not bound, started once it is.
    placed.fixture.env.push(("GRIMOIRE_CORE_A2A", "0".to_owned()));
    placed.restart();
    placed.fixture.sql(|db| db.execute("DELETE FROM thread_places", []));
    let vault = json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write", "workingFolder": "." });
    let (status, answer) = placed.attempt("run:s1:2:2", "free", "[launch]", vault, json!({ "threadId": thread }));
    assert_eq!(status, 200, "{answer}");
    bind(&placed.fixture, &thread, "repo", &task);
    placed.fixture.env.retain(|(name, _)| *name != "GRIMOIRE_CORE_A2A");
    placed.restart();
    let over = ended(placed.core(), "run:s1:2:2");
    assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
    assert!(over.to_string().contains("place_changed"), "{over}");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
}

#[test]
fn a_wake_for_no_attempt_runs_on_a_bound_thread_as_the_attempt_did() {
    let placed = Placed::new("place-notice", &[]);
    operator(placed.core(), "POST", "/roles", json!({ "id": "lead", "name": "lead" }));
    operator(placed.core(), "POST", "/agents", json!({ "id": "lead-a", "name": "lead", "projectId": "p1", "roleId": "lead", "status": "active" }));
    operator(placed.core(), "PUT", "/a2a/roles/lead/policy",
        json!({ "document": { "delegation": { "allowed_roles": ["developer"] } }, "sourceHash": "lead-1" }));
    let (thread, _) = bound_thread(&placed, "run:s1:1:1", "lead-a");
    let runs = all_runs(&placed.fixture, &thread);
    // After the attempt, the thread delegates; the notice of the result wakes it.
    let key = placed.fixture.key_of(&thread);
    let (status, answer) = tool(placed.core(), &key, "delegate",
        json!({ "operationId": "d1", "assigneeAgent": "dev-a", "text": "help [launch] [slow-cancel]" }));
    assert_eq!(status, 200, "{answer}");
    // The developer reports while its turn is open.
    let delegated = answer["task"]["id"].as_str().unwrap().to_owned();
    wait_for("the developer to be working", || state_of(placed.core(), &delegated) == "TASK_STATE_WORKING"
        && placed.fixture.count("SELECT COUNT(*) FROM runs WHERE agent_id = 'dev-a' AND status = 'running'") == 1);
    let dev_thread = placed.fixture.serving("dev-a");
    let dev_key = placed.fixture.key_of(&dev_thread);
    let report = json!({ "operationId": "r1", "taskId": delegated, "state": "TASK_STATE_COMPLETED", "text": "done" });
    let (status, answer) = tool(placed.core(), &dev_key, "report", report);
    assert_eq!(status, 200, "{answer}");
    stop_live_run(&placed.fixture, placed.core(), &dev_thread);
    wait_for("the thread to be told", || runs_in(&placed.fixture, &thread, "completed") > runs);
    let said = placed.said(&thread);
    assert!(said.contains(r#"place={"projectSettings":false}"#) && said.trim_end().ends_with(r"\repo"), "{said}");
}

#[path = "task_service/worktrees.rs"]
mod worktrees;

#[path = "task_service/ceiling.rs"]
mod ceiling;

#[path = "task_service/history.rs"]
mod history;
