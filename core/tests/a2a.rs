//! Phase 2: A2A tasks against the real Core binary, the real scheduler worker and the synthetic ACP
//! provider (which echoes the prompt it was given, so a parent's wake context can be read back).
//! Windows only, like the other tests that start provider processes.
#![cfg(windows)]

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
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("grimoire-core-a2a-{label}-{}-{stamp}", std::process::id()));
        let dir = root.join("Grimoire-next-dev").join("db");
        fs::create_dir_all(&dir).unwrap();
        Self { db: dir.join("core.sqlite"), root }
    }

    fn start(&self) -> Core {
        self.start_with_inbox(None)
    }

    fn start_with_inbox(&self, inbox: Option<SocketAddr>) -> Core {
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
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(inbox) = inbox {
            let token = self.root.join("inbox-token");
            fs::write(&token, "inbox-test-token").unwrap();
            command
                .env("GRIMOIRE_CORE_WORDSTATION_URL", format!("http://{inbox}"))
                .env("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE", token);
        }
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
    fn key_of(&self, thread: &str) -> String {
        let key = format!("{:0>64}", thread.bytes().map(|b| format!("{b:02x}")).collect::<String>());
        let key = key[key.len() - 64..].to_owned();
        self.sql(|db| {
            db.execute(
                "INSERT OR IGNORE INTO grimoire_tool_threads (thread_id, key, context, registered_at) VALUES (?1, ?2, ?3, 0)",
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

#[test]
fn ten_progress_reports_wake_nobody_and_one_completion_wakes_the_parent_once_with_a_compact_context() {
    let fixture = Fixture::new("e2e");
    let core = fixture.start();
    world(&core);
    // The marker that holds the developer's run open sits beyond what the requester is reminded of.
    let brief = format!("build the thing {} [slow-cancel]", "carefully ".repeat(20));
    let (task, pm_thread, pm_key) = delegated(&fixture, &core, "op-1", &brief);
    // The same operation again is the same task.
    let (_, again) = tool(&core, &pm_key, "delegate", json!({ "operationId": "op-1", "assigneeAgent": "dev-a", "text": brief }));
    assert_eq!(again["task"]["id"], task.as_str());

    wait_for("the developer to be working", || state_of(&core, &task) == "TASK_STATE_WORKING");
    assert_eq!((fixture.runs_of("dev-a"), fixture.runs_of("pm-a")), (1, 0));
    let dev_key = fixture.key_of("a2a-dev-a");

    for n in 0..10 {
        let (status, answer) = tool(&core, &dev_key, "report", json!({ "operationId": format!("p{n}"), "taskId": task, "state": "TASK_STATE_WORKING", "text": format!("step {n}") }));
        assert_eq!(status, 200, "{answer}");
    }
    std::thread::sleep(QUIET);
    assert_eq!(fixture.runs_of("pm-a"), 0, "ten progress reports, no parent wake");

    let report = json!({ "operationId": "done", "taskId": task, "state": "TASK_STATE_COMPLETED", "text": "it is built" });
    assert_eq!(tool(&core, &dev_key, "report", report.clone()).0, 200);
    let _ = tool(&core, &dev_key, "report", report);
    wait_for("the parent to be woken", || fixture.runs_of("pm-a") == 1);
    wait_for("the parent's turn to end", || fixture.count("SELECT COUNT(*) FROM runs WHERE agent_id = 'pm-a' AND status = 'completed'") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(fixture.runs_of("pm-a"), 1, "one completion, one parent wake");
    let (run_thread, output): (String, String) =
        fixture.sql(|db| db.query_row("SELECT thread_id, output_text FROM runs WHERE agent_id = 'pm-a'", [], |r| Ok((r.get(0)?, r.get(1)?))));
    assert_eq!(run_thread, pm_thread, "the parent is woken on the thread that delegated");
    assert!(output.contains("completion_notice") && output.contains("it is built") && output.contains(&task), "{output}");
    assert!(output.contains("You asked: build the thing"), "{output}");
    assert!(output.len() < 2_000, "compact context, got {} bytes", output.len());
    assert!(!output.contains("step 3"), "no transcript of the child");

    // After a restart: the same states, and nobody is woken again.
    drop(core);
    let core = fixture.start();
    assert_eq!(state_of(&core, &task), "TASK_STATE_COMPLETED");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.runs_of("pm-a"), 1);
}

#[test]
fn a_thread_key_is_one_agent_and_reaches_only_what_that_agent_may() {
    let fixture = Fixture::new("authz");
    let core = fixture.start();
    world(&core);
    let (task, _, pm_key) = delegated(&fixture, &core, "op-1", "[slow-cancel] work");
    let qa_key = fixture.key_of(&thread(&core, "qa-a"));

    for (path, body) in [
        ("get", json!({ "taskId": task })),
        ("report", json!({ "operationId": "q1", "taskId": task, "state": "TASK_STATE_COMPLETED" })),
        ("cancel", json!({ "taskId": task })),
        ("message", json!({ "taskId": task, "operationId": "q2", "text": "hi" })),
    ] {
        assert_eq!(tool(&core, &qa_key, path, body).0, 403, "{path}");
    }
    assert_eq!(tool(&core, &qa_key, "list", json!({})).1["tasks"].as_array().unwrap().len(), 0);
    // The requester may read but not report.
    assert_eq!(tool(&core, &pm_key, "get", json!({ "taskId": task })).0, 200);
    assert_eq!(tool(&core, &pm_key, "report", json!({ "operationId": "q3", "taskId": task, "state": "TASK_STATE_COMPLETED" })).0, 403);
    // A role the policy does not list, a relationship the caller invents, a thread with no agent,
    // a wrong key, and Core's token where a thread key belongs.
    assert_eq!(tool(&core, &pm_key, "delegate", json!({ "operationId": "q4", "assigneeAgent": "qa-a", "text": "test" })).0, 403);
    let invented = json!({ "operationId": "q5", "assigneeAgent": "dev-a", "text": "x", "rootTaskId": task });
    assert_eq!(tool(&core, &pm_key, "delegate", invented).0, 422);
    let foreign = json!({ "operationId": "q6", "assigneeAgent": "dev-a", "text": "x", "parentTaskId": task });
    assert_eq!(tool(&core, &pm_key, "delegate", foreign).0, 403, "pm does not work on that task, dev does");
    let loose = operator(&core, "POST", "/threads", json!({}))["id"].as_str().unwrap().to_owned();
    assert_eq!(tool(&core, &fixture.key_of(&loose), "list", json!({})).0, 403);
    assert_eq!(tool(&core, &"f".repeat(64), "list", json!({})).0, 401);
    assert_eq!(tool(&core, TOKEN, "list", json!({})).0, 401);
    assert_eq!(http(core.address, "GET", "/a2a/tasks", &pm_key, None).0, 401, "a thread key is not the person");
}

#[test]
fn canceling_a_task_stops_the_run_it_had_already_started() {
    let fixture = Fixture::new("cancel");
    let core = fixture.start();
    world(&core);
    let (task, _, _) = delegated(&fixture, &core, "op-1", "[slow-cancel] long work");
    wait_for("the run to be running", || fixture.count("SELECT COUNT(*) FROM runs WHERE agent_id = 'dev-a' AND status = 'running'") == 1);
    operator(&core, "POST", &format!("/a2a/tasks/{task}/cancel"), json!({}));
    wait_for("the run to be stopped", || fixture.count("SELECT COUNT(*) FROM runs WHERE agent_id = 'dev-a' AND status = 'cancelled'") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(fixture.runs_of("dev-a"), 1, "and it is not started again");
}

/// The rest of the chain (second resume, failure, one notice to the parent) is unit-tested: its
/// backoff is minutes.
#[test]
fn an_agent_that_ends_its_turn_without_reporting_is_resumed_without_waking_the_parent() {
    let fixture = Fixture::new("silent");
    let core = fixture.start();
    world(&core);
    let (task, _, _) = delegated(&fixture, &core, "op-1", "say nothing");
    let deadline = Instant::now() + Duration::from_secs(90);
    while fixture.runs_of("dev-a") < 2 {
        assert!(Instant::now() < deadline, "the silent agent was not resumed");
        std::thread::sleep(Duration::from_millis(500));
    }
    assert_eq!(state_of(&core, &task), "TASK_STATE_WORKING");
    assert_eq!(fixture.runs_of("pm-a"), 0);
}

/// Stands in for the inbox server: records what is posted and accepts it.
fn inbox() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let posted = Arc::new(Mutex::new(Vec::new()));
    let seen = posted.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream);
            let (mut head, mut length) = (String::new(), 0usize);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap_or(0);
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            if head.starts_with("POST /api/v1/items") {
                seen.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
            }
            let answer = r#"{"item":{"id":"itm_1"}}"#;
            let _ = write!(
                reader.get_mut(),
                "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
                answer.len()
            );
        }
    });
    (address, posted)
}

#[test]
fn a_task_waiting_for_input_is_resumed_by_the_answer_and_a_failure_reaches_the_inbox_once() {
    let fixture = Fixture::new("inbox");
    let (address, posted) = inbox();
    let core = fixture.start_with_inbox(Some(address));
    world(&core);
    operator(&core, "PUT", "/a2a/roles/pm/policy", json!({ "document": { "delegation": { "allowed_roles": ["developer"] }, "escalation": { "on_failed": "person" } }, "sourceHash": "pm-2" }));
    let (task, _, _) = delegated(&fixture, &core, "op-1", &format!("ask before you act {} [slow-cancel]", "carefully ".repeat(20)));
    wait_for("the developer to be working", || state_of(&core, &task) == "TASK_STATE_WORKING");
    let dev_key = fixture.key_of("a2a-dev-a");
    let ask = json!({ "operationId": "ask", "taskId": task, "state": "TASK_STATE_INPUT_REQUIRED", "text": "which colour?" });
    assert_eq!(tool(&core, &dev_key, "report", ask).0, 200);
    wait_for("the requester to hear of it", || fixture.runs_of("pm-a") == 1);

    // The answer wakes the assignee again, once its first turn has ended.
    let first: String = fixture.sql(|db| db.query_row("SELECT id FROM runs WHERE agent_id = 'dev-a'", [], |r| r.get(0)));
    operator(&core, "POST", &format!("/runs/{first}/cancel"), json!({}));
    operator(&core, "POST", &format!("/a2a/tasks/{task}/messages"), json!({ "messageId": "answer", "text": "blue" }));
    wait_for("the assignee to be resumed", || fixture.runs_of("dev-a") >= 2);

    let fail = json!({ "operationId": "fail", "taskId": task, "state": "TASK_STATE_WORKING" });
    assert_eq!(tool(&core, &dev_key, "report", fail).0, 200);
    let failed = json!({ "operationId": "gave-up", "taskId": task, "state": "TASK_STATE_FAILED", "text": "no" });
    assert_eq!(tool(&core, &dev_key, "report", failed).0, 200);
    wait_for("the person to be told", || !posted.lock().unwrap().is_empty());
    std::thread::sleep(QUIET);
    let items = posted.lock().unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(items[0].contains(&task), "{}", items[0]);
}
