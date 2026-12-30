use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const WRONG_TOKEN: &str = "1123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TIMEOUT: Duration = Duration::from_secs(5);
const ADVANCE: &str = "/fixtures/runs/synthetic-run/advance";
const STAGES: [&str; 7] = [
    "queued", "starting", "running", "waiting_child", "waiting_human", "finalizing", "completed",
];

struct Core(Child);

impl Drop for Core {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct FixtureDirectory(PathBuf);

impl FixtureDirectory {
    fn new() -> Self {
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        // The clock alone can name two fixtures alike.
        static FIXTURES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "grimoire-core-contract-{}-{}-{}",
            std::process::id(),
            timestamp.as_nanos(),
            FIXTURES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn db_dir(&self) -> PathBuf {
        self.0.join("Grimoire-next-dev").join("db")
    }

    fn command(&self, address: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grimoire-core"));
        command
            .arg(address)
            .env("LOCALAPPDATA", &self.0)
            .env_remove("GRIMOIRE_CORE_TOKEN")
            .env_remove("GRIMOIRE_CORE_EVENT_RETENTION")
            .env_remove("GRIMOIRE_CORE_FIXTURE_DELIVERY_BACKEND")
            .env_remove("GRIMOIRE_CORE_FIXTURE_DELIVERY_FAULTS")
            .env_remove("GRIMOIRE_CORE_FIXTURE_USAGE")
            .env_remove("GRIMOIRE_CORE_CODEX_BIN")
            .env_remove("GRIMOIRE_CORE_CLAUDE_BIN")
            .env_remove("GRIMOIRE_CORE_DB_PATH")
            .env_remove("GRIMOIRE_CORE_ENABLE_AGY_ACP")
            .env_remove("GRIMOIRE_CORE_AGY_BIN")
            .env_remove("GRIMOIRE_CORE_WORK_DIR")
            .env_remove("GRIMOIRE_CORE_WORDSTATION_URL")
            .env_remove("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE");
        command
    }
}

impl Drop for FixtureDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
) -> (u16, Value) {
    request_with_body(address, method, path, token, None)
}

fn request_with_body(
    address: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    write!(stream, "{method} {path} HTTP/1.0\r\nHost: {address}\r\n").unwrap();
    if let Some(token) = token {
        write!(stream, "Authorization: Bearer {token}\r\n").unwrap();
    }
    if let Some(body) = body {
        let body = body.to_string();
        write!(stream, "Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    } else {
        write!(stream, "\r\n").unwrap();
    }
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    let json = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap()
    };
    assert!(!response.contains(TOKEN));
    assert!(!response.contains(WRONG_TOKEN));
    (status, json)
}

fn start_core(directory: &FixtureDirectory, db_path: &Path) -> (Core, SocketAddr) {
    start_core_on(directory, db_path, "127.0.0.1:0")
}

fn start_core_on(directory: &FixtureDirectory, db_path: &Path, address: &str) -> (Core, SocketAddr) {
    start_with_retention(directory, db_path, address, None)
}

fn start_with_retention(
    directory: &FixtureDirectory, db_path: &Path, address: &str, retention: Option<&str>,
) -> (Core, SocketAddr) {
    let mut command = directory.command(address);
    if let Some(retention) = retention {
        command.env("GRIMOIRE_CORE_EVENT_RETENTION", retention);
    }
    spawn_core(command, db_path)
}

fn spawn_core(mut command: Command, db_path: &Path) -> (Core, SocketAddr) {
    let mut core = Core(
        command
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", db_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = core.0.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let _ = sender.send(line);
    });
    let line = receiver.recv_timeout(TIMEOUT).unwrap();
    assert!(!line.contains(TOKEN));
    let address: SocketAddr = line.trim_end().parse().unwrap();
    assert!(address.ip().is_loopback());
    assert_ne!(address.port(), 0);
    (core, address)
}

fn subscribe(address: SocketAddr, cursor: u64, last_event_id: Option<u64>) -> BufReader<TcpStream> {
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
    write!(stream, "GET /events/stream?cursor={cursor} HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {TOKEN}\r\n").unwrap();
    if let Some(last_event_id) = last_event_id {
        write!(stream, "Last-Event-ID: {last_event_id}\r\n").unwrap();
    }
    write!(stream, "\r\n").unwrap();

    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        headers.push_str(&line);
    }
    assert_eq!(headers.split_whitespace().nth(1), Some("200"), "{headers}");
    assert!(headers.contains("content-type: text/event-stream\r\n"));
    assert!(!headers.contains(TOKEN));
    reader
}

fn next_event(reader: &mut BufReader<TcpStream>) -> Option<Value> {
    let mut id = None;
    let mut event_type = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            assert!(id.is_none() && event_type.is_none(), "partial SSE event");
            return None;
        }
        if let Some(value) = line.strip_prefix("id: ") {
            id = Some(value.trim_end().parse::<u64>().unwrap());
        } else if let Some(value) = line.strip_prefix("event: ") {
            event_type = Some(value.trim_end().to_owned());
        } else if let Some(value) = line.strip_prefix("data: ") {
            assert!(!line.contains(TOKEN));
            let event: Value = serde_json::from_str(value).unwrap();
            assert_eq!(id, event["seq"].as_u64());
            assert_eq!(event_type.as_deref(), event["eventType"].as_str());
            let mut separator = String::new();
            reader.read_line(&mut separator).unwrap();
            assert_eq!(separator, "\n");
            return Some(event);
        }
    }
}

fn stop_core(core: &mut Core, address: SocketAddr) {
    assert_eq!(request(address, "POST", "/admin/shutdown", Some(TOKEN)).0, 200);
    assert_eq!(wait_for_exit(core).code(), Some(0));
}

fn wait_for_exit(core: &mut Core) -> std::process::ExitStatus {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = core.0.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < deadline, "Core did not exit within the deadline");
        std::thread::sleep(Duration::from_millis(10));
    }
}

const ROOT: &str = "/fixtures/threads/synthetic-thread";

fn call(address: SocketAddr, method: &str, path: &str) -> (u16, Value) {
    request(address, method, path, Some(TOKEN))
}

fn post(address: SocketAddr, path: &str, body: Value) -> (u16, Value) {
    request_with_body(address, "POST", path, Some(TOKEN), Some(body))
}

fn workflow_fixture() -> (FixtureDirectory, PathBuf) {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db = directory.db_dir().join("workflow.sqlite3");
    (directory, db)
}

fn create_root(address: SocketAddr) {
    assert_eq!(call(address, "POST", "/fixtures/thread-run").0, 201);
}

fn spawn_child(address: SocketAddr, scope: &str, operation: &str) -> (String, String) {
    let (status, child) = post(address, &format!("{scope}/children"), json!({ "operationId": operation }));
    assert_eq!(status, 201);
    (child["thread"]["id"].as_str().unwrap().into(), child["run"]["id"].as_str().unwrap().into())
}

fn ask(address: SocketAddr, operation: &str) -> String {
    let (status, question) = post(address, &format!("{ROOT}/inbox"), json!({
        "operationId": operation, "question": "Proceed with the fixture?"
    }));
    assert_eq!(status, 201);
    assert_eq!(question["revision"], 1);
    assert_eq!(question["status"], "open");
    question["externalId"].as_str().unwrap().to_owned()
}

fn answer(address: SocketAddr, id: &str, operation: &str) -> (u16, Value) {
    post(address, &format!("{ROOT}/inbox/{id}/answer"), json!({
        "operationId": operation, "expectedRevision": 1, "answer": "Proceed."
    }))
}

fn deliveries(address: SocketAddr) -> Vec<Value> {
    let (status, rows) = call(address, "GET", &format!("{ROOT}/deliveries"));
    assert_eq!(status, 200);
    rows.as_array().unwrap().clone()
}

fn wait_for_delivery(address: SocketAddr, subject: &str, result: &str) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let rows = deliveries(address);
        if let Some(intent) = rows.iter().find(|row| row["subjectId"] == subject && row["lastResult"] == result) {
            return intent.clone();
        }
        assert!(Instant::now() < deadline, "waiting for {result}, got {rows:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn child_completion_is_atomic_and_notifies_parent_once_across_restart() {
    let (directory, db_path) = workflow_fixture();
    let (core, address) = start_core(&directory, &db_path);
    create_root(address);
    let (child, run) = spawn_child(address, ROOT, "spawn-child");
    let (status, replayed) = post(address, &format!("{ROOT}/children"), json!({ "operationId": "spawn-child" }));
    assert_eq!(status, 200);
    assert_eq!(replayed["thread"], json!({ "id": child, "parentThreadId": "synthetic-thread" }));
    let advance = format!("{ROOT}/children/{run}/advance");
    let complete = format!("{ROOT}/children/{run}/complete");
    let operation = json!({ "operationId": "complete-child" });
    assert_eq!(post(address, &complete, operation.clone()).0, 409);
    for stage in &STAGES[1..6] {
        assert_eq!(call(address, "POST", &advance).1["status"], *stage);
    }
    assert_eq!(call(address, "POST", &advance).1["status"], "finalizing");

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_child_event BEFORE INSERT ON durable_events
         WHEN NEW.event_type = 'run_status_changed'
         BEGIN SELECT RAISE(ABORT, 'fixture event failure'); END;",
    ).unwrap();
    assert_eq!(post(address, &complete, operation.clone()).0, 500);
    assert!(deliveries(address).is_empty());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM runs WHERE status = 'finalizing'"), 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events"), 7);
    db.execute_batch("DROP TRIGGER refuse_child_event").unwrap();
    assert_eq!(post(address, &complete, operation.clone()).1["status"], "completed");
    drop(core);

    let (_core, address) = start_core(&directory, &db_path);
    assert_eq!(post(address, &complete, operation).0, 200);
    assert_eq!(post(address, &complete, json!({ "operationId": "complete-retry" })).0, 200);
    let deadline = Instant::now() + TIMEOUT;
    let intent = loop {
        let rows = deliveries(address);
        assert_eq!(rows.len(), 1);
        if rows[0]["status"] == "delivered" {
            break rows[0].clone();
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(intent["kind"], "child_completed");
    assert_eq!(intent["subjectId"], child);
    assert_eq!(intent["attempts"], 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM delivery_receipts"), 1);
    let mut replay = subscribe(address, 7, None);
    let completed = next_event(&mut replay).unwrap();
    assert_eq!(completed["payload"]["status"], "completed");
    assert_eq!(completed["payload"]["deliveryId"], intent["id"]);
    let notified = next_event(&mut replay).unwrap();
    assert_eq!(notified["eventType"], "thread_delivery_received");
    assert_eq!(notified["threadId"], "synthetic-thread");
    assert_eq!(notified["payload"]["deliveryId"], intent["id"]);
    assert_eq!(call(address, "GET", "/events?cursor=9").1["events"], json!([]));
}

#[test]
fn inbox_accepts_one_concurrent_answer_and_retains_its_delivery() {
    let (directory, db_path) = workflow_fixture();
    let (core, address) = start_core(&directory, &db_path);
    create_root(address);
    let id = ask(address, "ask-once");
    let inbox = format!("{ROOT}/inbox");
    let (status, repeated) = post(address, &inbox, json!({
        "operationId": "ask-once", "question": "Proceed with the fixture?"
    }));
    assert_eq!(status, 200);
    assert_eq!(repeated["externalId"], id);
    assert_eq!(post(address, &inbox, json!({
        "operationId": "ask-once", "question": "Different question"
    })).0, 409);
    assert_eq!(call(address, "GET", &inbox).1.as_array().unwrap().len(), 1);

    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_answer_intent BEFORE INSERT ON delivery_journal
         BEGIN SELECT RAISE(ABORT, 'fixture journal failure'); END;",
    ).unwrap();
    assert_eq!(answer(address, &id, "answer-a").0, 500);
    assert_eq!(call(address, "GET", &inbox).1[0]["revision"], 1);
    assert!(deliveries(address).is_empty());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events"), 2);
    db.execute_batch("DROP TRIGGER refuse_answer_intent").unwrap();

    let barrier = std::sync::Barrier::new(2);
    let answers = std::thread::scope(|scope| {
        let attempts = ["answer-a", "answer-b"].map(|operation| {
            let id = &id;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                (operation, answer(address, id, operation))
            })
        });
        attempts.map(|attempt| attempt.join().unwrap())
    });
    let mut codes = answers.each_ref().map(|(_, (status, _))| *status);
    codes.sort_unstable();
    assert_eq!(codes, [200, 409]);
    let (winner, (_, accepted)) = answers.iter().find(|(_, (status, _))| *status == 200).unwrap();
    assert_eq!(accepted["revision"], 2);
    assert_eq!(accepted["status"], "answered");
    drop(core);

    let (_core, address) = start_core(&directory, &db_path);
    assert_eq!(answer(address, &id, winner), (200, accepted.clone()));
    assert_eq!(call(address, "GET", &inbox).1, json!([accepted]));
    let rows = deliveries(address);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["subjectId"], id);
    assert_eq!(rows[0]["kind"], "inbox_answered");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events WHERE event_type = 'inbox_answer_accepted'"), 1);
}

#[test]
fn synthetic_delivery_retries_safe_failures_and_never_resends_unknown_writes() {
    let (directory, db_path) = workflow_fixture();
    let mut command = directory.command("127.0.0.1:0");
    command.env("GRIMOIRE_CORE_FIXTURE_DELIVERY_BACKEND", "synthetic")
        .env("GRIMOIRE_CORE_FIXTURE_DELIVERY_FAULTS", "read_timeout,timeout,500,network_drop_after_write,conflict");
    let (core, address) = spawn_core(command, &db_path);
    create_root(address);
    let uncertain = ask(address, "ask-uncertain");
    assert_eq!(answer(address, &uncertain, "answer-uncertain").0, 200);
    let unknown = wait_for_delivery(address, &uncertain, "network_drop_after_write");
    assert_eq!(unknown["status"], "unknown");
    assert_eq!(unknown["attempts"], 3);
    let conflicted = ask(address, "ask-conflict");
    assert_eq!(answer(address, &conflicted, "answer-conflict").0, 200);
    let rejected = wait_for_delivery(address, &conflicted, "conflict");
    assert_eq!(rejected["status"], "failed");
    assert_eq!(rejected["attempts"], 1);

    let db = Connection::open(&db_path).unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM delivery_receipts WHERE queryable = 0"), 1);
    drop(core);
    let mut command = directory.command("127.0.0.1:0");
    command.env("GRIMOIRE_CORE_FIXTURE_DELIVERY_BACKEND", "synthetic")
        .env("GRIMOIRE_CORE_FIXTURE_DELIVERY_FAULTS", "read_timeout,timeout,500");
    let (_core, address) = spawn_core(command, &db_path);
    let recoverable = ask(address, "ask-retry");
    assert_eq!(answer(address, &recoverable, "answer-retry").0, 200);
    let delivered = wait_for_delivery(address, &recoverable, "acknowledged");
    assert_eq!(delivered["status"], "delivered");
    assert_eq!(delivered["attempts"], 3);
    assert_eq!(deliveries(address), vec![unknown, rejected, delivered]);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM delivery_receipts"), 2);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events WHERE event_type = 'thread_delivery_received'"), 1);
}

#[test]
fn restart_reconciles_a_committed_receipt_when_core_could_not_record_the_ack() {
    let (directory, db_path) = workflow_fixture();
    let (core, address) = start_core(&directory, &db_path);
    create_root(address);
    let id = ask(address, "ask-before-restart");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_delivery_ack BEFORE UPDATE ON delivery_journal
         WHEN NEW.status = 'delivered'
         BEGIN SELECT RAISE(ABORT, 'fixture ack failure'); END;",
    ).unwrap();
    assert_eq!(answer(address, &id, "answer-before-restart").0, 200);
    let deadline = Instant::now() + TIMEOUT;
    while count(&db, "SELECT COUNT(*) FROM delivery_receipts") == 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let claimed = deliveries(address).pop().unwrap();
    assert_eq!(claimed["status"], "unknown");
    assert_eq!(claimed["lastResult"], "in_flight");
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events WHERE event_type = 'thread_delivery_received'"), 0);
    drop(core);
    db.execute_batch("DROP TRIGGER refuse_delivery_ack").unwrap();

    let (_core, address) = start_core(&directory, &db_path);
    let delivered = wait_for_delivery(address, &id, "receipt_confirmed");
    assert_eq!(delivered["id"], claimed["id"]);
    assert_eq!(delivered["status"], "delivered");
    assert_eq!(delivered["attempts"], 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM delivery_receipts"), 1);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM durable_events WHERE event_type = 'thread_delivery_received'"), 1);
}

#[test]
fn workflow_routes_enforce_authentication_scope_limits_and_secret_protection() {
    let (directory, db_path) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db_path);
    create_root(address);
    for (method, suffix) in [
        ("POST", "children"), ("POST", "children/missing/advance"), ("POST", "children/missing/complete"),
        ("GET", "inbox"), ("POST", "inbox"), ("POST", "inbox/missing/answer"), ("GET", "deliveries"),
    ] {
        for token in [None, Some(WRONG_TOKEN)] {
            assert_eq!(request(address, method, &format!("{ROOT}/{suffix}"), token).0, 401);
        }
    }
    assert_eq!(post(address, "/fixtures/threads/missing/children", json!({ "operationId": "absent" })).0, 404);
    let (child, run) = spawn_child(address, ROOT, "spawn-first");
    let sibling = spawn_child(address, ROOT, "spawn-second").0;
    let child_scope = format!("/fixtures/threads/{child}");
    let sibling_scope = format!("/fixtures/threads/{sibling}");
    assert_eq!(post(address, &format!("{sibling_scope}/children/{run}/complete"), json!({ "operationId": "steal" })).0, 404);
    assert_eq!(call(address, "POST", &format!("{sibling_scope}/children/{run}/advance")).0, 404);
    assert_eq!(post(address, &format!("{sibling_scope}/children"), json!({ "operationId": "spawn-first" })).0, 409);
    let grandchild = spawn_child(address, &child_scope, "spawn-grandchild").0;
    assert_eq!(post(address, &format!("/fixtures/threads/{grandchild}/children"), json!({ "operationId": "too-deep" })).0, 409);
    spawn_child(address, ROOT, "spawn-third");
    spawn_child(address, ROOT, "spawn-fourth");
    assert_eq!(post(address, &format!("{ROOT}/children"), json!({ "operationId": "too-many" })).0, 409);

    let id = ask(address, "ask-scoped");
    assert_eq!(post(address, &format!("{sibling_scope}/inbox/{id}/answer"), json!({
        "operationId": "answer-wrong-scope", "expectedRevision": 1, "answer": "No"
    })).0, 404);
    assert_eq!(post(address, &format!("{ROOT}/inbox/{id}/answer"), json!({
        "operationId": "answer-secret", "expectedRevision": 1, "answer": TOKEN
    })).0, 400);
    assert_eq!(post(address, &format!("{ROOT}/inbox"), json!({
        "operationId": TOKEN, "question": "Secret identifier"
    })).0, 400);
    assert_eq!(post(address, &format!("{ROOT}/inbox"), json!({
        "operationId": "secret", "question": format!("Bearer {TOKEN}")
    })).0, 400);
    assert_eq!(call(address, "GET", &format!("{ROOT}/inbox")).1[0]["revision"], 1);
    stop_core(&mut core, address);
    let mut stderr = String::new();
    core.0.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();
    let bytes = fs::read(db_path).unwrap();
    for secret in [TOKEN, WRONG_TOKEN] {
        assert!(!stderr.contains(secret));
        assert!(!bytes.windows(secret.len()).any(|window| window == secret.as_bytes()));
    }
}

#[test]
fn fixture_stages_and_events_persist_across_restart() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (core, address) = start_core(&directory, &db_path);
    let call = |method, path| request(address, method, path, Some(TOKEN));
    assert_eq!(call("GET", "/snapshot"), (200, json!({
        "threads": [], "runs": [], "watermark": 0, "minRetainedSeq": 0,
    })));
    assert_eq!(call("POST", "/fixtures/runs/missing/advance").0, 404);
    assert_eq!(call("POST", "/fixtures/thread-run").0, 201);
    for (index, stage) in STAGES.into_iter().enumerate() {
        if index > 0 {
            let (status, run) = call("POST", ADVANCE);
            assert_eq!(status, 200);
            assert_eq!(run["status"], stage);
        }
        assert_eq!(call("POST", "/fixtures/thread-run").0, 200);
        let (status, snapshot) = call("GET", "/snapshot");
        assert_eq!(status, 200);
        assert_eq!(snapshot["threads"], json!([{"id": "synthetic-thread"}]));
        assert_eq!(snapshot["runs"][0]["status"], stage);
        assert_eq!(snapshot["watermark"], index + 1);
    }
    assert_eq!(call("POST", ADVANCE).1["status"], "completed");
    let snapshot = call("GET", "/snapshot");
    let catch_up = call("GET", "/events?cursor=0");
    assert_eq!(catch_up.0, 200);
    let events = catch_up.1["events"].as_array().unwrap();
    assert_eq!(events.len(), 7);
    for (index, (event, stage)) in events.iter().zip(STAGES).enumerate() {
        assert_eq!(event["seq"], index + 1);
        assert_eq!(event["eventType"], if index == 0 { "thread_run_created" } else { "run_status_changed" });
        assert_eq!(event["payload"]["status"], stage);
        assert_eq!(event["threadId"], "synthetic-thread");
        assert_eq!(event["runId"], "synthetic-run");
        assert!(event["createdAtMs"].as_i64().unwrap() > 0);
    }
    drop(core);

    let (_restarted, address) = start_core(&directory, &db_path);
    assert_eq!(request(address, "GET", "/snapshot", Some(TOKEN)), snapshot);
    assert_eq!(request(address, "GET", "/events?cursor=0", Some(TOKEN)), catch_up);
}

#[test]
fn pre_event_fixture_database_remains_readable_and_can_advance() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    Connection::open(&db_path).unwrap().execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY NOT NULL);
         CREATE TABLE runs (id TEXT PRIMARY KEY NOT NULL, thread_id TEXT NOT NULL REFERENCES threads(id));
         INSERT INTO threads (id) VALUES ('synthetic-thread');
         INSERT INTO runs (id, thread_id) VALUES ('synthetic-run', 'synthetic-thread');",
    ).unwrap();

    let (_core, address) = start_core(&directory, &db_path);
    let call = |method, path| request(address, method, path, Some(TOKEN));
    assert_eq!(call("POST", "/fixtures/thread-run"), call("GET", "/runs/synthetic-run"));
    let snapshot = call("GET", "/snapshot").1;
    assert_eq!(snapshot["watermark"], 0);
    assert_eq!(snapshot["runs"][0]["status"], "queued");
    assert_eq!(call("POST", ADVANCE).1["status"], "starting");
    let catch_up = call("GET", "/events?cursor=0").1;
    assert_eq!(catch_up["watermark"], 1);
    assert_eq!(catch_up["events"][0]["eventType"], "run_status_changed");
}

#[test]
fn rolled_back_state_and_events_are_absent_from_database_and_live_stream() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (mut core, address) = start_core(&directory, &db_path);
    let call = |method, path| request(address, method, path, Some(TOKEN));
    let mut stream = subscribe(address, 0, None);
    let connection = Connection::open(&db_path).unwrap();
    let fail_after_insert = || connection.execute_batch(
        "CREATE TRIGGER reject_window_update BEFORE UPDATE ON durable_event_window
        BEGIN SELECT RAISE(ABORT, 'synthetic failure after event insertion'); END;",
    ).unwrap();
    let remove_failure = || connection.execute_batch("DROP TRIGGER reject_window_update").unwrap();
    let count_events = || connection.query_row(
        "SELECT COUNT(*) FROM durable_events", [], |row| row.get::<_, i64>(0),
    ).unwrap();

    let empty = call("GET", "/snapshot");
    fail_after_insert();
    assert_eq!(call("POST", "/fixtures/thread-run").0, 500);
    assert_eq!(count_events(), 0);
    assert_eq!(call("GET", "/snapshot"), empty);
    remove_failure();
    assert_eq!(call("POST", "/fixtures/thread-run").0, 201);

    let queued = call("GET", "/snapshot");
    fail_after_insert();
    assert_eq!(call("POST", ADVANCE).0, 500);
    assert_eq!(count_events(), 1);
    assert_eq!(call("GET", "/snapshot"), queued);
    remove_failure();
    assert_eq!(call("POST", ADVANCE).0, 200);
    assert_eq!(call("POST", ADVANCE).0, 200);

    let catch_up = call("GET", "/events?cursor=0").1;
    let events = catch_up["events"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    for event in events {
        assert_eq!(next_event(&mut stream).as_ref(), Some(event));
    }
    stop_core(&mut core, address);
    assert_eq!(next_event(&mut stream), None);
}

#[test]
fn reconnect_replays_then_delivers_live_once_for_each_subscriber() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (mut core, address) = start_with_retention(&directory, &db_path, "127.0.0.1:0", Some("2"));
    let call = |method, path| request(address, method, path, Some(TOKEN));
    let mut disconnected = subscribe(address, 0, None);
    assert_eq!(call("POST", "/fixtures/thread-run").0, 201);
    let cursor = next_event(&mut disconnected).unwrap()["seq"].as_u64().unwrap();
    drop(disconnected);
    assert_eq!(call("POST", ADVANCE).0, 200);

    let mut earlier = subscribe(address, 0, None);
    let mut resumed = subscribe(address, 0, Some(cursor));
    let catch_up = call("GET", "/events?cursor=1");
    assert_eq!(catch_up.0, 200);
    assert_eq!(catch_up.1["events"].as_array().unwrap().len(), 1);
    for _ in 2..7 {
        assert_eq!(call("POST", ADVANCE).0, 200);
    }
    assert_eq!(next_event(&mut earlier).unwrap()["seq"], 1);
    for (index, stage) in STAGES.into_iter().enumerate().skip(1) {
        let event = next_event(&mut earlier).unwrap();
        assert_eq!(event["seq"], index + 1);
        assert_eq!(event["payload"]["status"], stage);
        assert_eq!(next_event(&mut resumed), Some(event));
    }
    stop_core(&mut core, address);
    assert_eq!(next_event(&mut earlier), None);
    assert_eq!(next_event(&mut resumed), None);
}

#[test]
fn stale_and_future_cursors_resync_from_a_persistent_retention_window() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (core, address) = start_with_retention(&directory, &db_path, "127.0.0.1:0", Some("2"));
    let call = |method, path| request(address, method, path, Some(TOKEN));
    assert_eq!(call("POST", "/fixtures/thread-run").0, 201);
    for _ in 0..3 {
        assert_eq!(call("POST", ADVANCE).0, 200);
    }
    let snapshot = call("GET", "/snapshot");
    drop(core);

    // Increasing the limit after restart cannot restore the already-pruned history.
    let (_core, address) = start_core(&directory, &db_path);
    let call = |method, path: &str| request(address, method, path, Some(TOKEN));
    for base in ["/events", "/events/stream"] {
        for (cursor, reason) in [(1, "cursor_before_retention"), (5, "cursor_ahead_of_watermark")] {
            assert_eq!(call("GET", &format!("{base}?cursor={cursor}")), (410, json!({
                "error": "resync_required", "reason": reason, "minRetainedSeq": 3, "watermark": 4,
            })));
        }
    }
    let boundary = call("GET", "/events?cursor=2");
    assert_eq!(boundary.0, 200);
    let events = boundary.1["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!((events[0]["seq"].as_u64(), events[1]["seq"].as_u64()), (Some(3), Some(4)));
    assert_eq!(call("GET", "/snapshot"), snapshot);
    assert_eq!(snapshot.1["runs"][0]["status"], "waiting_child");
    let watermark = snapshot.1["watermark"].as_u64().unwrap();
    assert_eq!(call("GET", "/events?cursor=4").1["events"], json!([]));
    let mut stream = subscribe(address, watermark, None);
    assert_eq!(call("POST", ADVANCE).0, 200);
    let event = next_event(&mut stream).unwrap();
    assert_eq!(event["seq"], watermark + 1);
    assert_eq!(event["payload"]["status"], "waiting_human");
}

#[test]
fn event_and_snapshot_routes_reject_unauthorized_requests_without_leaking_tokens() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (mut core, address) = start_core(&directory, &db_path);
    for (method, path) in [
        ("GET", "/snapshot"),
        ("GET", "/events?cursor=0"),
        ("GET", "/events/stream?cursor=0"),
        ("POST", ADVANCE),
    ] {
        for token in [None, Some(WRONG_TOKEN)] {
            assert_eq!(request(address, method, path, token), (401, Value::Null));
        }
    }
    for path in ["/events?cursor=bogus", "/events/stream?cursor=0&cursor=1"] {
        assert_eq!(request(address, "GET", path, Some(TOKEN)).0, 400);
    }
    stop_core(&mut core, address);
    let stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(!stderr.contains(TOKEN));
    assert!(!stderr.contains(WRONG_TOKEN));
}

#[test]
fn invalid_retention_refuses_to_start_without_writing_the_database() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    for retention in ["0", "-1", "", "invalid", "9223372036854775808"] {
        let output = directory.command("127.0.0.1:0")
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &db_path)
            .env("GRIMOIRE_CORE_EVENT_RETENTION", retention)
            .output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("GRIMOIRE_CORE_EVENT_RETENTION"));
        assert!(!db_path.exists());
    }
}

#[test]
fn authenticated_health_and_persistent_synthetic_thread_run() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let (core, address) = start_core(&directory, &db_path);

    for (method, path) in [
        ("GET", "/health/live"),
        ("GET", "/health/ready"),
        ("POST", "/fixtures/thread-run"),
        ("GET", "/runs/synthetic-run"),
    ] {
        assert_eq!(request(address, method, path, None).0, 401);
        assert_eq!(request(address, method, path, Some(WRONG_TOKEN)).0, 401);
    }

    let call = |method, path| request(address, method, path, Some(TOKEN));
    assert_eq!(
        call("GET", "/health/live"),
        (200, json!({"status": "live"}))
    );
    assert_eq!(
        call("GET", "/health/ready"),
        (200, json!({"status": "ready"}))
    );
    assert_eq!(call("GET", "/runs/synthetic-run").0, 404);
    let (status, fixture) = call("POST", "/fixtures/thread-run");
    assert_eq!(status, 201);
    assert_eq!(
        fixture,
        json!({
            "thread": {"id": "synthetic-thread"},
            "run": {"id": "synthetic-run", "threadId": "synthetic-thread"}
        }),
    );
    assert_eq!(call("GET", "/runs/synthetic-run"), (200, fixture.clone()));
    assert_eq!(call("POST", "/fixtures/thread-run"), (200, fixture.clone()));
    assert_eq!(call("GET", "/runs/unknown").0, 404);
    drop(core);

    let (restarted, address) = start_core(&directory, &db_path);
    let call = |method, path| request(address, method, path, Some(TOKEN));
    assert_eq!(call("GET", "/runs/synthetic-run"), (200, fixture.clone()));
    assert_eq!(call("POST", "/fixtures/thread-run"), (200, fixture));
    drop(restarted);

    let connection = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    let counts: (i64, i64) = connection
        .query_row(
            "SELECT (SELECT count(*) FROM threads), (SELECT count(*) FROM runs)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, 1));
}

#[test]
fn refuses_missing_or_relative_database_path() {
    let directory = FixtureDirectory::new();
    for path in [None, Some("fixture.sqlite3")] {
        let mut command = directory.command("127.0.0.1:0");
        command.env("GRIMOIRE_CORE_TOKEN", TOKEN);
        if let Some(path) = path {
            command.env("GRIMOIRE_CORE_DB_PATH", path);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("GRIMOIRE_CORE_DB_PATH"));
    }
}

fn assert_database_path_rejected(directory: &FixtureDirectory, path: &Path) {
    let mut core = Core(
        directory
            .command("127.0.0.1:0")
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = core.0.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "core started for {path:?}");
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = std::io::read_to_string(core.0.stdout.take().unwrap()).unwrap();
    let stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(!status.success());
    assert!(stdout.is_empty());
    assert!(stderr.contains("GRIMOIRE_CORE_DB_PATH"), "{stderr}");
}

fn assert_no_database_writes(directory: &FixtureDirectory, path: &Path, target: &Path) {
    assert_database_path_rejected(directory, path);
    assert!(!target.exists());

    drop(Connection::open(target).unwrap());
    let original = fs::read(target).unwrap();
    assert_database_path_rejected(directory, path);
    assert_eq!(fs::read(target).unwrap(), original);
}

#[test]
fn refuses_external_nested_and_traversal_paths_before_writing() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    let nested = db.join("nested");
    let sibling = db.with_file_name("db-other");
    fs::create_dir_all(&nested).unwrap();
    fs::create_dir(&sibling).unwrap();
    for target in [
        directory.0.join("external.sqlite3"),
        nested.join("nested.sqlite3"),
        sibling.join("sibling.sqlite3"),
    ] {
        assert_no_database_writes(&directory, &target, &target);
    }
    assert_no_database_writes(
        &directory,
        &nested.join("..").join("traversal.sqlite3"),
        &db.join("traversal.sqlite3"),
    );
}

#[cfg(windows)]
#[test]
fn refuses_windows_database_path_aliases_before_writing() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let verbatim = fs::canonicalize(&db).unwrap().join("verbatim.sqlite3");
    assert_no_database_writes(&directory, &verbatim, &db.join("verbatim.sqlite3"));
    assert_no_database_writes(
        &directory,
        &db.join("trailing-dot.sqlite3."),
        &db.join("trailing-dot.sqlite3"),
    );
    assert_no_database_writes(
        &directory,
        &db.join("stream.sqlite3::$DATA"),
        &db.join("stream.sqlite3"),
    );
}

#[cfg(windows)]
fn link_directory(path: &Path, target: &Path) {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "New-Item -ErrorAction Stop -ItemType Junction -Path $env:TEST_JUNCTION -Target $env:TEST_JUNCTION_TARGET",
        ])
        .env("TEST_JUNCTION", path)
        .env("TEST_JUNCTION_TARGET", target)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
fn link_directory(path: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[test]
fn refuses_linked_database_directory_or_development_root_before_writing() {
    for link_root in [false, true] {
        let directory = FixtureDirectory::new();
        let db = directory.db_dir();
        let outside = directory.0.join("outside");
        let (link, target_dir) = if link_root {
            (db.parent().unwrap(), outside.join("db"))
        } else {
            (db.as_path(), outside.clone())
        };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        fs::create_dir_all(&target_dir).unwrap();
        link_directory(link, &outside);
        assert_no_database_writes(
            &directory,
            &db.join("fixture.sqlite3"),
            &target_dir.join("fixture.sqlite3"),
        );
    }
}

#[test]
fn refuses_hard_linked_database_and_sidecar_before_writing() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let outside = directory.0.join("external.sqlite3");
    drop(Connection::open(&outside).unwrap());
    let original = fs::read(&outside).unwrap();
    let path = db.join("fixture.sqlite3");

    fs::hard_link(&outside, &path).unwrap();
    assert_database_path_rejected(&directory, &path);
    assert_eq!(fs::read(&outside).unwrap(), original);
    fs::remove_file(&path).unwrap();

    let journal = db.join("fixture.sqlite3-journal");
    fs::hard_link(&outside, &journal).unwrap();
    assert_database_path_rejected(&directory, &path);
    assert!(!path.exists());
    assert_eq!(fs::read(&outside).unwrap(), original);
    assert_eq!(fs::read(&journal).unwrap(), original);
}

#[test]
fn refuses_non_loopback_and_invalid_arguments_without_logging_token() {
    let directory = FixtureDirectory::new();
    for args in [
        vec!["0.0.0.0:0"],
        vec!["[::]:0"],
        vec!["127.0.0.2:0"],
        vec!["localhost:0"],
        vec!["127.0.0.1:65536"],
        vec!["127.0.0.1:0", TOKEN],
    ] {
        let output = directory
            .command(args[0])
            .args(&args[1..])
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("explicit loopback address and port"));
        assert!(!stderr.contains(TOKEN));
    }
}

#[test]
fn refuses_occupied_port_without_opening_database_or_logging_token() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    let occupied = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut core = Core(
        directory
            .command(&occupied.local_addr().unwrap().to_string())
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &db_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    assert!(!wait_for_exit(&mut core).success());
    let stdout = std::io::read_to_string(core.0.stdout.take().unwrap()).unwrap();
    let stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(stdout.is_empty());
    assert!(stderr.contains("Could not bind the loopback listener."));
    assert!(!stderr.contains(TOKEN));
    assert!(!db_path.exists());
}

#[test]
fn authenticated_shutdown_exits_successfully_and_releases_fixed_port() {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db_path = directory.db_dir().join("fixture.sqlite3");
    for host in ["127.0.0.1", "[::1]"] {
        let probe = TcpListener::bind(format!("{host}:0")).unwrap();
        let expected = probe.local_addr().unwrap();
        drop(probe);
        let (mut core, address) = start_core_on(&directory, &db_path, &expected.to_string());
        assert_eq!(address, expected);
        for token in [None, Some(WRONG_TOKEN)] {
            assert_eq!(request(address, "POST", "/admin/shutdown", token).0, 401);
            assert!(core.0.try_wait().unwrap().is_none());
        }
        assert_eq!(
            request(address, "POST", "/admin/shutdown", Some(TOKEN)),
            (200, json!({"status": "shutting_down"}))
        );
        assert_eq!(wait_for_exit(&mut core).code(), Some(0));
        assert!(TcpListener::bind(address).is_ok(), "Core port was not released");
    }
}

#[test]
fn refuses_missing_empty_and_malformed_auth_configuration() {
    let directory = FixtureDirectory::new();
    for token in [None, Some(""), Some("invalid-secret")] {
        let mut command = directory.command("127.0.0.1:0");
        if let Some(token) = token {
            command.env("GRIMOIRE_CORE_TOKEN", token);
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("GRIMOIRE_CORE_TOKEN"));
        assert!(!stderr.contains("invalid-secret"));
    }
}

struct NonOwnedPeer(Child);

impl NonOwnedPeer {
    fn spawn() -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grimoire-core"));
        command
            .arg("--synthetic-leaf")
            .env_remove("GRIMOIRE_CORE_TOKEN")
            .env_remove("GRIMOIRE_CORE_DB_PATH")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Self(command.spawn().unwrap())
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn assert_alive(&mut self) {
        assert!(
            self.0.try_wait().unwrap().is_none(),
            "Non-owned peer process exited unexpectedly"
        );
        #[cfg(windows)]
        assert!(
            is_process_alive(self.pid()),
            "Non-owned peer process is not alive"
        );
    }
}

impl Drop for NonOwnedPeer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(windows)]
fn is_process_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let mut exit_code = 0u32;
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    unsafe {
        CloseHandle(handle);
    }
    ok != 0 && exit_code == STILL_ACTIVE as u32
}

#[cfg(windows)]
fn wait_until_process_exits(pid: u32) {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if !is_process_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("Owned process {pid} was still alive after timeout");
}

#[cfg(windows)]
fn spawn_owned_process(address: SocketAddr) -> (String, u32, u32) {
    let (status, body) = call(address, "POST", "/fixtures/processes");
    assert_eq!(status, 201);
    let id = body["id"].as_str().unwrap().to_owned();
    let child_pid = body["childPid"].as_u64().unwrap() as u32;
    let grandchild_pid = body["grandchildPid"].as_u64().unwrap() as u32;
    assert_ne!(child_pid, 0);
    assert_ne!(grandchild_pid, 0);
    assert_ne!(child_pid, grandchild_pid);
    assert!(is_process_alive(child_pid), "Child process did not start");
    assert!(
        is_process_alive(grandchild_pid),
        "Grandchild process did not start"
    );
    (id, child_pid, grandchild_pid)
}

#[cfg(windows)]
fn read_handle_diagnostics(address: SocketAddr) -> (u32, u64) {
    let (status, body) = call(address, "GET", "/fixtures/diagnostics/handles");
    assert_eq!(status, 200);
    (
        body["handleCount"].as_u64().unwrap() as u32,
        body["activeJobs"].as_u64().unwrap(),
    )
}

#[cfg(windows)]
#[test]
fn cancel_reclaims_owned_child_and_grandchild_without_touching_non_owned_peer() {
    let (directory, db) = workflow_fixture();
    let mut peer = NonOwnedPeer::spawn();
    let (mut core, address) = start_core(&directory, &db);

    let (id1, child1, grandchild1) = spawn_owned_process(address);
    let (id2, child2, grandchild2) = spawn_owned_process(address);
    assert_eq!(read_handle_diagnostics(address).1, 2);

    let (status, cancelled) = call(address, "POST", &format!("/fixtures/processes/{id1}/cancel"));
    assert_eq!(status, 200);
    assert_eq!(cancelled, json!({ "id": id1, "status": "cancelled" }));
    wait_until_process_exits(child1);
    wait_until_process_exits(grandchild1);

    // Second owned job and non-owned peer remain unaffected.
    assert!(is_process_alive(child2));
    assert!(is_process_alive(grandchild2));
    peer.assert_alive();
    assert_eq!(read_handle_diagnostics(address).1, 1);

    // Cancelling an already-cancelled or unknown job returns 404.
    assert_eq!(
        call(address, "POST", &format!("/fixtures/processes/{id1}/cancel")).0,
        404
    );

    let (status, _) = call(address, "POST", &format!("/fixtures/processes/{id2}/cancel"));
    assert_eq!(status, 200);
    wait_until_process_exits(child2);
    wait_until_process_exits(grandchild2);
    assert_eq!(read_handle_diagnostics(address).1, 0);
    peer.assert_alive();

    stop_core(&mut core, address);
    peer.assert_alive();
}

#[cfg(windows)]
#[test]
fn graceful_shutdown_reclaims_owned_descendants_and_preserves_non_owned_peer() {
    let (directory, db) = workflow_fixture();
    let mut peer = NonOwnedPeer::spawn();
    let (mut core, address) = start_core(&directory, &db);

    let (_, child_pid, grandchild_pid) = spawn_owned_process(address);
    assert_eq!(read_handle_diagnostics(address).1, 1);

    stop_core(&mut core, address);

    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);
    peer.assert_alive();
}

#[cfg(windows)]
#[test]
fn forced_kill_reclaims_owned_descendants_via_job_object_and_preserves_non_owned_peer() {
    let (directory, db) = workflow_fixture();
    let mut peer = NonOwnedPeer::spawn();
    let (mut core, address) = start_core(&directory, &db);

    let (_, child_pid, grandchild_pid) = spawn_owned_process(address);
    assert_eq!(read_handle_diagnostics(address).1, 1);

    core.0.kill().unwrap();
    let status = wait_for_exit(&mut core);
    assert!(!status.success());

    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);
    peer.assert_alive();
}

#[cfg(windows)]
#[test]
fn handle_count_stays_bounded_across_repeated_process_cycles_and_idle() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    let (startup_idle, jobs) = read_handle_diagnostics(address);
    assert_eq!(jobs, 0);

    // Warmup cycles to stabilize runtime thread/socket/OS handle pools.
    for _ in 0..3 {
        let (id, child_pid, grandchild_pid) = spawn_owned_process(address);
        assert_eq!(
            call(address, "POST", &format!("/fixtures/processes/{id}/cancel")).0,
            200
        );
        wait_until_process_exits(child_pid);
        wait_until_process_exits(grandchild_pid);
    }
    std::thread::sleep(Duration::from_millis(100));
    let (warmup_idle, jobs) = read_handle_diagnostics(address);
    assert_eq!(jobs, 0);

    let mut peak_handles = warmup_idle;
    for _ in 0..25 {
        let (id, child_pid, grandchild_pid) = spawn_owned_process(address);
        let (active_handles, active_jobs) = read_handle_diagnostics(address);
        assert_eq!(active_jobs, 1);
        peak_handles = peak_handles.max(active_handles);

        assert_eq!(call(address, "GET", "/health/ready").0, 200);
        assert_eq!(
            call(address, "POST", &format!("/fixtures/processes/{id}/cancel")).0,
            200
        );
        wait_until_process_exits(child_pid);
        wait_until_process_exits(grandchild_pid);
    }

    std::thread::sleep(Duration::from_millis(150));
    let (post_idle, jobs) = read_handle_diagnostics(address);
    assert_eq!(jobs, 0);

    println!(
        "HANDLE_METRICS startup_idle={startup_idle} warmup_idle={warmup_idle} peak_active={peak_handles} post_idle={post_idle}"
    );
    assert!(
        post_idle.abs_diff(warmup_idle) <= 10,
        "Handle count drifted beyond bound: startup_idle={startup_idle}, warmup_idle={warmup_idle}, peak_active={peak_handles}, post_idle={post_idle}"
    );

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn process_and_diagnostics_routes_require_auth_and_never_leak_token_to_children_or_logs() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    for token in [None, Some(WRONG_TOKEN)] {
        assert_eq!(request(address, "POST", "/fixtures/processes", token).0, 401);
        assert_eq!(
            request(address, "POST", "/fixtures/processes/proc-1/cancel", token).0,
            401
        );
        assert_eq!(
            request(address, "GET", "/fixtures/diagnostics/handles", token).0,
            401
        );
    }

    // Synthetic worker explicitly refuses to run if GRIMOIRE_CORE_TOKEN is present in its environment.
    let leaked_attempt = Command::new(env!("CARGO_BIN_EXE_grimoire-core"))
        .arg("--synthetic-worker")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!leaked_attempt.status.success());
    assert!(leaked_attempt.stdout.is_empty());
    let leaked_stderr = String::from_utf8_lossy(&leaked_attempt.stderr);
    assert!(!leaked_stderr.contains(TOKEN));

    // Spawning via authenticated Core succeeds, confirming Core strips GRIMOIRE_CORE_* before spawning.
    let (id, child_pid, grandchild_pid) = spawn_owned_process(address);
    assert_eq!(
        call(address, "POST", &format!("/fixtures/processes/{id}/cancel")).0,
        200
    );
    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);

    stop_core(&mut core, address);
    let stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(!stderr.contains(TOKEN));
    assert!(!stderr.contains(WRONG_TOKEN));
}

fn wait_for_run_terminal(address: SocketAddr, run_id: &str) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let (status, body) = call(address, "GET", &format!("/runs/{run_id}"));
        assert_eq!(status, 200);
        if matches!(
            body["status"].as_str(),
            Some("completed" | "cancelled" | "failed")
        ) {
            return body;
        }
        assert!(Instant::now() < deadline, "Run {run_id} did not finish: {body}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_for_provider_question(address: SocketAddr, thread: &str, run_id: &str) -> Value {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let (status, body) = call(address, "GET", &format!("/fixtures/threads/{thread}/inbox"));
        if status == 200 {
            let items = body.as_array().or_else(|| body["questions"].as_array());
            if let Some(item) = items
                .into_iter()
                .flatten()
                .find(|item| item["runId"] == run_id)
            {
                return item.clone();
            }
        }
        assert!(Instant::now() < deadline, "No question for {run_id}: {body}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Answers the question a live run asked and returns it once delivery is recorded.
fn answer_provider_question(address: SocketAddr, thread: &str, run_id: &str, value: &str) -> Value {
    let open = wait_for_provider_question(address, thread, run_id);
    let external = open["externalId"].as_str().unwrap().to_owned();
    let (status, _) = post(
        address,
        &format!("/fixtures/threads/{thread}/inbox/{external}/answer"),
        json!({ "operationId": format!("{external}-answer"), "expectedRevision": 1, "answer": value }),
    );
    assert_eq!(status, 200);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let item = wait_for_provider_question(address, thread, run_id);
        if item["delivery"].is_string() {
            return item;
        }
        assert!(Instant::now() < deadline, "Answer was not delivered: {item}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(windows)]
#[test]
fn acp_run_streams_deltas_completes_and_persists_session_across_restart() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    let (status, thread) = post(address, "/threads", json!({}));
    assert_eq!(status, 201);
    let thread_id = thread["id"].as_str().unwrap().to_owned();

    let mut stream = subscribe(address, 0, None);
    let run_body = json!({
        "operationId": "acp-op-1",
        "providerId": "acp-synthetic",
        "prompt": "hello-acp",
        "permissionMode": "workspace_write"
    });
    let (status, created) = post(address, &format!("/threads/{thread_id}/runs"), run_body.clone());
    assert_eq!(status, 201);
    let run_id = created["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["thread"]["id"], thread_id);
    assert_eq!(created["run"]["providerId"], "acp-synthetic");

    // Idempotent replay returns the same run with 200 OK.
    let (replay_status, replayed) = post(address, &format!("/threads/{thread_id}/runs"), run_body);
    assert_eq!(replay_status, 200);
    assert_eq!(replayed["run"]["id"], run_id);

    let mut deltas = String::new();
    let mut bound_session = None;
    let mut saw_completed = false;
    while !saw_completed {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() != Some(run_id.as_str()) {
            continue;
        }
        match event["eventType"].as_str() {
            Some("run_session_bound") => {
                bound_session = event["payload"]["sessionId"].as_str().map(ToOwned::to_owned);
            }
            Some("run_output_delta") => {
                deltas.push_str(event["payload"]["delta"].as_str().unwrap());
            }
            Some("run_status_changed") if event["payload"]["status"] == "completed" => {
                saw_completed = true;
            }
            _ => {}
        }
    }
    let session_id = bound_session.expect("expected run_session_bound SSE event");
    assert!(session_id.starts_with("acp-sess-"));
    assert_eq!(deltas, "acp-echo: hello-acp");

    let finished = wait_for_run_terminal(address, &run_id);
    assert_eq!(finished["status"], "completed");
    assert_eq!(finished["run"]["sessionId"], session_id);
    assert_eq!(finished["run"]["outputText"], "acp-echo: hello-acp");
    assert_eq!(read_handle_diagnostics(address).1, 0);

    stop_core(&mut core, address);

    // Restart Core and verify Run, Session reference, and durable events persist.
    let (mut restarted, address) = start_core(&directory, &db);
    let (status, persisted) = call(address, "GET", &format!("/runs/{run_id}"));
    assert_eq!(status, 200);
    assert_eq!(persisted["status"], "completed");
    assert_eq!(persisted["run"]["sessionId"], session_id);
    assert_eq!(persisted["run"]["outputText"], "acp-echo: hello-acp");

    let (status, snap) = call(address, "GET", "/snapshot");
    assert_eq!(status, 200);
    let snap_run = snap["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == run_id)
        .unwrap();
    assert_eq!(snap_run["status"], "completed");
    assert_eq!(snap_run["sessionId"], session_id);

    let (status, catchup) = call(address, "GET", "/events?cursor=0");
    assert_eq!(status, 200);
    assert!(catchup["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["eventType"] == "run_session_bound" && e["payload"]["sessionId"] == session_id));

    stop_core(&mut restarted, address);
}

#[cfg(windows)]
#[test]
fn acp_run_resumes_prior_session_id() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    let (status, thread) = post(address, "/threads", json!({ "threadId": "resume-thread" }));
    assert_eq!(status, 201);
    assert_eq!(thread["id"], "resume-thread");

    let (status, first) = post(
        address,
        "/threads/resume-thread/runs",
        json!({
            "operationId": "resume-op-1",
            "providerId": "acp-synthetic",
            "prompt": "first-turn"
        }),
    );
    assert_eq!(status, 201);
    let first_id = first["run"]["id"].as_str().unwrap().to_owned();
    let first_done = wait_for_run_terminal(address, &first_id);
    assert_eq!(first_done["status"], "completed");
    let session_id = first_done["run"]["sessionId"].as_str().unwrap().to_owned();

    let (status, second) = post(
        address,
        "/threads/resume-thread/runs",
        json!({
            "operationId": "resume-op-2",
            "providerId": "acp-synthetic",
            "prompt": "second-turn",
            "resumeSessionId": session_id
        }),
    );
    assert_eq!(status, 201);
    let second_id = second["run"]["id"].as_str().unwrap().to_owned();
    let second_done = wait_for_run_terminal(address, &second_id);
    assert_eq!(second_done["status"], "completed");
    assert_eq!(second_done["run"]["sessionId"], session_id);
    assert_eq!(
        second_done["run"]["outputText"],
        format!("resumed({session_id}): second-turn")
    );

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn provider_child_completion_delivers_one_notification_to_an_idle_parent() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);
    assert_eq!(post(address, "/threads", json!({ "threadId": "idle-parent" })).0, 201);
    assert_eq!(post(address, "/threads", json!({
        "threadId": "provider-child", "parentThreadId": "idle-parent"
    })).0, 201);

    for operation in ["first-child-run", "second-child-run"] {
        let (status, run) = post(address, "/threads/provider-child/runs", json!({
            "operationId": operation, "providerId": "acp-synthetic", "prompt": "child turn"
        }));
        assert_eq!(status, 201);
        assert_eq!(wait_for_run_terminal(address, run["run"]["id"].as_str().unwrap())["status"], "completed");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = call(address, "GET", "/snapshot").1;
        let deliveries = snapshot["deliveries"].as_array().unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0]["threadId"], "idle-parent");
        assert_eq!(deliveries[0]["subjectId"], "provider-child");
        if deliveries[0]["status"] == "delivered" {
            break;
        }
        assert!(Instant::now() < deadline, "parent delivery did not complete");
        std::thread::sleep(Duration::from_millis(25));
    }
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn provider_launch_rejects_unregistered_unverified_and_forbidden_permissions_fail_closed() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    assert_eq!(post(address, "/threads", json!({ "threadId": "policy-thread" })).0, 201);

    // Unregistered provider -> 403 fail-closed
    let (status, body) = post(
        address,
        "/threads/policy-thread/runs",
        json!({
            "operationId": "deny-unknown",
            "providerId": "unregistered-provider",
            "prompt": "hello"
        }),
    );
    assert_eq!(status, 403);
    assert_eq!(body["error"], "unknown_provider");

    // Registered provider with unverified auth -> 403 fail-closed
    let (status, body) = post(
        address,
        "/threads/policy-thread/runs",
        json!({
            "operationId": "deny-unverified",
            "providerId": "acp-unverified",
            "prompt": "hello"
        }),
    );
    assert_eq!(status, 403);
    assert_eq!(body["error"], "unverified_capability");

    // Registered provider without cancel / session isolation -> 403 fail-closed
    let (status, body) = post(
        address,
        "/threads/policy-thread/runs",
        json!({
            "operationId": "deny-unsupported",
            "providerId": "cli-unsupported",
            "prompt": "hello"
        }),
    );
    assert_eq!(status, 403);
    assert_eq!(body["error"], "unverified_capability");

    // Forbidden permission mode -> 403 fail-closed
    let (status, body) = post(
        address,
        "/threads/policy-thread/runs",
        json!({
            "operationId": "deny-mode",
            "providerId": "acp-synthetic",
            "prompt": "hello",
            "permissionMode": "danger_full_access"
        }),
    );
    assert_eq!(status, 403);
    assert_eq!(body["error"], "unsupported_permission_mode");

    // None of the rejected launches should have created a run.
    let (status, snap) = call(address, "GET", "/snapshot");
    assert_eq!(status, 200);
    assert!(snap["runs"].as_array().unwrap().is_empty());

    // Runtime permission violation inside ACP provider -> run transitions to failed with permission_denied.
    let (status, created) = post(
        address,
        "/threads/policy-thread/runs",
        json!({
            "operationId": "runtime-perm-deny",
            "providerId": "acp-synthetic",
            "prompt": "[write-action] attempt write",
            "permissionMode": "read_only"
        }),
    );
    assert_eq!(status, 201);
    let run_id = created["run"]["id"].as_str().unwrap().to_owned();
    let failed = wait_for_run_terminal(address, &run_id);
    assert_eq!(failed["status"], "failed");
    assert!(failed["run"]["errorMessage"].as_str().is_some());

    let (_, events) = call(address, "GET", "/events?cursor=0");
    assert!(events["events"].as_array().unwrap().iter().any(|e| {
        e["runId"] == run_id
            && e["eventType"] == "run_status_changed"
            && e["payload"]["status"] == "failed"
            && e["payload"]["failureKind"] == "permission_denied"
    }));

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn acp_run_cancel_reaps_owned_descendants_and_preserves_non_owned_peer() {
    let (directory, db) = workflow_fixture();
    let mut peer = NonOwnedPeer::spawn();
    let (mut core, address) = start_core(&directory, &db);

    assert_eq!(post(address, "/threads", json!({ "threadId": "cancel-thread" })).0, 201);
    let mut stream = subscribe(address, 0, None);

    let (status, created) = post(
        address,
        "/threads/cancel-thread/runs",
        json!({
            "operationId": "cancel-op-1",
            "providerId": "acp-synthetic",
            "prompt": "[slow-cancel] wait for cancel"
        }),
    );
    assert_eq!(status, 201);
    let run_id = created["run"]["id"].as_str().unwrap().to_owned();

    // Wait for the synthetic ACP provider to report its PID and grandchild PID via SSE.
    let (child_pid, grandchild_pid) = loop {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() == Some(run_id.as_str())
            && event["eventType"] == "run_output_delta"
        {
            let delta = event["payload"]["delta"].as_str().unwrap();
            if let Some(rest) = delta.strip_prefix("pids:") {
                let (c, g) = rest.split_once(':').unwrap();
                break (c.parse::<u32>().unwrap(), g.parse::<u32>().unwrap());
            }
        }
    };
    assert!(is_process_alive(child_pid));
    assert!(is_process_alive(grandchild_pid));
    assert_eq!(read_handle_diagnostics(address).1, 1);

    let (status, cancelled) = call(address, "POST", &format!("/runs/{run_id}/cancel"));
    assert_eq!(status, 200);
    assert_eq!(cancelled["status"], "cancelled");

    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);
    peer.assert_alive();

    // Wait briefly for the adapter worker thread to finish unregistering cleanly.
    let deadline = Instant::now() + TIMEOUT;
    while read_handle_diagnostics(address).1 != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    // Idempotent cancel returns 200 cancelled; state remains cancelled (never overwritten by failed).
    assert_eq!(
        call(address, "POST", &format!("/runs/{run_id}/cancel")).0,
        200
    );
    let (status, run_view) = call(address, "GET", &format!("/runs/{run_id}"));
    assert_eq!(status, 200);
    assert_eq!(run_view["status"], "cancelled");

    let (_, events) = call(address, "GET", "/events?cursor=0");
    let run_events: Vec<&Value> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["runId"] == run_id)
        .collect();
    assert!(run_events.iter().any(|e| {
        e["eventType"] == "run_status_changed" && e["payload"]["status"] == "cancelled"
    }));
    assert!(!run_events.iter().any(|e| {
        e["eventType"] == "run_status_changed" && e["payload"]["status"] == "failed"
    }));

    stop_core(&mut core, address);
    peer.assert_alive();
}

#[cfg(windows)]
#[test]
fn acp_run_crash_marks_failed_records_event_and_keeps_core_healthy() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    assert_eq!(post(address, "/threads", json!({ "threadId": "crash-thread" })).0, 201);
    let (status, created) = post(
        address,
        "/threads/crash-thread/runs",
        json!({
            "operationId": "crash-op-1",
            "providerId": "acp-synthetic",
            "prompt": "[crash-midstream]"
        }),
    );
    assert_eq!(status, 201);
    let run_id = created["run"]["id"].as_str().unwrap().to_owned();

    let failed = wait_for_run_terminal(address, &run_id);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["run"]["outputText"], "partial-before-crash");
    assert!(failed["run"]["errorMessage"].as_str().unwrap().contains("42"));

    let (_, events) = call(address, "GET", "/events?cursor=0");
    assert!(events["events"].as_array().unwrap().iter().any(|e| {
        e["runId"] == run_id
            && e["eventType"] == "run_status_changed"
            && e["payload"]["status"] == "failed"
            && e["payload"]["failureKind"] == "process_crashed"
    }));

    // Core remains healthy and can immediately run a subsequent ACP run.
    assert_eq!(call(address, "GET", "/health/ready").0, 200);
    let (status, recovery) = post(
        address,
        "/threads/crash-thread/runs",
        json!({
            "operationId": "recovery-op-1",
            "providerId": "acp-synthetic",
            "prompt": "after-crash-ok"
        }),
    );
    assert_eq!(status, 201);
    let rec_id = recovery["run"]["id"].as_str().unwrap().to_owned();
    let rec_done = wait_for_run_terminal(address, &rec_id);
    assert_eq!(rec_done["status"], "completed");
    assert_eq!(rec_done["run"]["outputText"], "acp-echo: after-crash-ok");

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn parallel_acp_runs_isolate_pipes_require_auth_and_never_leak_tokens() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    // Auth enforcement on new routes
    for token in [None, Some(WRONG_TOKEN)] {
        assert_eq!(request_with_body(address, "POST", "/threads", token, Some(json!({}))).0, 401);
        assert_eq!(
            request_with_body(
                address,
                "POST",
                "/threads/t1/runs",
                token,
                Some(json!({
                    "operationId": "unauth-op",
                    "providerId": "acp-synthetic",
                    "prompt": "hello"
                })),
            )
            .0,
            401
        );
        assert_eq!(request(address, "POST", "/runs/r1/cancel", token).0, 401);
    }

    // Synthetic ACP provider refuses to start if GRIMOIRE_CORE_TOKEN is present in its env.
    let leaked_attempt = Command::new(env!("CARGO_BIN_EXE_grimoire-core"))
        .arg("--synthetic-acp-provider")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!leaked_attempt.status.success());
    assert!(leaked_attempt.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&leaked_attempt.stderr).contains(TOKEN));

    assert_eq!(post(address, "/threads", json!({ "threadId": "parallel-a" })).0, 201);
    assert_eq!(post(address, "/threads", json!({ "threadId": "parallel-b" })).0, 201);

    // Prompts containing the Core token are rejected.
    assert_eq!(
        post(
            address,
            "/threads/parallel-a/runs",
            json!({
                "operationId": "secret-prompt",
                "providerId": "acp-synthetic",
                "prompt": format!("leak {TOKEN}")
            }),
        )
        .0,
        400
    );

    // Launch 2 ACP runs concurrently to verify per-child handle-list inheritance isolates stdio pipes.
    let (s1, r1) = post(
        address,
        "/threads/parallel-a/runs",
        json!({
            "operationId": "par-op-a",
            "providerId": "acp-synthetic",
            "prompt": "alpha [slow-stream]"
        }),
    );
    let (s2, r2) = post(
        address,
        "/threads/parallel-b/runs",
        json!({
            "operationId": "par-op-b",
            "providerId": "acp-synthetic",
            "prompt": "beta [slow-stream]"
        }),
    );
    assert_eq!(s1, 201);
    assert_eq!(s2, 201);
    let id1 = r1["run"]["id"].as_str().unwrap().to_owned();
    let id2 = r2["run"]["id"].as_str().unwrap().to_owned();

    let done1 = wait_for_run_terminal(address, &id1);
    let done2 = wait_for_run_terminal(address, &id2);
    assert_eq!(done1["status"], "completed");
    assert_eq!(done2["status"], "completed");
    assert_eq!(done1["run"]["outputText"], "acp-echo: alpha [slow-stream]");
    assert_eq!(done2["run"]["outputText"], "acp-echo: beta [slow-stream]");
    assert_ne!(done1["run"]["sessionId"], done2["run"]["sessionId"]);

    let deadline = Instant::now() + TIMEOUT;
    while read_handle_diagnostics(address).1 != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    stop_core(&mut core, address);
    let stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(!stderr.contains(TOKEN));
    assert!(!stderr.contains(WRONG_TOKEN));

    let db_bytes = fs::read(&db).unwrap();
    assert!(!db_bytes.windows(TOKEN.len()).any(|w| w == TOKEN.as_bytes()));
    assert!(!db_bytes.windows(WRONG_TOKEN.len()).any(|w| w == WRONG_TOKEN.as_bytes()));
}

#[cfg(windows)]
#[test]
fn cli_ndjson_adapter_streams_resumes_cancels_and_recovers_from_crash() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    // Synthetic CLI/NDJSON provider refuses to run with Core secret env vars.
    let leaked = Command::new(env!("CARGO_BIN_EXE_grimoire-core"))
        .arg("--synthetic-cli-ndjson-provider")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!leaked.status.success());
    assert!(leaked.stdout.is_empty());

    assert_eq!(post(address, "/threads", json!({ "threadId": "cli-thread" })).0, 201);

    // 1. Stream + Session binding
    let (status, first) = post(
        address,
        "/threads/cli-thread/runs",
        json!({
            "operationId": "cli-op-1",
            "providerId": "cli-ndjson-synthetic",
            "prompt": "hello-cli"
        }),
    );
    assert_eq!(status, 201);
    let first_id = first["run"]["id"].as_str().unwrap().to_owned();
    let first_done = wait_for_run_terminal(address, &first_id);
    assert_eq!(first_done["status"], "completed");
    let session_id = first_done["run"]["sessionId"].as_str().unwrap().to_owned();
    assert!(session_id.starts_with("cli-sess-"));
    assert_eq!(first_done["run"]["outputText"], "cli-ndjson-echo: hello-cli");

    // 2. Session resume
    let (status, resumed) = post(
        address,
        "/threads/cli-thread/runs",
        json!({
            "operationId": "cli-op-2",
            "providerId": "cli-ndjson-synthetic",
            "prompt": "follow-up-cli",
            "resumeSessionId": session_id
        }),
    );
    assert_eq!(status, 201);
    let resumed_id = resumed["run"]["id"].as_str().unwrap().to_owned();
    let resumed_done = wait_for_run_terminal(address, &resumed_id);
    assert_eq!(resumed_done["status"], "completed");
    assert_eq!(resumed_done["run"]["sessionId"], session_id);
    assert_eq!(
        resumed_done["run"]["outputText"],
        format!("resumed({session_id}): follow-up-cli")
    );

    // 3. Cancel reaps owned child + grandchild
    let mut stream = subscribe(address, 0, None);
    let (status, slow) = post(
        address,
        "/threads/cli-thread/runs",
        json!({
            "operationId": "cli-op-cancel",
            "providerId": "cli-ndjson-synthetic",
            "prompt": "[slow-cancel] cli"
        }),
    );
    assert_eq!(status, 201);
    let cancel_id = slow["run"]["id"].as_str().unwrap().to_owned();
    let (child_pid, grandchild_pid) = loop {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() == Some(cancel_id.as_str())
            && event["eventType"] == "run_output_delta"
        {
            let delta = event["payload"]["delta"].as_str().unwrap();
            if let Some(rest) = delta.strip_prefix("pids:") {
                let (c, g) = rest.split_once(':').unwrap();
                break (c.parse::<u32>().unwrap(), g.parse::<u32>().unwrap());
            }
        }
    };
    assert!(is_process_alive(child_pid));
    assert!(is_process_alive(grandchild_pid));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{cancel_id}/cancel"));
    assert_eq!(status, 200);
    assert_eq!(cancelled["status"], "cancelled");
    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);

    let deadline = Instant::now() + TIMEOUT;
    while read_handle_diagnostics(address).1 != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    // 4. Crash mid-stream -> failed + Core remains healthy
    let (status, crash) = post(
        address,
        "/threads/cli-thread/runs",
        json!({
            "operationId": "cli-op-crash",
            "providerId": "cli-ndjson-synthetic",
            "prompt": "[crash-midstream]"
        }),
    );
    assert_eq!(status, 201);
    let crash_id = crash["run"]["id"].as_str().unwrap().to_owned();
    let failed = wait_for_run_terminal(address, &crash_id);
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["run"]["outputText"], "cli-partial-before-crash");
    assert!(failed["run"]["errorMessage"].as_str().unwrap().contains("43"));

    assert_eq!(call(address, "GET", "/health/ready").0, 200);
    let (status, rec) = post(
        address,
        "/threads/cli-thread/runs",
        json!({
            "operationId": "cli-op-recovery",
            "providerId": "cli-ndjson-synthetic",
            "prompt": "recovered"
        }),
    );
    assert_eq!(status, 201);
    let rec_done = wait_for_run_terminal(address, rec["run"]["id"].as_str().unwrap());
    assert_eq!(rec_done["status"], "completed");
    assert_eq!(rec_done["run"]["outputText"], "cli-ndjson-echo: recovered");

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn app_server_adapter_streams_resumes_cancels_preserving_non_owned_peer_and_recovers() {
    let (directory, db) = workflow_fixture();
    let mut peer = NonOwnedPeer::spawn();
    let (mut core, address) = start_core(&directory, &db);

    let leaked = Command::new(env!("CARGO_BIN_EXE_grimoire-core"))
        .arg("--synthetic-app-server-provider")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!leaked.status.success());
    assert!(leaked.stdout.is_empty());

    assert_eq!(post(address, "/threads", json!({ "threadId": "app-thread" })).0, 201);

    // 1. Stream + Session binding
    let (status, first) = post(
        address,
        "/threads/app-thread/runs",
        json!({
            "operationId": "app-op-1",
            "providerId": "app-server-synthetic",
            "prompt": "hello-app-server"
        }),
    );
    assert_eq!(status, 201);
    let first_id = first["run"]["id"].as_str().unwrap().to_owned();
    let first_done = wait_for_run_terminal(address, &first_id);
    assert_eq!(first_done["status"], "completed");
    let session_id = first_done["run"]["sessionId"].as_str().unwrap().to_owned();
    assert!(session_id.starts_with("app-sess-"));
    assert_eq!(
        first_done["run"]["outputText"],
        "app-server-echo: hello-app-server"
    );

    // 2. Session resume
    let (status, resumed) = post(
        address,
        "/threads/app-thread/runs",
        json!({
            "operationId": "app-op-2",
            "providerId": "app-server-synthetic",
            "prompt": "follow-up-app",
            "resumeSessionId": session_id
        }),
    );
    assert_eq!(status, 201);
    let resumed_done = wait_for_run_terminal(address, resumed["run"]["id"].as_str().unwrap());
    assert_eq!(resumed_done["status"], "completed");
    assert_eq!(resumed_done["run"]["sessionId"], session_id);
    assert_eq!(
        resumed_done["run"]["outputText"],
        format!("resumed({session_id}): follow-up-app")
    );

    // 3. Cancel reaps owned child + grandchild while non-owned shared daemon/peer survives
    let mut stream = subscribe(address, 0, None);
    let (status, slow) = post(
        address,
        "/threads/app-thread/runs",
        json!({
            "operationId": "app-op-cancel",
            "providerId": "app-server-synthetic",
            "prompt": "[slow-cancel] app"
        }),
    );
    assert_eq!(status, 201);
    let cancel_id = slow["run"]["id"].as_str().unwrap().to_owned();
    let (child_pid, grandchild_pid) = loop {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() == Some(cancel_id.as_str())
            && event["eventType"] == "run_output_delta"
        {
            let delta = event["payload"]["delta"].as_str().unwrap();
            if let Some(rest) = delta.strip_prefix("pids:") {
                let (c, g) = rest.split_once(':').unwrap();
                break (c.parse::<u32>().unwrap(), g.parse::<u32>().unwrap());
            }
        }
    };
    assert!(is_process_alive(child_pid));
    assert!(is_process_alive(grandchild_pid));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{cancel_id}/cancel"));
    assert_eq!(status, 200);
    assert_eq!(cancelled["status"], "cancelled");
    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);
    peer.assert_alive();

    let deadline = Instant::now() + TIMEOUT;
    while read_handle_diagnostics(address).1 != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    // 4. Crash mid-stream -> failed + recovery
    let (status, crash) = post(
        address,
        "/threads/app-thread/runs",
        json!({
            "operationId": "app-op-crash",
            "providerId": "app-server-synthetic",
            "prompt": "[crash-midstream]"
        }),
    );
    assert_eq!(status, 201);
    let failed = wait_for_run_terminal(address, crash["run"]["id"].as_str().unwrap());
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["run"]["outputText"], "app-partial-before-crash");
    assert!(failed["run"]["errorMessage"].as_str().unwrap().contains("44"));

    let (status, rec) = post(
        address,
        "/threads/app-thread/runs",
        json!({
            "operationId": "app-op-recovery",
            "providerId": "app-server-synthetic",
            "prompt": "app-recovered"
        }),
    );
    assert_eq!(status, 201);
    let rec_done = wait_for_run_terminal(address, rec["run"]["id"].as_str().unwrap());
    assert_eq!(rec_done["status"], "completed");
    assert_eq!(rec_done["run"]["outputText"], "app-server-echo: app-recovered");

    stop_core(&mut core, address);
    peer.assert_alive();
}

#[cfg(windows)]
#[test]
fn sdk_worker_adapter_streams_resumes_enforces_permissions_cancels_and_isolates_crashes() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    let leaked = Command::new(env!("CARGO_BIN_EXE_grimoire-core"))
        .arg("--synthetic-sdk-worker")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .output()
        .unwrap();
    assert!(!leaked.status.success());
    assert!(leaked.stdout.is_empty());

    assert_eq!(post(address, "/threads", json!({ "threadId": "sdk-thread" })).0, 201);

    // 1. Stream + Session binding
    let (status, first) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-1",
            "providerId": "sdk-worker-synthetic",
            "prompt": "hello-sdk"
        }),
    );
    assert_eq!(status, 201);
    let first_done = wait_for_run_terminal(address, first["run"]["id"].as_str().unwrap());
    assert_eq!(first_done["status"], "completed");
    let session_id = first_done["run"]["sessionId"].as_str().unwrap().to_owned();
    assert!(session_id.starts_with("sdk-sess-"));
    assert_eq!(first_done["run"]["outputText"], "sdk-worker-echo: hello-sdk");

    // 2. Session resume
    let (status, resumed) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-2",
            "providerId": "sdk-worker-synthetic",
            "prompt": "follow-up-sdk",
            "resumeSessionId": session_id
        }),
    );
    assert_eq!(status, 201);
    let resumed_done = wait_for_run_terminal(address, resumed["run"]["id"].as_str().unwrap());
    assert_eq!(resumed_done["status"], "completed");
    assert_eq!(resumed_done["run"]["sessionId"], session_id);
    assert_eq!(
        resumed_done["run"]["outputText"],
        format!("resumed({session_id}): follow-up-sdk")
    );

    // 3. Permission denial (read_only and approval_required fail-closed)
    let (status, denied) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-deny-ro",
            "providerId": "sdk-worker-synthetic",
            "prompt": "[write-action] attempt",
            "permissionMode": "read_only"
        }),
    );
    assert_eq!(status, 201);
    let denied_id = denied["run"]["id"].as_str().unwrap().to_owned();
    let denied_done = wait_for_run_terminal(address, &denied_id);
    assert_eq!(denied_done["status"], "failed");
    let (_, events) = call(address, "GET", "/events?cursor=0");
    assert!(events["events"].as_array().unwrap().iter().any(|e| {
        e["runId"] == denied_id
            && e["eventType"] == "run_status_changed"
            && e["payload"]["status"] == "failed"
            && e["payload"]["failureKind"] == "permission_denied"
    }));

    // approval_required waits for the person, and the answer reaches the waiting session.
    let (status, asked) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-deny-approval",
            "providerId": "sdk-worker-synthetic",
            "prompt": "[await-decision] attempt",
            "permissionMode": "approval_required"
        }),
    );
    assert_eq!(status, 201);
    let asked_run = asked["run"]["id"].as_str().unwrap().to_owned();
    let denied = answer_provider_question(address, "sdk-thread", &asked_run, "deny");
    assert_eq!(denied["delivery"], "delivered");
    let done = wait_for_run_terminal(address, &asked_run);
    assert!(done["run"]["outputText"].as_str().unwrap().starts_with("decision:deny;"));

    // 4. Cancel reaps owned child + grandchild
    let mut stream = subscribe(address, 0, None);
    let (status, slow) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-cancel",
            "providerId": "sdk-worker-synthetic",
            "prompt": "[slow-cancel] sdk"
        }),
    );
    assert_eq!(status, 201);
    let cancel_id = slow["run"]["id"].as_str().unwrap().to_owned();
    let (child_pid, grandchild_pid) = loop {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() == Some(cancel_id.as_str())
            && event["eventType"] == "run_output_delta"
        {
            let delta = event["payload"]["delta"].as_str().unwrap();
            if let Some(rest) = delta.strip_prefix("pids:") {
                let (c, g) = rest.split_once(':').unwrap();
                break (c.parse::<u32>().unwrap(), g.parse::<u32>().unwrap());
            }
        }
    };
    assert!(is_process_alive(child_pid));
    assert!(is_process_alive(grandchild_pid));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{cancel_id}/cancel"));
    assert_eq!(status, 200);
    assert_eq!(cancelled["status"], "cancelled");
    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);

    let deadline = Instant::now() + TIMEOUT;
    while read_handle_diagnostics(address).1 != 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }

    // 5. Worker crash isolation -> failed + Core stays healthy
    let (status, crash) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-crash",
            "providerId": "sdk-worker-synthetic",
            "prompt": "[crash-midstream]"
        }),
    );
    assert_eq!(status, 201);
    let failed = wait_for_run_terminal(address, crash["run"]["id"].as_str().unwrap());
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["run"]["outputText"], "sdk-partial-before-crash");
    assert!(failed["run"]["errorMessage"].as_str().unwrap().contains("45"));

    assert_eq!(call(address, "GET", "/health/ready").0, 200);
    let (status, rec) = post(
        address,
        "/threads/sdk-thread/runs",
        json!({
            "operationId": "sdk-op-recovery",
            "providerId": "sdk-worker-synthetic",
            "prompt": "sdk-recovered"
        }),
    );
    assert_eq!(status, 201);
    let rec_done = wait_for_run_terminal(address, rec["run"]["id"].as_str().unwrap());
    assert_eq!(rec_done["status"], "completed");
    assert_eq!(rec_done["run"]["outputText"], "sdk-worker-echo: sdk-recovered");

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn core_restart_reconciles_orphan_provider_runs_to_failed_without_touching_fixtures() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    // Create a 7-stage synthetic fixture run and advance it to 'running' (provider_id IS NULL).
    create_root(address);
    assert_eq!(call(address, "POST", ADVANCE).0, 200); // starting
    let (status, fixture_running) = call(address, "POST", ADVANCE); // running
    assert_eq!(status, 200);
    assert_eq!(fixture_running["status"], "running");

    // Start a Provider Run that stays in 'running' until Core is forcibly killed.
    assert_eq!(post(address, "/threads", json!({ "threadId": "orphan-thread" })).0, 201);
    let mut stream = subscribe(address, 0, None);
    let (status, created) = post(
        address,
        "/threads/orphan-thread/runs",
        json!({
            "operationId": "orphan-op-1",
            "providerId": "acp-synthetic",
            "prompt": "[slow-cancel] orphan"
        }),
    );
    assert_eq!(status, 201);
    let orphan_run_id = created["run"]["id"].as_str().unwrap().to_owned();

    let (child_pid, grandchild_pid) = loop {
        let event = next_event(&mut stream).unwrap();
        if event["runId"].as_str() == Some(orphan_run_id.as_str())
            && event["eventType"] == "run_output_delta"
        {
            let delta = event["payload"]["delta"].as_str().unwrap();
            if let Some(rest) = delta.strip_prefix("pids:") {
                let (c, g) = rest.split_once(':').unwrap();
                break (c.parse::<u32>().unwrap(), g.parse::<u32>().unwrap());
            }
        }
    };
    assert!(is_process_alive(child_pid));
    assert!(is_process_alive(grandchild_pid));

    // Abruptly kill Core (simulating crash / power loss) without graceful shutdown.
    core.0.kill().unwrap();
    let _ = core.0.wait();
    wait_until_process_exits(child_pid);
    wait_until_process_exits(grandchild_pid);

    // Restart Core against the same SQLite database.
    let (mut restarted, address) = start_core(&directory, &db);

    // Orphan Provider Run must be reconciled to failed with durable run_failed event.
    let (status, snap) = call(address, "GET", "/snapshot");
    assert_eq!(status, 200);
    let runs = snap["runs"].as_array().unwrap();
    let reconciled = runs.iter().find(|r| r["id"] == orphan_run_id).unwrap();
    assert_eq!(reconciled["status"], "failed");
    assert_eq!(reconciled["errorMessage"], "core_restarted_before_completion");

    // No zombie queued/running Provider Runs remain in /snapshot.
    assert!(!runs.iter().any(|r| {
        r.get("providerId").and_then(Value::as_str).is_some()
            && matches!(r["status"].as_str(), Some("queued" | "running"))
    }));

    // Existing 7-stage synthetic fixture run (provider_id IS NULL) remains untouched in 'running'.
    let fixture_after = runs.iter().find(|r| r["id"] == "synthetic-run").unwrap();
    assert_eq!(fixture_after["status"], "running");

    // /events contains the durable run_failed reconciliation event matching /snapshot.
    let (status, events) = call(address, "GET", "/events?cursor=0");
    assert_eq!(status, 200);
    assert!(events["events"].as_array().unwrap().iter().any(|e| {
        e["runId"] == orphan_run_id
            && e["eventType"] == "run_failed"
            && e["payload"]["status"] == "failed"
            && e["payload"]["error"] == "core_restarted_before_completion"
            && e["payload"]["previousStatus"] == "running"
    }));

    stop_core(&mut restarted, address);
}

#[cfg(windows)]
#[test]
fn provider_approvals_reach_the_live_session_through_the_inbox_and_child_stderr_is_sunk() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    assert_eq!(
        post(address, "/threads", json!({ "threadId": "approval-thread" })).0,
        201
    );

    // 1. Every protocol family puts the request in the inbox and returns the choice to its session.
    for (thread, provider, chosen, delta) in [
        ("approval-thread", "acp-synthetic", "allow", "decision:allow;"),
        ("approval-app", "app-server-synthetic", "allow", "decision:accept;"),
        ("approval-sdk", "sdk-worker-synthetic", "allow", "decision:allow;"),
    ] {
        if thread != "approval-thread" {
            assert_eq!(post(address, "/threads", json!({ "threadId": thread })).0, 201);
        }
        let (status, created) = post(
            address,
            &format!("/threads/{thread}/runs"),
            json!({
                "operationId": format!("{thread}-op"),
                "providerId": provider,
                "prompt": "[await-decision] check",
                "permissionMode": "approval_required"
            }),
        );
        assert_eq!(status, 201);
        let run_id = created["run"]["id"].as_str().unwrap().to_owned();
        let question = answer_provider_question(address, thread, &run_id, chosen);
        assert_eq!(question["kind"], "approval");
        assert_eq!(question["runId"], run_id.as_str());
        assert_eq!(question["delivery"], "delivered");
        let done = wait_for_run_terminal(address, &run_id);
        assert_eq!(done["status"], "completed", "{done}");
        assert!(done["run"]["outputText"].as_str().unwrap().starts_with(delta), "{done}");
    }

    // A cancelled run closes its question, and a late answer is refused.
    let (status, created) = post(
        address,
        "/threads/approval-thread/runs",
        json!({
            "operationId": "approval-cancel",
            "providerId": "acp-synthetic",
            "prompt": "[await-decision] cancel",
            "permissionMode": "approval_required"
        }),
    );
    assert_eq!(status, 201);
    let run_id = created["run"]["id"].as_str().unwrap().to_owned();
    let open = wait_for_provider_question(address, "approval-thread", &run_id);
    let external = open["externalId"].as_str().unwrap().to_owned();
    assert_eq!(
        call(address, "POST", &format!("/runs/{run_id}/cancel")).0,
        200
    );
    let (status, _) = post(
        address,
        &format!("/fixtures/threads/approval-thread/inbox/{external}/answer"),
        json!({ "operationId": "approval-late", "expectedRevision": 1, "answer": "allow" }),
    );
    assert_eq!(status, 409);
    assert_eq!(
        wait_for_provider_question(address, "approval-thread", &run_id)["status"],
        "closed"
    );

    // 2. Child writing to stderr succeeds (connected to NUL) and never leaks into Core's stderr.
    let (status, stderr_run) = post(
        address,
        "/threads/approval-thread/runs",
        json!({
            "operationId": "acp-stderr-sink",
            "providerId": "acp-synthetic",
            "prompt": "[write-stderr] ok"
        }),
    );
    assert_eq!(status, 201);
    let done = wait_for_run_terminal(address, stderr_run["run"]["id"].as_str().unwrap());
    assert_eq!(done["status"], "completed");
    assert_eq!(done["run"]["outputText"], "acp-echo: [write-stderr] ok");

    stop_core(&mut core, address);
    let core_stderr = std::io::read_to_string(core.0.stderr.take().unwrap()).unwrap();
    assert!(!core_stderr.contains("synthetic-acp-stderr-noise"));
}

#[test]
fn providers_endpoint_requires_auth_and_lists_capabilities_and_fallback_routes() {
    let (directory, db) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db);

    // Unauthenticated request is rejected.
    let (unauth_status, _) = request(address, "GET", "/providers", None);
    assert_eq!(unauth_status, 401);

    // Authenticated request lists all default providers with capabilities and fallbackRoute.
    let (status, body) = call(address, "GET", "/providers");
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();

    // Real CLI provider is off by default.
    assert!(!providers.iter().any(|p| p["id"] == "acp-agy"));

    let acp_syn = providers.iter().find(|p| p["id"] == "acp-synthetic").unwrap();
    assert_eq!(acp_syn["protocolFamily"], "acp");
    assert_eq!(acp_syn["verified"], true);
    assert_eq!(acp_syn["fallbackRoute"], "none");
    assert_eq!(acp_syn["capabilities"]["authVerified"], true);
    assert_eq!(acp_syn["capabilities"]["supportsCancel"], true);
    assert_eq!(acp_syn["capabilities"]["sessionIsolation"], true);

    let unverified = providers.iter().find(|p| p["id"] == "acp-unverified").unwrap();
    assert_eq!(unverified["protocolFamily"], "acp");
    assert_eq!(unverified["verified"], false);
    assert_eq!(unverified["fallbackRoute"], "legacy");

    let unsupported = providers.iter().find(|p| p["id"] == "cli-unsupported").unwrap();
    assert_eq!(unsupported["protocolFamily"], "cli_ndjson");
    assert_eq!(unsupported["verified"], false);
    assert_eq!(unsupported["fallbackRoute"], "legacy");

    // Unverified providers remain fail-closed rejected on run launch.
    assert_eq!(
        post(address, "/threads", json!({ "threadId": "prov-list-thread" })).0,
        201
    );
    let (reject_status, reject_body) = post(
        address,
        "/threads/prov-list-thread/runs",
        json!({
            "operationId": "reject-unverified",
            "providerId": "acp-unverified",
            "prompt": "hello"
        }),
    );
    assert_eq!(reject_status, 403);
    assert_eq!(reject_body["error"], "unverified_capability");

    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn real_acp_cli_registration_validates_env_and_isolated_work_dir() {
    let (directory, db) = workflow_fixture();
    let vault_dir = directory.0.join("Grimoire-next-dev").join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let test_exe = env!("CARGO_BIN_EXE_grimoire-core");

    // 1. Rejects when GRIMOIRE_CORE_ENABLE_AGY_ACP=1 but GRIMOIRE_CORE_AGY_BIN is missing.
    let status_missing_bin = directory
        .command("127.0.0.1:0")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .env("GRIMOIRE_CORE_DB_PATH", &db)
        .env("GRIMOIRE_CORE_ENABLE_AGY_ACP", "1")
        .env("GRIMOIRE_CORE_WORK_DIR", &vault_dir)
        .output()
        .unwrap();
    assert!(!status_missing_bin.status.success());

    // 2. Rejects when GRIMOIRE_CORE_WORK_DIR is outside LOCALAPPDATA/Grimoire-next-dev/vault.
    let status_outside_vault = directory
        .command("127.0.0.1:0")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .env("GRIMOIRE_CORE_DB_PATH", &db)
        .env("GRIMOIRE_CORE_ENABLE_AGY_ACP", "1")
        .env("GRIMOIRE_CORE_AGY_BIN", test_exe)
        .env("GRIMOIRE_CORE_WORK_DIR", &directory.0)
        .output()
        .unwrap();
    assert!(!status_outside_vault.status.success());

    // 3. Accepts valid executable + isolated vault work_dir and exposes acp-agy in GET /providers.
    let mut child = Core(
        directory
            .command("127.0.0.1:0")
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &db)
            .env("GRIMOIRE_CORE_ENABLE_AGY_ACP", "1")
            .env("GRIMOIRE_CORE_AGY_BIN", test_exe)
            .env("GRIMOIRE_CORE_WORK_DIR", &vault_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address: SocketAddr = line.trim().parse().unwrap();

    let (status, body) = call(address, "GET", "/providers");
    assert_eq!(status, 200);
    let providers = body["providers"].as_array().unwrap();
    let agy = providers.iter().find(|p| p["id"] == "acp-agy").unwrap();
    assert_eq!(agy["protocolFamily"], "acp");
    assert_eq!(agy["verified"], true);
    assert_eq!(agy["fallbackRoute"], "none");

    stop_core(&mut child, address);
}

#[test]
fn knowledge_notes_read_conditional_write_conflict_is_nondestructive_and_requires_auth() {
    let (directory, db) = workflow_fixture();
    let vault_dir = directory.0.join("Grimoire-next-dev").join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let (mut core, address) = start_core(&directory, &db);

    // 1. Unauthenticated requests are rejected with 401.
    let (status, _) = request(address, "GET", "/knowledge/notes?path=notes/hello.md", None);
    assert_eq!(status, 401);
    let (status, _) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(WRONG_TOKEN),
        Some(json!({ "path": "notes/hello.md", "content": "# Hi", "expectedRevision": null })),
    );
    assert_eq!(status, 401);

    // 2. Reading a missing note returns 404.
    let (status, body) = call(address, "GET", "/knowledge/notes?path=notes/hello.md");
    assert_eq!(status, 404);
    assert_eq!(body["error"], "note_not_found");

    // 3. Updating a missing note with a non-null expectedRevision returns 409 and does not create it.
    let (status, body) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({
            "path": "notes/hello.md",
            "content": "# Should Not Create",
            "expectedRevision": "deadbeef"
        })),
    );
    assert_eq!(status, 409);
    assert_eq!(body["error"], "revision_conflict");
    assert!(body["currentRevision"].is_null());
    assert!(!vault_dir.join("notes").join("hello.md").exists());

    // 4. Creating a new note with expectedRevision: null succeeds (201) with deterministic SHA-256 revision.
    let (status, created) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({
            "path": "notes/hello.md",
            "content": "# Hello\nVersion 1\n",
            "expectedRevision": null
        })),
    );
    assert_eq!(status, 201);
    assert_eq!(created["path"], "notes/hello.md");
    assert_eq!(created["content"], "# Hello\nVersion 1\n");
    let rev1 = created["revision"].as_str().unwrap().to_owned();
    assert_eq!(rev1.len(), 64);

    // 5. Reading returns exact content and matching revision.
    let (status, read_back) = call(address, "GET", "/knowledge/notes?path=notes%2Fhello.md");
    assert_eq!(status, 200);
    assert_eq!(read_back["content"], "# Hello\nVersion 1\n");
    assert_eq!(read_back["revision"], rev1);

    // 6. Creating over existing note with expectedRevision: null returns 409 and leaves file untouched.
    let (status, conflict) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({
            "path": "notes/hello.md",
            "content": "# Overwrite Attempt",
            "expectedRevision": null
        })),
    );
    assert_eq!(status, 409);
    assert_eq!(conflict["currentRevision"], rev1);
    assert_eq!(
        fs::read_to_string(vault_dir.join("notes").join("hello.md")).unwrap(),
        "# Hello\nVersion 1\n"
    );

    // 7. Conditional update with matching revision succeeds (200) and advances revision.
    let (status, updated) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({
            "path": "notes/hello.md",
            "content": "# Hello\nVersion 2\n",
            "expectedRevision": rev1
        })),
    );
    assert_eq!(status, 200);
    let rev2 = updated["revision"].as_str().unwrap().to_owned();
    assert_ne!(rev2, rev1);
    assert_eq!(
        fs::read_to_string(vault_dir.join("notes").join("hello.md")).unwrap(),
        "# Hello\nVersion 2\n"
    );

    // 8. Stale expectedRevision is rejected with 409 Conflict and file remains intact.
    let (status, stale) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({
            "path": "notes/hello.md",
            "content": "# Stale Write",
            "expectedRevision": rev1
        })),
    );
    assert_eq!(status, 409);
    assert_eq!(stale["error"], "revision_conflict");
    assert_eq!(stale["currentRevision"], rev2);
    assert_eq!(
        fs::read_to_string(vault_dir.join("notes").join("hello.md")).unwrap(),
        "# Hello\nVersion 2\n"
    );

    stop_core(&mut core, address);
}

#[test]
fn knowledge_notes_rejects_outside_vault_traversal_links_and_non_markdown() {
    let (directory, db) = workflow_fixture();
    let vault_dir = directory.0.join("Grimoire-next-dev").join("vault");
    fs::create_dir_all(&vault_dir).unwrap();
    let outside_note = directory.0.join("secret-outside.md");
    fs::write(&outside_note, "outside secret").unwrap();
    let hardlink_note = vault_dir.join("hardlinked.md");
    fs::hard_link(&outside_note, &hardlink_note).unwrap();

    let (mut core, address) = start_core(&directory, &db);

    for bad_path in [
        "../secret-outside.md",
        "sub/../../secret-outside.md",
        "/abs.md",
        "C:/abs.md",
    ] {
        let query = format!("/knowledge/notes?path={bad_path}");
        let (get_status, _) = call(address, "GET", &query);
        assert!(get_status == 400 || get_status == 403, "GET {bad_path} got {get_status}");

        let (put_status, _) = request_with_body(
            address,
            "PUT",
            "/knowledge/notes",
            Some(TOKEN),
            Some(json!({ "path": bad_path, "content": "x", "expectedRevision": null })),
        );
        assert!(put_status == 400 || put_status == 403, "PUT {bad_path} got {put_status}");
    }

    // Non-markdown extensions rejected with 400.
    for non_md in ["notes/config.json", "notes/script.txt", "notes/.md"] {
        let (put_status, _) = request_with_body(
            address,
            "PUT",
            "/knowledge/notes",
            Some(TOKEN),
            Some(json!({ "path": non_md, "content": "x", "expectedRevision": null })),
        );
        assert_eq!(put_status, 400, "PUT {non_md} should be 400");
    }

    // Hardlink inside vault is rejected with 403 and outside file stays untouched.
    let (get_hl, _) = call(address, "GET", "/knowledge/notes?path=hardlinked.md");
    assert_eq!(get_hl, 403);
    let (put_hl, _) = request_with_body(
        address,
        "PUT",
        "/knowledge/notes",
        Some(TOKEN),
        Some(json!({ "path": "hardlinked.md", "content": "tampered", "expectedRevision": null })),
    );
    assert_eq!(put_hl, 403);
    assert_eq!(fs::read_to_string(&outside_note).unwrap(), "outside secret");

    stop_core(&mut core, address);
}

#[test]
fn migration_import_is_idempotent_across_repeated_runs_and_requires_auth() {
    let (directory, db_path) = workflow_fixture();
    let (mut core, address) = start_core(&directory, &db_path);

    let payload = json!({
        "threads": [
            {
                "id": "legacy-child-1",
                "parentThreadId": "legacy-parent-1",
                "runs": [
                    {
                        "id": "legacy-child-run-1",
                        "status": "completed",
                        "providerId": "acp-synthetic",
                        "sessionId": "sess-child-1",
                        "outputText": "child done"
                    }
                ]
            },
            {
                "id": "legacy-parent-1",
                "runs": [
                    {
                        "id": "legacy-parent-run-1",
                        "status": "completed",
                        "providerId": "acp-synthetic",
                        "sessionId": "sess-parent-1",
                        "outputText": "parent done"
                    }
                ]
            }
        ],
        "inbox": [
            {
                "externalId": "legacy-q-1",
                "threadId": "legacy-parent-1",
                "question": "Approve deployment?",
                "answer": "Approved",
                "revision": 2,
                "status": "answered"
            },
            {
                "externalId": "legacy-q-2",
                "threadId": "legacy-parent-1",
                "question": "Next milestone?",
                "status": "open"
            }
        ]
    });

    // Unauthenticated import is rejected with 401.
    let (unauth_status, _) =
        request_with_body(address, "POST", "/migration/import", None, Some(payload.clone()));
    assert_eq!(unauth_status, 401);

    // First import inserts all records.
    let (status1, first) = post(address, "/migration/import", payload.clone());
    assert_eq!(status1, 200);
    assert_eq!(first["threadsImported"], 2);
    assert_eq!(first["threadsSkipped"], 0);
    assert_eq!(first["runsImported"], 2);
    assert_eq!(first["runsSkipped"], 0);
    assert_eq!(first["inboxImported"], 2);
    assert_eq!(first["inboxSkipped"], 0);

    // Second import with identical data produces zero duplicates.
    let (status2, second) = post(address, "/migration/import", payload);
    assert_eq!(status2, 200);
    assert_eq!(second["threadsImported"], 0);
    assert_eq!(second["threadsSkipped"], 2);
    assert_eq!(second["runsImported"], 0);
    assert_eq!(second["runsSkipped"], 2);
    assert_eq!(second["inboxImported"], 0);
    assert_eq!(second["inboxSkipped"], 2);

    let db = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM threads WHERE id LIKE 'legacy-%'"), 2);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM runs WHERE id LIKE 'legacy-%'"), 2);
    assert_eq!(count(&db, "SELECT COUNT(*) FROM local_inbox WHERE external_id LIKE 'legacy-%'"), 2);

    stop_core(&mut core, address);
}

fn wait_for_run_status(address: SocketAddr, run_id: &str, expected: &str) -> Value {
    // Longer than one request: a completion has been seen not to arrive in 5 s of a full run (cause not found).
    let deadline = Instant::now() + TIMEOUT * 4;
    while Instant::now() < deadline {
        let (status, body) = request(address, "GET", &format!("/runs/{run_id}"), Some(TOKEN));
        if status == 200 && body["status"] == expected {
            return body;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let (_, last) = request(address, "GET", &format!("/runs/{run_id}"), Some(TOKEN));
    panic!("run '{run_id}' did not reach status '{expected}'; last response: {last}");
}

#[test]
fn profiles_roles_crud_and_same_role_across_two_providers_records_immutable_snapshots() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m1-two-providers.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    // Bearer auth is required on all Profile, Role, and Run Snapshot endpoints.
    assert_eq!(request(address, "GET", "/profiles", None).0, 401);
    assert_eq!(request(address, "GET", "/roles", None).0, 401);
    assert_eq!(request(address, "GET", "/runs/nonexistent/snapshot", None).0, 401);
    assert_eq!(request(address, "GET", "/runs/nonexistent/snapshot", Some(TOKEN)).0, 404);

    // Create two profiles backed by two distinct providers.
    let (s1, prof_acp) = post(
        address,
        "/profiles",
        json!({
            "id": "prof-acp",
            "name": "ACP Developer",
            "providerId": "acp-synthetic",
            "model": "acp-model-1",
            "reasoning": "high",
            "permissionMode": "workspace_write",
            "requiredCapabilities": ["supportsCancel", "sessionIsolation"]
        }),
    );
    assert_eq!(s1, 201);
    assert_eq!(prof_acp["version"], 1);
    assert_eq!(prof_acp["status"], "active");

    let (s2, prof_cli) = post(
        address,
        "/profiles",
        json!({
            "id": "prof-cli",
            "name": "CLI Developer",
            "providerId": "cli-ndjson-synthetic",
            "model": "cli-model-1",
            "reasoning": "medium",
            "permissionMode": "workspace_write",
            "requiredCapabilities": ["supportsCancel", "supportsResume"]
        }),
    );
    assert_eq!(s2, 201);
    assert_eq!(prof_cli["version"], 1);

    let (list_status, list_body) = request(address, "GET", "/profiles", Some(TOKEN));
    assert_eq!(list_status, 200);
    assert_eq!(list_body["profiles"].as_array().unwrap().len(), 2);

    // Create a Role allowing both profiles with prof-acp as default, then update it to bump version.
    let (rs1, role_v1) = post(
        address,
        "/roles",
        json!({
            "id": "role-dev",
            "name": "Developer",
            "knowledgeRefPath": "Development/policies/Role Developer.md",
            "defaultProfileId": "prof-acp",
            "allowedProfileIds": ["prof-acp", "prof-cli"],
            "maxSpawnDepth": 2,
            "maxChildren": 3
        }),
    );
    assert_eq!(rs1, 201);
    assert_eq!(role_v1["version"], 1);

    let (rs2, role_v2) = request_with_body(
        address,
        "PUT",
        "/roles/role-dev",
        Some(TOKEN),
        Some(json!({ "name": "Developer v2" })),
    );
    assert_eq!(rs2, 200);
    assert_eq!(role_v2["version"], 2);
    assert_eq!(role_v2["name"], "Developer v2");

    // Run 1: same role using default profile (acp-synthetic).
    let (ts1, t1) = post(address, "/threads", json!({ "threadId": "thread-role-acp" }));
    assert_eq!(ts1, 201);
    let (run1_status, run1) = post(
        address,
        &format!("/threads/{}/runs", t1["id"].as_str().unwrap()),
        json!({
            "operationId": "op-m1-acp",
            "roleId": "role-dev",
            "prompt": "hello from acp profile"
        }),
    );
    assert_eq!(run1_status, 201);
    let run1_id = run1["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(run1["run"]["providerId"], "acp-synthetic");
    let final1 = wait_for_run_status(address, &run1_id, "completed");
    assert!(final1["run"]["outputText"].as_str().unwrap().contains("hello from acp profile"));

    let (snap1_status, snap1) = request(
        address,
        "GET",
        &format!("/runs/{run1_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(snap1_status, 200);
    assert_eq!(snap1["runId"], run1_id);
    assert_eq!(snap1["threadId"], "thread-role-acp");
    assert_eq!(snap1["providerId"], "acp-synthetic");
    assert_eq!(snap1["profileId"], "prof-acp");
    assert_eq!(snap1["profileVersion"], 1);
    assert_eq!(snap1["roleId"], "role-dev");
    assert_eq!(snap1["roleVersion"], 2);
    assert_eq!(snap1["model"], "acp-model-1");
    assert_eq!(snap1["reasoning"], "high");
    assert_eq!(snap1["knowledgeRefPath"], "Development/policies/Role Developer.md");

    // Run 2: same role overridden with explicit profileId (cli-ndjson-synthetic).
    let (ts2, t2) = post(address, "/threads", json!({ "threadId": "thread-role-cli" }));
    assert_eq!(ts2, 201);
    let (run2_status, run2) = post(
        address,
        &format!("/threads/{}/runs", t2["id"].as_str().unwrap()),
        json!({
            "operationId": "op-m1-cli",
            "roleId": "role-dev",
            "profileId": "prof-cli",
            "prompt": "hello from cli profile"
        }),
    );
    assert_eq!(run2_status, 201);
    let run2_id = run2["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(run2["run"]["providerId"], "cli-ndjson-synthetic");
    let final2 = wait_for_run_status(address, &run2_id, "completed");
    assert!(final2["run"]["outputText"].as_str().unwrap().contains("hello from cli profile"));

    let (snap2_status, snap2) = request(
        address,
        "GET",
        &format!("/runs/{run2_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(snap2_status, 200);
    assert_eq!(snap2["providerId"], "cli-ndjson-synthetic");
    assert_eq!(snap2["profileId"], "prof-cli");
    assert_eq!(snap2["profileVersion"], 1);
    assert_eq!(snap2["roleId"], "role-dev");
    assert_eq!(snap2["roleVersion"], 2);
    assert_eq!(snap2["model"], "cli-model-1");
    assert_eq!(snap2["reasoning"], "medium");

    stop_core(&mut core, address);
}

#[test]
fn child_thread_explicit_profile_override_and_legacy_fallback() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m1-child-override.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-parent",
                "name": "Parent ACP",
                "providerId": "acp-synthetic",
                "model": "parent-m"
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-child",
                "name": "Child CLI",
                "providerId": "cli-ndjson-synthetic",
                "model": "child-m"
            }),
        )
        .0,
        201
    );

    // Parent thread runs with prof-parent.
    let (ps, parent) = post(address, "/threads", json!({ "threadId": "parent-m1" }));
    assert_eq!(ps, 201);
    let parent_id = parent["id"].as_str().unwrap();
    let (prs, parent_run) = post(
        address,
        &format!("/threads/{parent_id}/runs"),
        json!({
            "operationId": "op-parent-run",
            "profileId": "prof-parent",
            "prompt": "parent work"
        }),
    );
    assert_eq!(prs, 201);
    wait_for_run_status(address, parent_run["run"]["id"].as_str().unwrap(), "completed");

    // Child thread created with parentThreadId and explicit different profileId.
    let (cs, child) = post(
        address,
        "/threads",
        json!({ "threadId": "child-m1", "parentThreadId": parent_id }),
    );
    assert_eq!(cs, 201);
    assert_eq!(child["parentThreadId"], parent_id);
    let (crs, child_run) = post(
        address,
        "/threads/child-m1/runs",
        json!({
            "operationId": "op-child-run",
            "profileId": "prof-child",
            "prompt": "child work"
        }),
    );
    assert_eq!(crs, 201);
    let child_run_id = child_run["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &child_run_id, "completed");

    let (snap_s, child_snap) = request(
        address,
        "GET",
        &format!("/runs/{child_run_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(snap_s, 200);
    assert_eq!(child_snap["profileId"], "prof-child");
    assert_eq!(child_snap["providerId"], "cli-ndjson-synthetic");
    assert_eq!(child_snap["spawnSource"], "child_spawn");

    // Legacy direct providerId without profile/role still works identically.
    let (ls, legacy_thread) = post(address, "/threads", json!({ "threadId": "legacy-direct" }));
    assert_eq!(ls, 201);
    let (lrs, legacy_run) = post(
        address,
        &format!("/threads/{}/runs", legacy_thread["id"].as_str().unwrap()),
        json!({
            "operationId": "op-legacy-direct",
            "providerId": "acp-synthetic",
            "prompt": "legacy direct run"
        }),
    );
    assert_eq!(lrs, 201);
    let legacy_run_id = legacy_run["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &legacy_run_id, "completed");
    let (lsnap_s, lsnap) = request(
        address,
        "GET",
        &format!("/runs/{legacy_run_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(lsnap_s, 200);
    assert!(lsnap["profileId"].is_null());
    assert!(lsnap["roleId"].is_null());
    assert_eq!(lsnap["providerId"], "acp-synthetic");
    assert_eq!(lsnap["spawnSource"], "direct");

    stop_core(&mut core, address);
}

#[test]
fn resolver_rejects_limit_exceeded_unsupported_constraints_disallowed_and_deprecated_fail_closed() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m1-fail-closed.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    // Active valid profile with maxChildren = 1.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-ok",
                "name": "OK Profile",
                "providerId": "acp-synthetic",
                "permissionMode": "read_only",
                "maxChildren": 1
            }),
        )
        .0,
        201
    );
    // Active profile not listed in role's allowedProfileIds.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-other",
                "name": "Other Profile",
                "providerId": "cli-ndjson-synthetic"
            }),
        )
        .0,
        201
    );
    // Profile with unsupported capability.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-bad-cap",
                "name": "Unsupported Cap",
                "providerId": "acp-synthetic",
                "requiredCapabilities": ["nonexistent_hardware_isolation"]
            }),
        )
        .0,
        201
    );
    // Profile targeting cli-unsupported with workspace_write permissionMode.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-bad-perm",
                "name": "Unsupported Perm",
                "providerId": "cli-unsupported",
                "permissionMode": "workspace_write"
            }),
        )
        .0,
        201
    );
    // Deprecated profile.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-dep",
                "name": "Deprecated Profile",
                "providerId": "acp-synthetic"
            }),
        )
        .0,
        201
    );
    let (dep_s, dep_body) = request(address, "POST", "/profiles/prof-dep/deprecate", Some(TOKEN));
    assert_eq!(dep_s, 200);
    assert_eq!(dep_body["status"], "deprecated");

    // Role restricting allowedProfileIds to ["prof-ok"] and maxSpawnDepth = 1, maxChildren = 1.
    assert_eq!(
        post(
            address,
            "/roles",
            json!({
                "id": "role-strict",
                "name": "Strict Role",
                "defaultProfileId": "prof-ok",
                "allowedProfileIds": ["prof-ok"],
                "maxSpawnDepth": 1,
                "maxChildren": 1
            }),
        )
        .0,
        201
    );

    let (_, root) = post(address, "/threads", json!({ "threadId": "root-strict" }));
    let root_id = root["id"].as_str().unwrap();

    // 1. Disallowed profile for role -> 403 profile_not_allowed.
    let (s, body) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-disallowed",
            "roleId": "role-strict",
            "profileId": "prof-other",
            "prompt": "should fail"
        }),
    );
    assert_eq!(s, 403);
    assert_eq!(body["error"], "profile_not_allowed");

    // 2. Deprecated profile -> 409 profile_deprecated.
    let (s, body) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-deprecated",
            "profileId": "prof-dep",
            "prompt": "should fail"
        }),
    );
    assert_eq!(s, 409);
    assert_eq!(body["error"], "profile_deprecated");

    // 3. Unsupported required capability -> 403 unsupported_required_constraint.
    let (s, body) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-bad-cap",
            "profileId": "prof-bad-cap",
            "prompt": "should fail"
        }),
    );
    assert_eq!(s, 403);
    assert_eq!(body["error"], "unsupported_required_constraint");

    // 4. Unsupported provider / permissionMode -> 403 unsupported_required_constraint.
    let (s, body) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-bad-perm",
            "profileId": "prof-bad-perm",
            "prompt": "should fail"
        }),
    );
    assert_eq!(s, 403);
    assert_eq!(body["error"], "unsupported_required_constraint");

    // 5. Permission escalation above profile read_only -> 403 unsupported_required_constraint.
    let (s, body) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-escalate",
            "profileId": "prof-ok",
            "permissionMode": "workspace_write",
            "prompt": "should fail"
        }),
    );
    assert_eq!(s, 403);
    assert_eq!(body["error"], "unsupported_required_constraint");

    // Verify none of the rejected attempts created a run.
    let (_, snap_before) = request(address, "GET", "/snapshot", Some(TOKEN));
    assert_eq!(snap_before["runs"].as_array().unwrap().len(), 0);

    // Now run root-strict with role-strict (succeeds, records maxChildren=1, maxSpawnDepth=1).
    let (rs, root_run) = post(
        address,
        &format!("/threads/{root_id}/runs"),
        json!({
            "operationId": "op-root-ok",
            "roleId": "role-strict",
            "prompt": "root ok"
        }),
    );
    assert_eq!(rs, 201);
    wait_for_run_status(address, root_run["run"]["id"].as_str().unwrap(), "completed");

    // First child succeeds (depth = 1, children = 1).
    let (c1s, _) = post(
        address,
        "/threads",
        json!({ "threadId": "child-strict-1", "parentThreadId": root_id }),
    );
    assert_eq!(c1s, 201);

    // Second child exceeds maxChildren = 1 -> 403 limit_exceeded.
    let (c2s, c2_body) = post(
        address,
        "/threads",
        json!({ "threadId": "child-strict-2", "parentThreadId": root_id }),
    );
    assert_eq!(c2s, 403);
    assert_eq!(c2_body["error"], "limit_exceeded");

    // Grandchild under child-strict-1 exceeds maxSpawnDepth = 1 -> 403 limit_exceeded.
    let (c1rs, c1_run) = post(
        address,
        "/threads/child-strict-1/runs",
        json!({
            "operationId": "op-child1-ok",
            "roleId": "role-strict",
            "prompt": "child 1 ok"
        }),
    );
    assert_eq!(c1rs, 201);
    wait_for_run_status(address, c1_run["run"]["id"].as_str().unwrap(), "completed");

    let (gc_s, gc_body) = post(
        address,
        "/threads",
        json!({ "threadId": "grandchild-strict", "parentThreadId": "child-strict-1" }),
    );
    assert_eq!(gc_s, 403);
    assert_eq!(gc_body["error"], "limit_exceeded");

    stop_core(&mut core, address);
}

#[test]
fn profile_update_deprecate_and_core_restart_preserve_snapshots_threads_and_inbox() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m1-nondestructive.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "prof-mutable",
                "name": "Mutable Profile v1",
                "providerId": "acp-synthetic",
                "model": "model-v1",
                "reasoning": "low",
                "permissionMode": "workspace_write"
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/roles",
            json!({
                "id": "role-stable",
                "name": "Stable Role",
                "knowledgeRefPath": "roles/stable.md",
                "defaultProfileId": "prof-mutable"
            }),
        )
        .0,
        201
    );

    let (_, thread) = post(address, "/threads", json!({ "threadId": "thread-keep" }));
    let thread_id = thread["id"].as_str().unwrap().to_owned();
    let (rs, run) = post(
        address,
        &format!("/threads/{thread_id}/runs"),
        json!({
            "operationId": "op-keep-1",
            "roleId": "role-stable",
            "prompt": "preserve me"
        }),
    );
    assert_eq!(rs, 201);
    let run_id = run["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &run_id, "completed");

    // Add and answer an inbox question on this thread.
    let (qs, q) = post(
        address,
        &format!("/fixtures/threads/{thread_id}/inbox"),
        json!({ "operationId": "op-ask-keep", "question": "Keep this inbox item?" }),
    );
    assert_eq!(qs, 201);
    let ext_id = q["externalId"].as_str().unwrap().to_owned();
    let (as_, ans) = post(
        address,
        &format!("/fixtures/threads/{thread_id}/inbox/{ext_id}/answer"),
        json!({ "operationId": "op-ans-keep", "expectedRevision": 1, "answer": "Yes keep it" }),
    );
    assert_eq!(as_, 200);
    assert_eq!(ans["status"], "answered");

    // Capture immutable snapshot before profile update & deprecation.
    let (s_before, snap_before) = request(
        address,
        "GET",
        &format!("/runs/{run_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(s_before, 200);
    assert_eq!(snap_before["profileVersion"], 1);
    assert_eq!(snap_before["providerId"], "acp-synthetic");
    assert_eq!(snap_before["model"], "model-v1");

    // Update profile to a different provider and model, then deprecate it.
    let (us, updated_prof) = request_with_body(
        address,
        "PUT",
        "/profiles/prof-mutable",
        Some(TOKEN),
        Some(json!({
            "name": "Mutable Profile v2",
            "providerId": "cli-ndjson-synthetic",
            "model": "model-v2",
            "reasoning": "high"
        })),
    );
    assert_eq!(us, 200);
    assert_eq!(updated_prof["version"], 2);
    assert_eq!(updated_prof["providerId"], "cli-ndjson-synthetic");

    let (ds, deprecated_prof) = request(
        address,
        "POST",
        "/profiles/prof-mutable/deprecate",
        Some(TOKEN),
    );
    assert_eq!(ds, 200);
    assert_eq!(deprecated_prof["status"], "deprecated");
    assert_eq!(deprecated_prof["version"], 3);

    // Restart Core cleanly against the same SQLite DB.
    stop_core(&mut core, address);
    let (mut core2, address2) = start_core(&dir, &db_path);

    // Snapshot is unchanged after profile update, deprecation, and restart.
    let (s_after, snap_after) = request(
        address2,
        "GET",
        &format!("/runs/{run_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(s_after, 200);
    assert_eq!(snap_after, snap_before);

    // Thread, run, and inbox item remain intact after restart.
    let (gs, full_snap) = request(address2, "GET", "/snapshot", Some(TOKEN));
    assert_eq!(gs, 200);
    assert!(
        full_snap["threads"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == thread_id)
    );
    assert!(
        full_snap["runs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == run_id && r["status"] == "completed")
    );
    assert!(
        full_snap["inbox"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["externalId"] == ext_id && item["answer"] == "Yes keep it")
    );

    stop_core(&mut core2, address2);

    // Verify SQLite immutability trigger blocks direct mutation of run_snapshots.
    let db = Connection::open(&db_path).unwrap();
    let update_err = db.execute(
        "UPDATE run_snapshots SET provider_id = 'tampered' WHERE run_id = ?1",
        [&run_id],
    );
    assert!(update_err.is_err());
}

#[test]
fn m2_agent_preserves_id_and_memory_refs_across_profile_switch_and_records_immutable_snapshot() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m2-agent-profile-switch.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    // Create two profiles backed by two distinct providers.
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "m2-prof-acp",
                "name": "M2 ACP Profile",
                "providerId": "acp-synthetic",
                "model": "acp-m2",
                "permissionMode": "workspace_write"
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/profiles",
            json!({
                "id": "m2-prof-cli",
                "name": "M2 CLI Profile",
                "providerId": "cli-ndjson-synthetic",
                "model": "cli-m2",
                "permissionMode": "workspace_write"
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/roles",
            json!({
                "id": "m2-role-dev",
                "name": "M2 Developer",
                "knowledgeRefPath": "roles/m2-dev.md"
            }),
        )
        .0,
        201
    );

    let (ps, proj) = post(
        address,
        "/projects",
        json!({
            "id": "proj-alpha",
            "name": "Project Alpha",
            "rootScopePath": "projects/alpha",
            "isolationMode": "job_object_process",
            "defaultRoleId": "m2-role-dev"
        }),
    );
    assert_eq!(ps, 201);
    assert_eq!(proj["id"], "proj-alpha");
    assert_eq!(proj["isolationBoundary"]["logicalSeparation"], true);
    assert_eq!(proj["isolationBoundary"]["osSandbox"], false);
    assert_eq!(proj["isolationBoundary"]["processOwnership"], "windows_job_object");

    let (as_, agent) = post(
        address,
        "/agents",
        json!({
            "id": "agent-alpha-1",
            "name": "Alpha Builder",
            "projectId": "proj-alpha",
            "roleId": "m2-role-dev",
            "profileId": "m2-prof-acp",
            "memoryRefs": ["memory/alpha-arch.md", "memory/alpha-log.md"],
            "status": "active"
        }),
    );
    assert_eq!(as_, 201);
    assert_eq!(agent["id"], "agent-alpha-1");
    assert_eq!(agent["version"], 1);
    assert_eq!(
        agent["memoryRefs"],
        json!(["memory/alpha-arch.md", "memory/alpha-log.md"])
    );

    // Run 1 with ACP profile.
    let (ts1, thread1) = post(
        address,
        "/threads",
        json!({
            "threadId": "thread-alpha-1",
            "projectId": "proj-alpha",
            "agentId": "agent-alpha-1"
        }),
    );
    assert_eq!(ts1, 201);
    assert_eq!(thread1["projectId"], "proj-alpha");
    assert_eq!(thread1["agentId"], "agent-alpha-1");

    let (rs1, run1) = post(
        address,
        "/threads/thread-alpha-1/runs",
        json!({
            "operationId": "op-m2-switch-1",
            "prompt": "hello from acp"
        }),
    );
    assert_eq!(rs1, 201);
    let run1_id = run1["run"]["id"].as_str().unwrap().to_owned();
    assert_eq!(run1["run"]["projectId"], "proj-alpha");
    assert_eq!(run1["run"]["agentId"], "agent-alpha-1");
    wait_for_run_status(address, &run1_id, "completed");

    let (ss1, snap1) = request(
        address,
        "GET",
        &format!("/runs/{run1_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(ss1, 200);
    assert_eq!(snap1["projectId"], "proj-alpha");
    assert_eq!(snap1["agentId"], "agent-alpha-1");
    assert_eq!(snap1["agentVersion"], 1);
    assert_eq!(snap1["providerId"], "acp-synthetic");
    assert_eq!(
        snap1["memoryRefs"],
        json!(["memory/alpha-arch.md", "memory/alpha-log.md"])
    );
    assert_eq!(snap1["isolationBoundary"]["logicalSeparation"], true);
    assert_eq!(snap1["isolationBoundary"]["osSandbox"], false);

    // Switch Agent profile to CLI NDJSON provider without modifying memoryRefs.
    let (us, updated_agent) = request_with_body(
        address,
        "PUT",
        "/agents/agent-alpha-1",
        Some(TOKEN),
        Some(json!({
            "profileId": "m2-prof-cli"
        })),
    );
    assert_eq!(us, 200);
    assert_eq!(updated_agent["id"], "agent-alpha-1");
    assert_eq!(updated_agent["profileId"], "m2-prof-cli");
    assert_eq!(updated_agent["version"], 2);
    assert_eq!(
        updated_agent["memoryRefs"],
        json!(["memory/alpha-arch.md", "memory/alpha-log.md"])
    );

    // Run 2 with same Agent after profile switch.
    let (rs2, run2) = post(
        address,
        "/threads/thread-alpha-1/runs",
        json!({
            "operationId": "op-m2-switch-2",
            "prompt": "hello from cli"
        }),
    );
    assert_eq!(rs2, 201);
    let run2_id = run2["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &run2_id, "completed");

    let (ss2, snap2) = request(
        address,
        "GET",
        &format!("/runs/{run2_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(ss2, 200);
    assert_eq!(snap2["projectId"], "proj-alpha");
    assert_eq!(snap2["agentId"], "agent-alpha-1");
    assert_eq!(snap2["agentVersion"], 2);
    assert_eq!(snap2["providerId"], "cli-ndjson-synthetic");
    assert_eq!(
        snap2["memoryRefs"],
        json!(["memory/alpha-arch.md", "memory/alpha-log.md"])
    );

    // Snapshot 1 remains immutable.
    let (ss1_after, snap1_after) = request(
        address,
        "GET",
        &format!("/runs/{run1_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(ss1_after, 200);
    assert_eq!(snap1_after, snap1);

    stop_core(&mut core, address);
}

#[test]
fn m2_agentless_run_works_and_isolation_boundary_distinguishes_logical_vs_os_sandbox() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m2-agentless-isolation.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    // Auth required on all M2 routes.
    assert_eq!(request(address, "GET", "/projects", None).0, 401);
    assert_eq!(request(address, "GET", "/agents", None).0, 401);
    assert_eq!(request(address, "GET", "/session-leases", None).0, 401);

    // Agentless / projectless thread & run still works identically to M1.
    let (ts, thread) = post(address, "/threads", json!({ "threadId": "thread-agentless" }));
    assert_eq!(ts, 201);
    assert!(thread.get("projectId").is_none());
    assert!(thread.get("agentId").is_none());

    let (rs, run) = post(
        address,
        "/threads/thread-agentless/runs",
        json!({
            "operationId": "op-agentless-1",
            "providerId": "acp-synthetic",
            "prompt": "run without agent"
        }),
    );
    assert_eq!(rs, 201);
    let run_id = run["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &run_id, "completed");

    let (ss, snap) = request(
        address,
        "GET",
        &format!("/runs/{run_id}/snapshot"),
        Some(TOKEN),
    );
    assert_eq!(ss, 200);
    assert!(snap["projectId"].is_null());
    assert!(snap["agentId"].is_null());
    assert_eq!(snap["isolationBoundary"]["logicalSeparation"], false);
    assert_eq!(snap["isolationBoundary"]["osSandbox"], false);
    assert_eq!(
        snap["isolationBoundary"]["processOwnership"],
        "windows_job_object"
    );
    assert!(
        snap["isolationBoundary"]["summary"]
            .as_str()
            .unwrap()
            .contains("no OS sandbox")
    );

    // Project isolation endpoint explicitly distinguishes logical separation vs OS sandbox.
    for mode in ["logical_only", "job_object_process", "isolated_dev_vault"] {
        let pid = format!("proj-{mode}");
        let (ps, proj) = post(
            address,
            "/projects",
            json!({
                "id": pid,
                "name": format!("Project {mode}"),
                "isolationMode": mode
            }),
        );
        assert_eq!(ps, 201);
        assert_eq!(proj["isolationBoundary"]["isolationMode"], mode);
        assert_eq!(proj["isolationBoundary"]["logicalSeparation"], true);
        assert_eq!(proj["isolationBoundary"]["osSandbox"], false);
        assert_eq!(
            proj["isolationBoundary"]["processOwnership"],
            "windows_job_object"
        );

        let (is, iso) = request(
            address,
            "GET",
            &format!("/projects/{pid}/isolation"),
            Some(TOKEN),
        );
        assert_eq!(is, 200);
        assert_eq!(iso, proj["isolationBoundary"]);
    }

    stop_core(&mut core, address);
}

#[test]
fn m2_100_dormant_agents_spawn_zero_cli_processes() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m2-100-dormant.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    let (ds_before, diag_before) =
        request(address, "GET", "/fixtures/diagnostics/handles", Some(TOKEN));
    assert_eq!(ds_before, 200);
    assert_eq!(diag_before["activeJobs"], 0);

    assert_eq!(
        post(
            address,
            "/projects",
            json!({
                "id": "proj-dormant-100",
                "name": "Dormant Scale Project",
                "isolationMode": "logical_only"
            }),
        )
        .0,
        201
    );

    for i in 0..100 {
        let (as_, agent) = post(
            address,
            "/agents",
            json!({
                "id": format!("dormant-agent-{i:03}"),
                "name": format!("Dormant Agent {i}"),
                "projectId": "proj-dormant-100",
                "status": "dormant"
            }),
        );
        assert_eq!(as_, 201);
        assert_eq!(agent["status"], "dormant");
    }

    let (ls, list_body) = request(
        address,
        "GET",
        "/agents?projectId=proj-dormant-100",
        Some(TOKEN),
    );
    assert_eq!(ls, 200);
    assert_eq!(list_body["agents"].as_array().unwrap().len(), 100);

    let (ds_after, diag_after) =
        request(address, "GET", "/fixtures/diagnostics/handles", Some(TOKEN));
    assert_eq!(ds_after, 200);
    assert_eq!(diag_after["activeJobs"], 0);

    let (leases_status, leases_body) = request(address, "GET", "/session-leases", Some(TOKEN));
    assert_eq!(leases_status, 200);
    assert_eq!(leases_body["leases"].as_array().unwrap().len(), 0);

    stop_core(&mut core, address);
}

#[test]
fn m2_project_scope_isolation_rejects_cross_project_agent_and_memory_refs_zero_mixing() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m2-project-isolation.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    assert_eq!(
        post(
            address,
            "/projects",
            json!({
                "id": "proj-a",
                "name": "Project A",
                "authorizedMemoryRefs": ["memory/a-only.md"]
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/projects",
            json!({
                "id": "proj-b",
                "name": "Project B",
                "authorizedMemoryRefs": ["memory/b-only.md"]
            }),
        )
        .0,
        201
    );

    // Creating an agent in Project A referencing Project B's memory is forbidden.
    let (bad_agent_status, bad_agent_body) = post(
        address,
        "/agents",
        json!({
            "id": "agent-a-bad",
            "name": "Bad Agent",
            "projectId": "proj-a",
            "memoryRefs": ["memory/b-only.md"]
        }),
    );
    assert_eq!(bad_agent_status, 403);
    assert_eq!(bad_agent_body["error"], "project_scope_violation");

    // Valid agents in each project.
    assert_eq!(
        post(
            address,
            "/agents",
            json!({
                "id": "agent-a",
                "name": "Agent A",
                "projectId": "proj-a",
                "memoryRefs": ["memory/a-only.md"]
            }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/agents",
            json!({
                "id": "agent-b",
                "name": "Agent B",
                "projectId": "proj-b",
                "memoryRefs": ["memory/b-only.md"]
            }),
        )
        .0,
        201
    );

    // Cross-project thread creation rejected with 403.
    let (bad_thread_status, bad_thread_body) = post(
        address,
        "/threads",
        json!({
            "threadId": "thread-cross",
            "projectId": "proj-a",
            "agentId": "agent-b"
        }),
    );
    assert_eq!(bad_thread_status, 403);
    assert_eq!(bad_thread_body["error"], "project_scope_violation");

    // Valid threads in A and B.
    assert_eq!(
        post(
            address,
            "/threads",
            json!({ "threadId": "thread-a", "projectId": "proj-a" }),
        )
        .0,
        201
    );
    assert_eq!(
        post(
            address,
            "/threads",
            json!({ "threadId": "thread-b", "projectId": "proj-b" }),
        )
        .0,
        201
    );

    // Cross-project agent on Run in Project A thread -> 403.
    let (bad_run_agent_s, bad_run_agent_b) = post(
        address,
        "/threads/thread-a/runs",
        json!({
            "operationId": "op-cross-agent",
            "providerId": "acp-synthetic",
            "agentId": "agent-b",
            "prompt": "cross agent"
        }),
    );
    assert_eq!(bad_run_agent_s, 403);
    assert_eq!(bad_run_agent_b["error"], "project_scope_violation");

    // Cross-project memoryRef on Run in Project A thread -> 403.
    let (bad_run_mem_s, bad_run_mem_b) = post(
        address,
        "/threads/thread-a/runs",
        json!({
            "operationId": "op-cross-mem",
            "providerId": "acp-synthetic",
            "agentId": "agent-a",
            "memoryRefs": ["memory/b-only.md"],
            "prompt": "cross memory"
        }),
    );
    assert_eq!(bad_run_mem_s, 403);
    assert_eq!(bad_run_mem_b["error"], "project_scope_violation");

    // Run valid runs in A and B and verify project-scoped listing/snapshot have zero mixing.
    let (ra_s, ra) = post(
        address,
        "/threads/thread-a/runs",
        json!({
            "operationId": "op-ok-a",
            "providerId": "acp-synthetic",
            "agentId": "agent-a",
            "prompt": "ok a"
        }),
    );
    assert_eq!(ra_s, 201);
    wait_for_run_status(address, ra["run"]["id"].as_str().unwrap(), "completed");

    let (rb_s, rb) = post(
        address,
        "/threads/thread-b/runs",
        json!({
            "operationId": "op-ok-b",
            "providerId": "acp-synthetic",
            "agentId": "agent-b",
            "prompt": "ok b"
        }),
    );
    assert_eq!(rb_s, 201);
    wait_for_run_status(address, rb["run"]["id"].as_str().unwrap(), "completed");

    let (la_s, agents_a) = request(address, "GET", "/agents?projectId=proj-a", Some(TOKEN));
    assert_eq!(la_s, 200);
    let agents_a_list = agents_a["agents"].as_array().unwrap();
    assert_eq!(agents_a_list.len(), 1);
    assert_eq!(agents_a_list[0]["id"], "agent-a");

    let (sa_s, snap_a) = request(address, "GET", "/snapshot?projectId=proj-a", Some(TOKEN));
    assert_eq!(sa_s, 200);
    assert_eq!(snap_a["threads"].as_array().unwrap().len(), 1);
    assert_eq!(snap_a["threads"][0]["id"], "thread-a");
    assert_eq!(snap_a["runs"].as_array().unwrap().len(), 1);
    assert_eq!(snap_a["runs"][0]["projectId"], "proj-a");

    stop_core(&mut core, address);
}

#[test]
fn m2_session_lease_rejects_concurrent_write_409_and_releases_on_cancel_complete_and_restart() {
    let dir = FixtureDirectory::new();
    fs::create_dir_all(dir.db_dir()).unwrap();
    let db_path = dir.db_dir().join("m2-session-lease.sqlite3");
    let (mut core, address) = start_core(&dir, &db_path);

    assert_eq!(
        post(address, "/threads", json!({ "threadId": "thread-lease-1" })).0,
        201
    );
    assert_eq!(
        post(address, "/threads", json!({ "threadId": "thread-lease-2" })).0,
        201
    );

    // 1. Seed a native session and confirm lease is released on completion.
    let (r1s, r1) = post(
        address,
        "/threads/thread-lease-1/runs",
        json!({
            "operationId": "op-lease-seed",
            "providerId": "acp-synthetic",
            "prompt": "seed session"
        }),
    );
    assert_eq!(r1s, 201);
    let r1_id = r1["run"]["id"].as_str().unwrap().to_owned();
    let r1_done = wait_for_run_status(address, &r1_id, "completed");
    let native_session_id = r1_done["run"]["sessionId"].as_str().unwrap().to_owned();

    let (ls0, leases0) = request(address, "GET", "/session-leases", Some(TOKEN));
    assert_eq!(ls0, 200);
    assert_eq!(leases0["leases"].as_array().unwrap().len(), 0);

    // 2. Start a long-running run holding the lease on native_session_id.
    let (r2s, r2) = post(
        address,
        "/threads/thread-lease-1/runs",
        json!({
            "operationId": "op-lease-hold",
            "providerId": "acp-synthetic",
            "resumeSessionId": native_session_id,
            "prompt": "[slow-cancel] hold session lease"
        }),
    );
    assert_eq!(r2s, 201);
    let r2_id = r2["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &r2_id, "running");

    // Verify lease is active.
    let (ls1, leases1) = request(address, "GET", "/session-leases", Some(TOKEN));
    assert_eq!(ls1, 200);
    assert_eq!(leases1["leases"].as_array().unwrap().len(), 1);
    assert_eq!(leases1["leases"][0]["runId"], r2_id);

    // 3. Concurrent write to the same (provider_id, native_session_id) MUST be rejected with 409 before spawning!
    let (r3s, r3_err) = post(
        address,
        "/threads/thread-lease-2/runs",
        json!({
            "operationId": "op-lease-conflict",
            "providerId": "acp-synthetic",
            "resumeSessionId": native_session_id,
            "prompt": "concurrent write attempt"
        }),
    );
    assert_eq!(r3s, 409);
    assert_eq!(r3_err["error"], "session_lease_conflict");

    // Only the single holding run's job should be active.
    let (_, diag_during) = request(address, "GET", "/fixtures/diagnostics/handles", Some(TOKEN));
    assert_eq!(diag_during["activeJobs"], 1);

    // 4. Cancel Run 2 -> lease is released -> follow-up Run 4 succeeds.
    let (cs, cancelled) = request(
        address,
        "POST",
        &format!("/runs/{r2_id}/cancel"),
        Some(TOKEN),
    );
    assert_eq!(cs, 200);
    assert_eq!(cancelled["status"], "cancelled");

    let (ls2, leases2) = request(address, "GET", "/session-leases", Some(TOKEN));
    assert_eq!(ls2, 200);
    assert_eq!(leases2["leases"].as_array().unwrap().len(), 0);

    let (r4s, r4) = post(
        address,
        "/threads/thread-lease-2/runs",
        json!({
            "operationId": "op-lease-after-cancel",
            "providerId": "acp-synthetic",
            "resumeSessionId": native_session_id,
            "prompt": "after cancel"
        }),
    );
    assert_eq!(r4s, 201);
    let r4_id = r4["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &r4_id, "completed");

    // 5. Simulate Core crash while lease is held -> restart orphan reconciliation releases lease!
    let (r5s, r5) = post(
        address,
        "/threads/thread-lease-1/runs",
        json!({
            "operationId": "op-lease-orphan",
            "providerId": "acp-synthetic",
            "resumeSessionId": native_session_id,
            "prompt": "[slow-cancel] crash before release"
        }),
    );
    assert_eq!(r5s, 201);
    let r5_id = r5["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &r5_id, "running");

    // Abruptly kill Core process (no graceful shutdown).
    let _ = core.0.kill();
    let _ = core.0.wait();

    // Restart Core on the same DB -> orphan run becomes failed and its lease is released.
    let (mut core2, address2) = start_core(&dir, &db_path);
    let (r5_after_s, r5_after) = request(
        address2,
        "GET",
        &format!("/runs/{r5_id}"),
        Some(TOKEN),
    );
    assert_eq!(r5_after_s, 200);
    assert_eq!(r5_after["status"], "failed");

    let (ls3, leases3) = request(address2, "GET", "/session-leases", Some(TOKEN));
    assert_eq!(ls3, 200);
    assert_eq!(leases3["leases"].as_array().unwrap().len(), 0);

    // Follow-up Run 6 on the same native_session_id succeeds after restart reconciliation.
    let (r6s, r6) = post(
        address2,
        "/threads/thread-lease-2/runs",
        json!({
            "operationId": "op-lease-after-restart",
            "providerId": "acp-synthetic",
            "resumeSessionId": native_session_id,
            "prompt": "after restart"
        }),
    );
    assert_eq!(r6s, 201);
    let r6_id = r6["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address2, &r6_id, "completed");

    stop_core(&mut core2, address2);
}

#[test]
fn a_second_core_cannot_open_the_same_database() {
    let (directory, db_path) = workflow_fixture();
    let (_core, _) = start_core(&directory, &db_path);
    let second = directory
        .command("127.0.0.1:0")
        .env("GRIMOIRE_CORE_TOKEN", TOKEN)
        .env("GRIMOIRE_CORE_DB_PATH", &db_path)
        .output()
        .unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already using this database"));
}

// Provider sessions: a process that outlives its run while it has background tasks.

fn session_fixture(name: &str) -> (FixtureDirectory, PathBuf) {
    let directory = FixtureDirectory::new();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let db = directory.db_dir().join(format!("{name}.sqlite3"));
    (directory, db)
}

fn create_thread_named(address: SocketAddr, thread: &str) {
    assert_eq!(post(address, "/threads", json!({ "threadId": thread })).0, 201);
}

fn turn(address: SocketAddr, thread: &str, operation: &str, prompt: &str, extra: Value) -> (u16, Value) {
    let mut body = json!({ "operationId": operation, "providerId": "session-synthetic", "prompt": prompt });
    for (key, value) in extra.as_object().unwrap() {
        body[key] = value.clone();
    }
    post(address, &format!("/threads/{thread}/runs"), body)
}

/// A turn that must be accepted and complete; returns the finished run.
fn completed_turn(address: SocketAddr, thread: &str, operation: &str, prompt: &str, extra: Value) -> Value {
    let (status, created) = turn(address, thread, operation, prompt, extra);
    assert_eq!(status, 201, "{created}");
    wait_for_run_status(address, created["run"]["id"].as_str().unwrap(), "completed")
}

fn sessions(address: SocketAddr) -> Vec<Value> {
    let (status, body) = call(address, "GET", "/provider-sessions");
    assert_eq!(status, 200);
    body["sessions"].as_array().unwrap().clone()
}

fn provider_usage_body(address: SocketAddr) -> Value {
    let (status, body) = call(address, "GET", "/provider-usage");
    assert_eq!(status, 200);
    body
}

fn provider_usage(address: SocketAddr) -> Value {
    provider_usage_body(address)["providers"].clone()
}

#[test]
fn a_rate_limit_a_session_reports_is_kept_for_the_plugin() {
    let (directory, db) = session_fixture("session-rate-limit");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "limits");
    assert_eq!(provider_usage(address), json!({}));

    completed_turn(address, "limits", "rate-1", "[rate] go", json!({}));

    let entries = provider_usage(address)["session-synthetic"].as_array().unwrap().clone();
    // One entry per window the provider names; the later report replaces the earlier.
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["payload"]["utilization"], 0.9);
    assert!(entries[0]["observedAt"].as_u64().unwrap() > 0);
    stop_core(&mut core, address);
}

#[test]
fn the_context_a_session_reports_is_kept_on_its_run() {
    let (directory, db) = session_fixture("session-context");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "context");

    let run = completed_turn(address, "context", "context-1", "[usage] go", json!({}));

    // The later report replaces the earlier: the run keeps how full the context is now.
    assert_eq!(run["run"]["contextUsage"]["contextTokens"], 1200, "{run}");
    assert_eq!(run["run"]["contextUsage"]["contextWindow"], 200000, "{run}");
    let plain = completed_turn(address, "context", "context-2", "go", json!({}));
    assert!(plain["run"].get("contextUsage").is_none(), "{plain}");
    stop_core(&mut core, address);
}

#[test]
fn the_size_a_person_chose_to_compact_at_must_be_a_sensible_one() {
    let (directory, db) = session_fixture("session-compact-at");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "compact-at");

    for (operation, tokens) in [("small", json!(10)), ("huge", json!(99_000_000_000u64)), ("negative", json!(-5))] {
        let (status, _) = turn(address, "compact-at", operation, "go", json!({ "autoCompactTokens": tokens }));
        assert_eq!(status, 400, "{operation}");
    }
    completed_turn(address, "compact-at", "fine", "go", json!({ "autoCompactTokens": 400_000 }));
    stop_core(&mut core, address);
}

#[test]
fn what_a_session_does_besides_speaking_is_kept_in_order_on_its_run() {
    let (directory, db) = session_fixture("session-activity");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "activity");

    let run = completed_turn(address, "activity", "activity-1", "[tools] go", json!({}));
    let id = run["run"]["id"].as_str().unwrap().to_owned();

    let events = run["run"]["events"].as_array().expect(&format!("{run}"));
    assert_eq!(events.len(), 3, "{run}");
    assert_eq!(events[0]["seq"], 1, "{run}");
    assert_eq!(events[0]["payload"]["kind"], "tool_use", "{run}");
    assert_eq!(events[0]["payload"]["input"]["file_path"], "a.md", "{run}");
    // It happened after the words said before it, so a poller can put it back there.
    assert_eq!(events[0]["outputAt"], "before ".len(), "{run}");
    assert_eq!(events[1]["payload"]["content"], "hello", "{run}");
    assert_eq!(events[2]["payload"]["kind"], "thinking", "{run}");

    // A reader that has seen the first two is sent only what is new.
    let (status, after) = call(address, "GET", &format!("/runs/{id}?after=2"));
    assert_eq!(status, 200);
    assert_eq!(after["run"]["events"].as_array().unwrap().len(), 1, "{after}");
    assert_eq!(after["run"]["events"][0]["seq"], 3, "{after}");

    let plain = completed_turn(address, "activity", "activity-2", "go", json!({}));
    assert!(plain["run"].get("events").is_none(), "{plain}");
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn codex_account_limits_are_read_and_followed() {
    let (directory, db) = session_fixture("codex-rate-limit");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    codex_turn(address, "codex", "cx-read", "go");
    let used = |address| {
        provider_usage(address)["codex-session-synthetic"][0]["payload"]["rateLimits"]["primary"]
            ["usedPercent"].clone()
    };
    assert_eq!(used(address), 40);

    codex_turn(address, "codex", "cx-update", "[limit] go");
    assert_eq!(used(address), 95);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_codex_notice_about_one_window_keeps_the_other() {
    let (directory, db) = session_fixture("codex-rate-limit-partial");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    codex_turn(address, "codex", "cx-partial", "[limit] go");

    let limits = provider_usage(address)["codex-session-synthetic"][0]["payload"]["rateLimits"].clone();
    assert_eq!(limits["primary"]["usedPercent"], 95, "{limits}");
    assert_eq!(limits["secondary"]["usedPercent"], 92, "{limits}");
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_codex_notice_about_another_limit_leaves_the_plans_own() {
    let (directory, db) = session_fixture("codex-rate-limit-other");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    codex_turn(address, "codex", "cx-other", "[other-limit] go");

    let body = provider_usage_body(address);
    let said = &body["providers"]["codex-session-synthetic"][0]["payload"];
    assert_eq!(said["rateLimits"]["primary"]["usedPercent"], 40, "{body}");
    let windows = &body["plans"]["codex-session-synthetic"]["windows"];
    assert_eq!((&windows[0]["remaining"], windows[0].get("group")), (&json!(60), None), "{body}");
    assert_eq!((&windows[2]["remaining"], &windows[2]["group"]), (&json!(0), &json!("extra")), "{body}");
    stop_core(&mut core, address);
}

/// A Core that asks stand-ins for the providers' plans: `codex=ok,acp-agy=hang`.
fn start_asking(directory: &FixtureDirectory, db: &Path, sources: &str) -> (Core, SocketAddr) {
    let mut command = directory.command("127.0.0.1:0");
    command.env("GRIMOIRE_CORE_FIXTURE_USAGE", sources);
    spawn_core(command, db)
}

fn fresh_usage(address: SocketAddr) -> Value {
    let (status, body) = call(address, "GET", "/provider-usage?fresh=1");
    assert_eq!(status, 200);
    body
}

#[cfg(windows)]
#[test]
fn plans_are_known_without_a_turn_and_shown_with_their_floors() {
    let (directory, db) = session_fixture("plans-ok");
    fs::write(db.with_file_name("usage.json"),
        r#"{ "floors": { "codex": { "5h": 30 }, "antigravity": { "Gemini 5h": 10 } } }"#).unwrap();
    let (mut core, address) = start_asking(&directory, &db, "codex=ok,acp-agy=ok");

    let body = fresh_usage(address);
    assert_eq!(body["mode"], "display");
    let codex = &body["plans"]["codex"]["windows"];
    assert_eq!((&codex[0]["window"], &codex[0]["remaining"], &codex[0]["floor"]), (&json!("5h"), &json!(99), &json!(30)), "{body}");
    assert_eq!((&codex[1]["remaining"], &codex[1]["floor"], &codex[1]["resetsAt"]), (&json!(0), &json!(30), &Value::Null), "{body}");
    assert!(codex[0]["observedAt"].as_u64().unwrap() > 0);
    let agy = &body["plans"]["acp-agy"]["windows"];
    assert_eq!((&agy[0]["group"], &agy[0]["remaining"], &agy[0]["floor"]), (&json!("Gemini"), &json!(0), &json!(10)), "{body}");
    assert_eq!((&agy[2]["group"], &agy[2]["remaining"], &agy[2]["floor"]), (&json!("Claude/GPT"), &json!(80), &json!(10)), "{body}");
    // What a role's limit is judged by holds only what turns reported, as before.
    assert_eq!(body["providers"], json!({}));
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_provider_that_fails_to_give_its_plan_stops_nothing() {
    let (directory, db) = session_fixture("plans-broken");
    let sources = "codex=hang,b=crash,c=garbage,d=error,acp-agy=garbage";
    let (mut core, address) = start_asking(&directory, &db, sources);

    // While one hangs, Core works and an answer is held only for a while.
    create_thread_named(address, "beside");
    completed_turn(address, "beside", "beside-1", "go", json!({}));
    let asked = Instant::now();
    let body = fresh_usage(address);
    assert!(asked.elapsed() < Duration::from_secs(8), "{:?}", asked.elapsed());
    for provider in ["b", "c", "d", "acp-agy"] {
        assert_eq!(body["plans"][provider]["windows"], json!([]), "{body}");
        assert!(body["plans"][provider]["failure"].is_string(), "{provider}: {body}");
    }
    assert!(!body.to_string().contains("secret@"), "{body}");
    // Neither does it hold up the end of Core.
    let stopping = Instant::now();
    stop_core(&mut core, address);
    assert!(stopping.elapsed() < Duration::from_secs(5), "{:?}", stopping.elapsed());
}

#[cfg(windows)]
fn peak_memory_mb(core: &Core) -> u64 {
    let script = format!("[long]((Get-Process -Id {}).PeakWorkingSet64 / 1MB)", core.0.id());
    let output = Command::new("powershell.exe").args(["-NoProfile", "-Command", &script]).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().parse().unwrap()
}

/// One provider at a time, so that each is seen to stay within the limit by itself.
#[cfg(windows)]
#[test]
fn an_answer_without_end_or_measure_costs_core_nothing() {
    for (provider, scenario) in [
        ("codex", "longline"), ("codex", "flood"), ("codex", "crowd"), ("codex", "many"),
        ("codex", "cut"), ("codex", "shape"), ("acp-agy", "longline"),
    ] {
        let (directory, db) = session_fixture(&format!("plans-{provider}-{scenario}"));
        let (mut core, address) = start_asking(&directory, &db, &format!("{provider}={scenario}"));
        create_thread_named(address, "beside");

        let deadline = Instant::now() + Duration::from_secs(12);
        let mut slowest = Duration::ZERO;
        let body = loop {
            let asked = Instant::now();
            assert_eq!(call(address, "GET", "/session-leases").0, 200);
            let (status, body) = call(address, "GET", "/provider-usage");
            slowest = slowest.max(asked.elapsed());
            assert_eq!(status, 200);
            let plan = &body["plans"][provider];
            if plan["failure"].is_string() || plan["windows"] != json!([]) || Instant::now() > deadline {
                break body;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let peak = peak_memory_mb(&core);
        println!("{provider} {scenario}: peak {peak} MB, slowest answer {slowest:?}");
        assert!(peak < 100, "{provider} {scenario}: {peak} MB");
        assert!(slowest < Duration::from_secs(2), "{provider} {scenario}: {slowest:?}");
        let plan = &body["plans"][provider];
        assert_eq!(plan["windows"], json!([]), "{provider} {scenario}");
        assert!(plan["failure"].is_string(), "{provider} {scenario}: {plan}");

        completed_turn(address, "beside", "beside-1", "go", json!({}));
        stop_core(&mut core, address);
    }
}

#[cfg(windows)]
#[test]
fn turned_off_core_asks_nobody_and_answers_as_it_did() {
    let (directory, db) = session_fixture("plans-off");
    let settings = db.with_file_name("usage.json");
    fs::write(&settings, r#"{ "mode": "off" }"#).unwrap();
    let (mut core, address) = start_asking(&directory, &db, "codex=ok");

    let body = fresh_usage(address);
    assert_eq!(body, json!({ "providers": {}, "mode": "off" }));

    // Read again each time: turning it on needs no restart, and nothing had been asked before.
    fs::write(&settings, r#"{ "mode": "display", "floors": { "codex": { "5h": "30" } } }"#).unwrap();
    let body = fresh_usage(address);
    assert_eq!(body["plans"]["codex"]["windows"][0]["remaining"], 99, "{body}");
    assert_eq!(body["plans"]["codex"]["windows"][0]["floor"], 30, "{body}");
    assert!(body["settingsProblem"].as_str().unwrap().contains("codex 5h"), "{body}");
    stop_core(&mut core, address);
}

fn lease_count(address: SocketAddr) -> usize {
    call(address, "GET", "/session-leases").1["leases"].as_array().unwrap().len()
}

fn active_jobs(address: SocketAddr) -> u64 {
    call(address, "GET", "/fixtures/diagnostics/handles").1["activeJobs"].as_u64().unwrap()
}

/// The synthetic session reports the id of the process that answered.
fn answering_pid(run: &Value) -> u32 {
    let text = run["run"]["outputText"].as_str().unwrap();
    text.split_whitespace().find_map(|word| word.strip_prefix("pid=")).unwrap().parse().unwrap()
}

#[cfg(windows)]
#[test]
fn a_session_without_background_tasks_ends_with_its_run() {
    let (directory, db) = session_fixture("session-idle");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "idle");

    let run = completed_turn(address, "idle", "idle-1", "hello", json!({}));

    wait_until_process_exits(answering_pid(&run));
    assert_eq!(sessions(address)[0]["state"], "closed");
    assert_eq!(sessions(address)[0]["closeReason"], "idle");
    assert_eq!(lease_count(address), 0);
    assert_eq!(active_jobs(address), 0);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_turn_the_provider_fails_records_the_providers_reason() {
    let (directory, db) = session_fixture("session-failed");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "failed");

    let (status, created) = turn(address, "failed", "failed-1", "[limit] go", json!({}));
    assert_eq!(status, 201, "{created}");
    let run = wait_for_run_status(address, created["run"]["id"].as_str().unwrap(), "failed");

    assert_eq!(
        run["run"]["errorMessage"],
        "The provider session ended during the turn: You've hit your 5-hour limit"
    );
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_background_task_keeps_the_process_and_lease_for_the_next_turn() {
    let (directory, db) = session_fixture("session-live");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "live");
    create_thread_named(address, "other");

    let first = completed_turn(address, "live", "live-1", "[task] start", json!({}));
    let native = first["run"]["sessionId"].as_str().unwrap().to_owned();
    let session = sessions(address)[0].clone();
    assert_eq!(session["state"], "waiting");
    assert_eq!(session["tasks"][0]["status"], "running");
    assert!(is_process_alive(answering_pid(&first)));
    assert_eq!(lease_count(address), 1);
    assert_eq!(active_jobs(address), 1);

    // Nothing else may resume a session whose process is alive.
    let resume = json!({ "resumeSessionId": native });
    let (status, body) = turn(address, "other", "live-other", "resume", resume.clone());
    assert_eq!((status, body["error"].as_str()), (409, Some("session_lease_conflict")));

    // Nor may this thread change what the live process was started with.
    let wider = json!({ "resumeSessionId": native, "permissionMode": "approval_required" });
    let (status, body) = turn(address, "live", "live-mode", "change", wider);
    assert_eq!((status, body["error"].as_str()), (409, Some("session_settings_changed")));

    let second = completed_turn(address, "live", "live-2", "again", resume);
    assert_eq!(answering_pid(&second), answering_pid(&first));
    assert_eq!(sessions(address).len(), 1);

    let (status, stopped) = call(
        address,
        "POST",
        &format!("/provider-sessions/{}/tasks/task-1/stop", session["id"].as_str().unwrap()),
    );
    assert_eq!(status, 200, "{stopped}");
    assert_eq!(stopped["state"], "closed");
    assert_eq!(stopped["tasks"][0]["status"], "stopped");
    wait_until_process_exits(answering_pid(&first));
    assert_eq!(lease_count(address), 0);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn cancelling_a_turn_interrupts_it_and_leaves_the_session_and_task() {
    let (directory, db) = session_fixture("session-cancel");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "cancel");
    let first = completed_turn(address, "cancel", "cancel-1", "[task] start", json!({}));
    let resume = json!({ "resumeSessionId": sessions(address)[0]["nativeSessionId"] });

    let (status, slow) = turn(address, "cancel", "cancel-2", "[slow] wait", resume.clone());
    assert_eq!(status, 201);
    let run_id = slow["run"]["id"].as_str().unwrap().to_owned();
    wait_for_run_status(address, &run_id, "running");
    // One turn at a time on one process.
    let (status, body) = turn(address, "cancel", "cancel-busy", "me too", resume.clone());
    assert_eq!((status, body["error"].as_str()), (409, Some("session_busy")));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{run_id}/cancel"));
    assert_eq!((status, cancelled["status"].as_str()), (200, Some("cancelled")));

    assert_eq!(sessions(address)[0]["state"], "waiting");
    assert_eq!(sessions(address)[0]["tasks"][0]["status"], "running");
    assert!(is_process_alive(answering_pid(&first)));
    // Cancelled at once, before or after the turn reaches the process.
    let (status, quick) = turn(address, "cancel", "cancel-quick", "[slow] wait", resume.clone());
    assert_eq!(status, 201);
    let quick_id = quick["run"]["id"].as_str().unwrap();
    assert_eq!(call(address, "POST", &format!("/runs/{quick_id}/cancel")).0, 200);
    let deadline = Instant::now() + TIMEOUT;
    while sessions(address)[0]["state"] != "waiting" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    // Longer than the watchdog of an interrupt that found no turn would take.
    std::thread::sleep(Duration::from_secs(4));
    let next = completed_turn(address, "cancel", "cancel-3", "after", resume);
    assert_eq!(answering_pid(&next), answering_pid(&first));
    stop_core(&mut core, address);
    wait_until_process_exits(answering_pid(&first));
}

#[cfg(windows)]
#[test]
fn closing_shutting_down_and_crashing_all_record_how_tasks_ended() {
    let (directory, db) = session_fixture("session-end");
    let (mut core, address) = start_core(&directory, &db);
    for thread in ["closed", "shutdown"] {
        create_thread_named(address, thread);
    }
    let closed = completed_turn(address, "closed", "end-1", "[task] a", json!({}));
    let shutdown = completed_turn(address, "shutdown", "end-2", "[task] b", json!({}));
    let id_of = |address, thread: &str| {
        sessions(address).into_iter().find(|session| session["threadId"] == thread).unwrap()
    };

    let session = id_of(address, "closed")["id"].as_str().unwrap().to_owned();
    let (status, body) = call(address, "POST", &format!("/provider-sessions/{session}/close"));
    assert_eq!((status, body["state"].as_str()), (200, Some("closed")));
    wait_until_process_exits(answering_pid(&closed));

    stop_core(&mut core, address);
    wait_until_process_exits(answering_pid(&shutdown));
    let (mut core, address) = start_core(&directory, &db);
    let ended = id_of(address, "shutdown");
    assert_eq!(ended["closeReason"], "core_shutdown");
    assert_eq!(ended["tasks"][0]["status"], "stopped");

    create_thread_named(address, "crashed");
    completed_turn(address, "crashed", "end-3", "[task] c", json!({}));
    let _ = core.0.kill();
    let _ = core.0.wait();
    let (mut core, address) = start_core(&directory, &db);
    let lost = id_of(address, "crashed");
    assert_eq!(lost["state"], "closed");
    assert_eq!(lost["closeReason"], "core_restarted");
    assert_eq!(lost["tasks"][0]["status"], "lost");
    assert_eq!(lease_count(address), 0);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_child_with_a_live_task_is_not_reported_complete_until_it_ends() {
    let (directory, db) = session_fixture("session-child");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "parent");
    let child = json!({ "threadId": "child", "parentThreadId": "parent" });
    assert_eq!(post(address, "/threads", child).0, 201);
    let notified = || {
        let db = Connection::open(&db).unwrap();
        count(&db, "SELECT COUNT(*) FROM delivery_journal WHERE kind = 'child_completed'")
    };

    completed_turn(address, "child", "child-1", "[task] work", json!({}));
    assert_eq!(notified(), 0);

    let session = sessions(address)[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(call(address, "POST", &format!("/provider-sessions/{session}/close")).0, 200);
    assert_eq!(notified(), 1);
    stop_core(&mut core, address);
}

#[cfg(windows)]
fn wait_for_sessions_closed(address: SocketAddr) {
    let deadline = Instant::now() + TIMEOUT;
    while sessions(address).iter().any(|session| session["state"] != "closed") {
        assert!(Instant::now() < deadline, "a session stayed open");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs a session started by itself, as (id, status, output).
#[cfg(windows)]
fn woken_runs(db: &Path) -> Vec<(String, String, String)> {
    Connection::open(db)
        .unwrap()
        .prepare(
            "SELECT runs.id, status, COALESCE(output_text, '') FROM runs
             JOIN run_snapshots ON run_id = runs.id WHERE spawn_source = 'background_task'",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

#[cfg(windows)]
#[test]
fn a_finished_task_wakes_the_session_and_its_answer_is_a_new_run() {
    let (directory, db) = session_fixture("session-woken");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "woken");

    let first = completed_turn(address, "woken", "woken-1", "[task] [wake] go", json!({}));
    wait_for_sessions_closed(address);

    let woken = woken_runs(&db);
    assert_eq!(woken.len(), 1);
    wait_for_run_status(address, &woken[0].0, "completed");
    assert_eq!(woken_runs(&db)[0].2, format!("pid={} woken", answering_pid(&first)));
    assert_eq!(sessions(address)[0]["tasks"][0]["status"], "completed");
    let (status, background) = call(address, "GET", "/threads/woken/background");
    assert_eq!(status, 200);
    assert_eq!(background["runs"][0]["id"], woken[0].0.as_str());
    assert_eq!(background["runs"][0]["status"], "completed");
    assert!(background["sessions"].as_array().unwrap().is_empty());
    assert_eq!(lease_count(address), 0);
    wait_until_process_exits(answering_pid(&first));
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_task_that_ends_without_a_woken_turn_closes_the_session_and_reports_the_child() {
    let (directory, db) = session_fixture("session-quiet");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "parent");
    let child = json!({ "threadId": "child", "parentThreadId": "parent" });
    assert_eq!(post(address, "/threads", child).0, 201);

    completed_turn(address, "child", "quiet-1", "[task] [quiet] go", json!({}));
    wait_for_sessions_closed(address);

    assert!(woken_runs(&db).is_empty());
    let journal = Connection::open(&db).unwrap();
    assert_eq!(count(&journal, "SELECT COUNT(*) FROM delivery_journal WHERE kind = 'child_completed'"), 1);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_woken_run_can_be_cancelled_like_any_other() {
    let (directory, db) = session_fixture("session-woken-cancel");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "woken");
    completed_turn(address, "woken", "slow-1", "[task] one", json!({}));
    let resume = json!({ "resumeSessionId": sessions(address)[0]["nativeSessionId"] });
    completed_turn(address, "woken", "slow-2", "[task] [wake-slow] two", resume);

    let deadline = Instant::now() + TIMEOUT;
    while woken_runs(&db).first().is_none_or(|run| run.2.is_empty()) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let run = woken_runs(&db)[0].0.clone();
    let (status, cancelled) = call(address, "POST", &format!("/runs/{run}/cancel"));
    assert_eq!((status, cancelled["status"].as_str()), (200, Some("cancelled")));

    let deadline = Instant::now() + TIMEOUT;
    while sessions(address)[0]["state"] != "waiting" {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(woken_runs(&db)[0].1, "cancelled");
    stop_core(&mut core, address);
}

#[cfg(windows)]
fn codex_run(address: SocketAddr, thread: &str, operation: &str, prompt: &str) -> String {
    let mut body = json!({ "operationId": operation, "providerId": "codex-session-synthetic", "prompt": prompt });
    if let Some(session) = sessions(address)
        .iter()
        .find(|session| session["threadId"] == thread && session["state"] != "closed")
    {
        body["resumeSessionId"] = session["nativeSessionId"].clone();
    }
    let (status, created) = post(address, &format!("/threads/{thread}/runs"), body);
    assert_eq!(status, 201, "{created}");
    created["run"]["id"].as_str().unwrap().to_owned()
}

#[cfg(windows)]
fn codex_turn(address: SocketAddr, thread: &str, operation: &str, prompt: &str) -> Value {
    let run = codex_run(address, thread, operation, prompt);
    wait_for_run_status(address, &run, "completed")
}

#[cfg(windows)]
#[test]
fn compacting_a_codex_thread_asks_the_app_server_to_compact_instead_of_sending_a_message() {
    let (directory, db) = session_fixture("codex-compact");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    codex_turn(address, "codex", "cx-1", "go");
    let compacted = codex_turn(address, "codex", "cx-2", "/compact");

    // The model never saw `/compact`: the app-server compacted the thread itself.
    let said = compacted["run"]["outputText"].as_str().unwrap_or_default();
    assert_eq!(said, "compacted", "{compacted}");
    stop_core(&mut core, address);
}

const IMAGE_NAME: &str = "abababababababababababababababababababababababababababababababab";

/// A vault holding one stored PNG, as the plugin writes it.
fn vault_with_image(directory: &FixtureDirectory) -> String {
    let folder = directory.0.join("Grimoire-next-dev").join("vault").join(".grimoire").join("attachments");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(format!("{IMAGE_NAME}.png")), [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0]).unwrap();
    fs::write(folder.join(format!("{IMAGE_NAME}.gif")), b"not a gif").unwrap();
    fs::write(directory.0.join("Grimoire-next-dev").join("vault").join("outside.png"), b"x").unwrap();
    format!("{IMAGE_NAME}.png")
}

#[cfg(windows)]
#[test]
fn a_turn_carries_stored_images_to_claude_and_codex_and_refuses_anything_else() {
    let (directory, db) = session_fixture("images");
    let stored = vault_with_image(&directory);
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "pictures");

    let claude = completed_turn(address, "pictures", "img-1", "look", json!({ "images": [{ "file": stored }] }));
    assert!(claude["run"]["outputText"].as_str().unwrap().ends_with("look images=image/png"), "{claude}");

    create_thread_named(address, "codex-pictures");
    let (status, created) = post(address, "/threads/codex-pictures/runs", json!({
        "operationId": "img-2", "providerId": "codex-session-synthetic", "prompt": "look",
        "images": [{ "file": stored }],
    }));
    assert_eq!(status, 201, "{created}");
    let codex = wait_for_run_status(address, created["run"]["id"].as_str().unwrap(), "completed");
    assert!(codex["run"]["outputText"].as_str().unwrap().ends_with("look images=1"), "{codex}");

    // Nothing else is read: another folder, another type, bytes of another type, too many.
    let wrong = format!("{IMAGE_NAME}.gif");
    let missing = format!("{}.png", "cd".repeat(32));
    let many: Vec<Value> = (0..11).map(|_| json!({ "file": stored })).collect();
    let attempts = [
        json!([{ "file": "../outside.png" }]), json!([{ "file": "..\\..\\outside.png" }]),
        json!([{ "file": "outside.png" }]), json!([{ "file": wrong }]), json!([{ "file": missing }]),
        json!([{ "file": format!("{IMAGE_NAME}.exe") }]), json!([{ "path": "C:/Windows/notepad.exe" }]),
        Value::Array(many),
    ];
    for (index, images) in attempts.into_iter().enumerate() {
        let (status, body) = turn(address, "pictures", &format!("img-bad-{index}"), "look", json!({ "images": images }));
        assert_eq!(status, 400, "{images_index}: {body}", images_index = index);
    }
    // A provider that cannot take images says so rather than dropping them.
    let (status, _) = post(address, "/threads/pictures/runs", json!({
        "operationId": "img-acp", "providerId": "acp-synthetic", "prompt": "look",
        "images": [{ "file": stored }],
    }));
    assert_eq!(status, 400);
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn the_context_codex_reports_is_kept_on_its_run() {
    let (directory, db) = session_fixture("codex-context");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    let run = codex_turn(address, "codex", "cx-1", "[usage] go");

    assert_eq!(run["run"]["contextUsage"]["contextTokens"], 3000, "{run}");
    assert_eq!(run["run"]["contextUsage"]["contextWindow"], 258000, "{run}");
    assert_eq!(run["run"]["contextUsage"]["cacheReadInputTokens"], 2000, "{run}");
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn the_commands_and_thinking_codex_reports_are_kept_on_its_run() {
    let (directory, db) = session_fixture("codex-activity");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    let run = codex_turn(address, "codex", "cx-1", "[tools] go");

    let events = run["run"]["events"].as_array().expect(&format!("{run}"));
    assert_eq!(events.len(), 3, "{run}");
    assert_eq!(events[0]["payload"]["name"], "Bash", "{run}");
    assert_eq!(events[0]["payload"]["input"]["command"], "ls", "{run}");
    assert_eq!(events[1]["payload"]["content"], "a.md", "{run}");
    // A command that exited non-zero is shown as having failed.
    assert_eq!(events[1]["payload"]["isError"], true, "{run}");
    assert_eq!(events[2]["payload"]["kind"], "thinking", "{run}");
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_finished_codex_command_starts_a_turn_that_reports_it() {
    let (directory, db) = session_fixture("codex-woken");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    let first = codex_turn(address, "codex", "cx-1", "[task] [wake-fail] go");
    wait_for_sessions_closed(address);

    let woken = woken_runs(&db);
    assert_eq!(woken.len(), 1);
    wait_for_run_status(address, &woken[0].0, "completed");
    let answer = woken_runs(&db)[0].2.clone();
    assert!(answer.starts_with(&format!("pid={} ", answering_pid(&first))), "{answer}");
    assert!(answer.contains("Command: command-1") && answer.contains("Exit code: 3"), "{answer}");
    assert_eq!(sessions(address)[0]["tasks"][0]["status"], "failed");
    assert_eq!(lease_count(address), 0);
    wait_until_process_exits(answering_pid(&first));
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn a_running_codex_command_keeps_its_process_until_it_is_stopped() {
    let (directory, db) = session_fixture("codex-stop");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    let first = codex_turn(address, "codex", "cx-stop-1", "[task] one");
    let second = codex_turn(address, "codex", "cx-stop-2", "two");
    assert_eq!(answering_pid(&first), answering_pid(&second));

    let session = sessions(address)[0].clone();
    assert_eq!(session["state"], "waiting");
    let route = format!(
        "/provider-sessions/{}/tasks/{}/stop",
        session["id"].as_str().unwrap(),
        session["tasks"][0]["taskId"].as_str().unwrap(),
    );
    let (status, stopped) = call(address, "POST", &route);
    assert_eq!((status, stopped["state"].as_str()), (200, Some("closed")), "{stopped}");
    assert_eq!(stopped["tasks"][0]["status"], "stopped");
    assert!(woken_runs(&db).is_empty());
    wait_until_process_exits(answering_pid(&first));
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn cancelling_a_codex_turn_leaves_the_session_and_its_command() {
    let (directory, db) = session_fixture("codex-cancel");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "codex");

    codex_turn(address, "codex", "cx-cancel-1", "[task] one");
    let run = codex_run(address, "codex", "cx-cancel-2", "[slow] two");
    wait_for_run_status(address, &run, "running");
    std::thread::sleep(Duration::from_millis(200));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{run}/cancel"));
    assert_eq!((status, cancelled["status"].as_str()), (200, Some("cancelled")));

    let session = sessions(address)[0].clone();
    assert_eq!(session["state"], "waiting", "{session}");
    assert_eq!(session["tasks"][0]["status"], "running");
    codex_turn(address, "codex", "cx-cancel-3", "three");
    stop_core(&mut core, address);
}

#[cfg(windows)]
fn acp_run(address: SocketAddr, thread: &str, operation: &str, prompt: &str) -> String {
    let mut body = json!({ "operationId": operation, "providerId": "acp-session-synthetic", "prompt": prompt });
    if let Some(session) = sessions(address)
        .iter()
        .find(|session| session["threadId"] == thread && session["state"] != "closed")
    {
        body["resumeSessionId"] = session["nativeSessionId"].clone();
    }
    let (status, created) = post(address, &format!("/threads/{thread}/runs"), body);
    assert_eq!(status, 201, "{created}");
    created["run"]["id"].as_str().unwrap().to_owned()
}

#[cfg(windows)]
fn acp_turn(address: SocketAddr, thread: &str, operation: &str, prompt: &str) -> Value {
    let run = acp_run(address, thread, operation, prompt);
    wait_for_run_status(address, &run, "completed")
}

#[cfg(windows)]
#[test]
fn an_acp_agent_that_speaks_after_a_command_gets_a_run_that_ends_on_silence() {
    let (directory, db) = session_fixture("acp-woken");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "acp");

    let first = acp_turn(address, "acp", "acp-1", "[task] [wake] go");
    wait_for_sessions_closed(address);

    let woken = woken_runs(&db);
    assert_eq!(woken.len(), 1);
    wait_for_run_status(address, &woken[0].0, "completed");
    assert_eq!(woken_runs(&db)[0].2, format!("pid={} woken", answering_pid(&first)));
    assert_eq!(sessions(address)[0]["tasks"][0]["status"], "completed");
    assert_eq!(lease_count(address), 0);
    wait_until_process_exits(answering_pid(&first));
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn an_acp_command_that_ends_unanswered_closes_the_session() {
    let (directory, db) = session_fixture("acp-quiet");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "acp");

    acp_turn(address, "acp", "acp-quiet-1", "[task] [quiet] go");
    wait_for_sessions_closed(address);

    assert!(woken_runs(&db).is_empty());
    assert_eq!(sessions(address)[0]["tasks"][0]["status"], "completed");
    stop_core(&mut core, address);
}

#[cfg(windows)]
#[test]
fn cancelling_an_acp_turn_keeps_the_session_and_stopping_a_task_ends_it() {
    let (directory, db) = session_fixture("acp-stop");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "acp");

    let first = acp_turn(address, "acp", "acp-stop-1", "[task] one");
    let run = acp_run(address, "acp", "acp-stop-2", "[slow] two");
    wait_for_run_status(address, &run, "running");
    std::thread::sleep(Duration::from_millis(200));
    let (status, cancelled) = call(address, "POST", &format!("/runs/{run}/cancel"));
    assert_eq!((status, cancelled["status"].as_str()), (200, Some("cancelled")));
    assert_eq!(sessions(address)[0]["state"], "waiting");
    let third = acp_turn(address, "acp", "acp-stop-3", "three");
    assert_eq!(answering_pid(&first), answering_pid(&third));

    let session = sessions(address)[0].clone();
    let route = format!(
        "/provider-sessions/{}/tasks/{}/stop",
        session["id"].as_str().unwrap(),
        session["tasks"][0]["taskId"].as_str().unwrap(),
    );
    let (status, stopped) = call(address, "POST", &route);
    assert_eq!((status, stopped["state"].as_str()), (200, Some("closed")), "{stopped}");
    assert_eq!(stopped["tasks"][0]["status"], "stopped");
    wait_until_process_exits(answering_pid(&first));
    stop_core(&mut core, address);
}

#[test]
fn an_operational_core_keeps_its_own_data_and_works_only_in_the_named_vault() {
    let (directory, dev_db) = workflow_fixture();
    let db_dir = directory.0.join("Grimoire-ops").join("db");
    fs::create_dir_all(&db_dir).unwrap();
    let db = db_dir.join("core.sqlite3");
    let vault = directory.0.join("notebooks");
    let other = directory.0.join("other");
    fs::create_dir_all(&vault).unwrap();
    fs::create_dir_all(&other).unwrap();
    let test_exe = env!("CARGO_BIN_EXE_grimoire-core");
    // The person's own Codex login: no dedicated home is named.
    let operational = |db: &Path, work_dir: &Path| {
        let mut command = directory.command("127.0.0.1:0");
        command
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", db)
            .env("GRIMOIRE_CORE_OPERATIONAL_VAULT", &vault)
            .env("GRIMOIRE_CORE_WORK_DIR", work_dir)
            .env("GRIMOIRE_CORE_CODEX_BIN", test_exe)
            .env_remove("CODEX_HOME");
        command
    };

    assert!(!operational(&db, &other).output().unwrap().status.success());
    assert!(!operational(&dev_db, &vault).output().unwrap().status.success());

    let (_core, address) = spawn_core(operational(&db, &vault), &db);
    let (status, body) = request(address, "GET", "/providers", Some(TOKEN));
    assert_eq!(status, 200);
    assert!(body.to_string().contains("codex"), "{body}");
}

const INBOX_TOKEN: &str = "wordstation-token-for-core-only";

/// A stand-in for the wordstation server, recording what Core asks of it.
struct Wordstation {
    requests: std::sync::Arc<std::sync::Mutex<Vec<(String, String, Value)>>>,
}

impl Wordstation {
    fn serve(listener: TcpListener) -> Self {
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for (index, stream) in listener.incoming().enumerate() {
                let mut reader = BufReader::new(stream.unwrap());
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                let length = head.lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").map(str::to_owned))
                    .map_or(0, |value| value.trim().parse().unwrap());
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let route = head.lines().next().unwrap().to_owned();
                // Core asks what its token may do when its status is read; that is not an item.
                if route.starts_with("GET /api/v1/me ") {
                    let me = json!({ "scopes": ["items:register", "items:read", "items:write", "deliveries:read", "deliveries:ack"] }).to_string();
                    write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{me}", me.len()).unwrap();
                    continue;
                }
                let answer = json!({ "item": { "id": format!("itm_{}", index + 1) }, "deduplicated": false })
                    .to_string();
                seen.lock().unwrap().push((route, head, serde_json::from_slice(&body).unwrap()));
                write!(reader.get_mut(), "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len()).unwrap();
            }
        });
        Self { requests }
    }

    fn received(&self) -> Vec<(String, String, Value)> {
        self.requests.lock().unwrap().clone()
    }
}

fn start_core_with_inbox(directory: &FixtureDirectory, server: SocketAddr) -> (Core, SocketAddr) {
    fs::write(directory.0.join("wordstation.token"), format!("{INBOX_TOKEN}\n")).unwrap();
    start_core_with_kept_token(directory, server)
}

/// Core over whatever token file is there, trusting `TlsWordstation`'s certificate if one was made.
fn start_core_with_kept_token(directory: &FixtureDirectory, server: SocketAddr) -> (Core, SocketAddr) {
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let mut command = directory.command("127.0.0.1:0");
    command
        .env("GRIMOIRE_CORE_WORDSTATION_URL", format!("http://{server}"))
        .env("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE", directory.0.join("wordstation.token"));
    let trusted = directory.0.join("trusted.pem");
    if trusted.exists() {
        command.env("SSL_CERT_FILE", trusted).env_remove("SSL_CERT_DIR");
    }
    spawn_core(command, &db.join("core.sqlite3"))
}

fn grimoire_tools_key(address: SocketAddr, thread: &str, conversation: &str) -> String {
    let (status, body) = request_with_body(address, "PUT", &format!("/threads/{thread}/grimoire-tools"), Some(TOKEN), Some(json!({
        "vaultName": "notebooks",
        "vaultId": "pc-1",
        "tools": ["ask_human", "withdraw_human_request"],
        "origin": { "conversationId": conversation, "providerId": "claude", "threadTitle": "A thread", "parentConversationId": "conv-parent" },
        "openItems": [],
        "openInVault": 0
    })));
    assert_eq!(status, 200, "{body}");
    body["key"].as_str().unwrap().to_owned()
}

fn inbox_question(operation: &str, conversation: &str) -> Value {
    json!({ "operationId": operation, "request": {
        "type": "decision",
        "question": "Which colour?",
        "options": [{ "id": "a", "label": "Red" }, { "id": "b", "label": "Blue" }],
        "allowFreeform": true,
        "dangerLevel": "high",
        "source": { "system": "other", "key": format!("grimoire:{conversation}:abc"), "displayName": "forged" },
        "deliverTo": { "mode": "webhook" }
    } })
}

#[test]
fn a_thread_key_registers_a_question_in_the_threads_own_name() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let wordstation = Wordstation::serve(listener);
    let (_core, address) = start_core_with_inbox(&directory, server);
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    assert_eq!(grimoire_tools_key(address, "thread-a", "conv-a"), key);

    let question = inbox_question("op-1", "conv-a");
    let route = "/tools/inbox/items";
    for refused in [None, Some(TOKEN), Some(WRONG_TOKEN)] {
        assert_eq!(request_with_body(address, "POST", route, refused, Some(question.clone())).0, 401);
    }
    assert_eq!(request(address, "GET", "/snapshot", Some(&key)).0, 401);
    let (status, body) = request_with_body(address, "POST", route, Some(&key), Some(question.clone()));
    assert_eq!((status, &body["status"], &body["id"]), (200, &json!("registered"), &json!("itm_1")), "{body}");
    // Asked again, it is the same question.
    let (_, again) = request_with_body(address, "POST", route, Some(&key), Some(question));
    assert_eq!(again["id"], "itm_1");

    let received = wordstation.received();
    assert_eq!(received.len(), 1);
    let (line, head, sent) = &received[0];
    assert!(line.starts_with("POST /api/v1/items "), "{line}");
    assert!(head.contains(&format!("Authorization: Bearer {INBOX_TOKEN}\r\n")));
    assert!(head.to_ascii_lowercase().contains("idempotency-key: grimoire-core-"));
    assert_eq!(sent["source"]["system"], "grimoire");
    assert_eq!(sent["source"]["displayName"], "A thread");
    assert_eq!(sent["source"]["parentRef"], "conv-parent");
    assert_eq!(sent["source"]["ref"]["conversationId"], "conv-a");
    for place in [&sent["source"]["ref"], &sent["deliverTo"]["target"]] {
        assert_eq!((&place["vaultName"], &place["vaultId"]), (&json!("notebooks"), &json!("pc-1")));
    }
    assert_eq!(sent["deliverTo"]["adapter"], "grimoire");
    assert_eq!(sent["deliverTo"]["target"]["conversationId"], "conv-a");
    assert_eq!(sent["dangerLevel"], "normal");

    // A source key naming another conversation is refused.
    let (status, _) = request_with_body(address, "POST", route, Some(&key), Some(inbox_question("op-2", "conv-b")));
    assert_eq!(status, 400);
}

#[test]
fn a_thread_withdraws_only_its_own_question() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let wordstation = Wordstation::serve(listener);
    let (_core, address) = start_core_with_inbox(&directory, server);
    let owner = grimoire_tools_key(address, "thread-a", "conv-a");
    let other = grimoire_tools_key(address, "thread-b", "conv-b");
    request_with_body(address, "POST", "/tools/inbox/items", Some(&owner), Some(inbox_question("op-1", "conv-a")));

    let route = "/tools/inbox/items/itm_1/withdraw";
    assert_eq!(request_with_body(address, "POST", route, Some(&other), Some(json!({}))).0, 404);
    let (status, body) = request_with_body(address, "POST", route, Some(&owner), Some(json!({})));
    assert_eq!((status, &body["status"]), (200, &json!("withdrawn")), "{body}");

    let received = wordstation.received();
    assert!(received[1].0.starts_with("POST /api/v1/items/itm_1/withdraw "));
    assert_eq!(received[1].2["by"], "source");
}

#[test]
fn a_question_waits_in_core_while_wordstation_is_down() {
    let directory = FixtureDirectory::new();
    let server = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (_core, address) = start_core_with_inbox(&directory, server);
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    let ask = |operation: &str, suffix: &str| {
        let mut question = inbox_question(operation, "conv-a");
        question["request"]["source"]["key"] = json!(format!("grimoire:conv-a:{suffix}"));
        request_with_body(address, "POST", "/tools/inbox/items", Some(&key), Some(question)).1
    };
    let kept = ask("op-1", "kept");
    let dropped = ask("op-2", "dropped");
    assert_eq!(kept["status"], "queued", "{kept}");
    let route = format!("/tools/inbox/items/{}/withdraw", dropped["id"].as_str().unwrap());
    assert_eq!(request_with_body(address, "POST", &route, Some(&key), Some(json!({}))).1["status"], "withdrawn");

    let wordstation = Wordstation::serve(TcpListener::bind(server).unwrap());
    let deadline = Instant::now() + TIMEOUT * 2;
    while wordstation.received().is_empty() {
        assert!(Instant::now() < deadline, "Core never retried");
        std::thread::sleep(Duration::from_millis(100));
    }
    std::thread::sleep(Duration::from_millis(2500));
    let received = wordstation.received();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].2["source"]["key"], "grimoire:conv-a:kept");
}

/// A server that answers every request with one status, like a wordstation that does not know Core's token.
fn serve_status(listener: TcpListener, status: &'static str) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = value.trim().parse().unwrap();
                }
            }
            // Unread request bytes would turn the close into a reset that hides the answer.
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let _ = write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
        }
    });
}

fn wait_for_status(address: SocketAddr, done: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + TIMEOUT * 2;
    loop {
        let (status, body) = request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN));
        assert_eq!(status, 200, "{body}");
        if done(&body) {
            return body;
        }
        assert!(Instant::now() < deadline, "never reached the expected state: {body}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn core_says_why_questions_wait() {
    let directory = FixtureDirectory::new();
    let server = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (_core, address) = start_core_with_inbox(&directory, server);
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    request_with_body(address, "POST", "/tools/inbox/items", Some(&key), Some(inbox_question("op-1", "conv-a")));

    let body = wait_for_status(address, |body| body["lastAttempt"]["outcome"] == "unreachable");
    assert_eq!(body["url"], format!("http://{server}"));
    assert_eq!(body["waiting"]["queued"], 1);

    // A server that does not take the token is told apart from one that is not there.
    let listener = TcpListener::bind(server).unwrap();
    serve_status(listener, "401 Unauthorized");
    let body = wait_for_status(address, |body| body["lastAttempt"]["outcome"] == "unauthorized");
    assert_eq!(body["waiting"]["queued"], 1);
    assert_eq!(request(address, "GET", "/inbox-tools/wordstation", None).0, 401);
}

#[test]
fn core_follows_the_address_the_plugin_sets_and_keeps_it() {
    let directory = FixtureDirectory::new();
    let stale = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (core, address) = start_core_with_inbox(&directory, stale);
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    request_with_body(address, "POST", "/tools/inbox/items", Some(&key), Some(inbox_question("op-1", "conv-a")));
    wait_for_status(address, |body| body["lastAttempt"]["outcome"] == "unreachable");

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let current = listener.local_addr().unwrap();
    let wordstation = Wordstation::serve(listener);
    let set = |url: &str| request_with_body(address, "PUT", "/inbox-tools/wordstation", Some(TOKEN), Some(json!({ "url": url })));
    for refused in ["http://example.com:3841", "https://user:pass@example.com", "127.0.0.1:3841", "http://127.0.0.1"] {
        assert_eq!(set(refused).0, 400, "{refused}");
    }
    assert_eq!(request_with_body(address, "PUT", "/inbox-tools/wordstation", None, Some(json!({ "url": format!("http://{current}") }))).0, 401);
    assert_eq!(set(&format!("http://{current}")).0, 200);

    let body = wait_for_status(address, |body| body["waiting"]["queued"] == 0);
    assert_eq!(body["url"], format!("http://{current}"));
    assert_eq!(body["lastAttempt"]["outcome"], "ok");
    assert_eq!(wordstation.received().len(), 1);

    // Core started again from the same files still follows the plugin, not the environment.
    drop(core);
    let (_core, address) = start_core_with_inbox(&directory, stale);
    let (_, body) = request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN));
    assert_eq!(body["url"], format!("http://{current}"));
}

#[test]
fn the_plugin_hands_core_a_token_that_core_uses_at_once_and_never_repeats() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let wordstation = Wordstation::serve(listener);
    let (_core, address) = start_core_with_inbox(&directory, server);
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    let route = "/inbox-tools/wordstation/token";
    let fresh = "ws_adp_fresh_token_123";
    let url = format!("http://{server}");
    let give = |token: Option<&str>, value: Value| request_with_body(address, "PUT", route, token, Some(value));

    for refused in [None, Some(WRONG_TOKEN), Some(key.as_str())] {
        assert_eq!(give(refused, json!({ "token": fresh, "url": url })).0, 401);
    }
    for invalid in ["", "has space", "line\nbreak", &"x".repeat(600)] {
        assert_eq!(give(Some(TOKEN), json!({ "token": invalid, "url": url })).0, 400, "{invalid:?}");
    }
    let (status, body) = give(Some(TOKEN), json!({ "token": fresh, "url": url }));
    assert_eq!(status, 204, "{body}");
    assert!(!body.to_string().contains(fresh));
    assert!(!request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN)).1.to_string().contains(fresh));

    // The next request carries it, with no restart.
    request_with_body(address, "POST", "/tools/inbox/items", Some(&key), Some(inbox_question("op-1", "conv-a")));
    let received = wordstation.received();
    assert!(received[0].1.contains(&format!("Authorization: Bearer {fresh}\r\n")), "{}", received[0].1);
    let kept: Value = serde_json::from_str(&fs::read_to_string(directory.0.join("wordstation.token")).unwrap()).unwrap();
    assert_eq!(kept, json!({ "endpoint": url, "token": fresh }));
}

/// A certificate for this machine that the Cores of `directory` trust.
fn trusted_tls(directory: &FixtureDirectory) -> std::sync::Arc<rustls::ServerConfig> {
    let made = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    fs::write(directory.0.join("trusted.pem"), made.cert.pem()).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into());
    std::sync::Arc::new(rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key)
        .unwrap())
}

/// A wordstation over real TLS, recording the head of every request, that can answer with a redirect.
struct TlsWordstation {
    url: String,
    heads: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    redirect: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl TlsWordstation {
    fn serve(tls: std::sync::Arc<rustls::ServerConfig>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let (heads, redirect) = (std::sync::Arc::<std::sync::Mutex<Vec<String>>>::default(), std::sync::Arc::<std::sync::Mutex<Option<String>>>::default());
        let (seen, elsewhere) = (heads.clone(), redirect.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let connection = rustls::ServerConnection::new(tls.clone()).unwrap();
                let mut reader = BufReader::new(rustls::StreamOwned::new(connection, stream.unwrap()));
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    head.push_str(&line);
                }
                if head.is_empty() {
                    continue;
                }
                let length = head.lines()
                    .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ").map(str::to_owned))
                    .map_or(0, |value| value.trim().parse().unwrap());
                reader.read_exact(&mut vec![0; length]).unwrap();
                let me = head.starts_with("GET /api/v1/me ");
                seen.lock().unwrap().push(head);
                let (status, body) = match elsewhere.lock().unwrap().clone() {
                    Some(to) => (format!("302 Found\r\nLocation: {to}/api/v1/items"), json!({})),
                    None if me => ("200 OK".to_owned(), json!({ "scopes": ["items:register", "items:read", "items:write", "deliveries:read", "deliveries:ack"] })),
                    None => ("201 Created".to_owned(), json!({ "item": { "id": "itm_1" } })),
                };
                let body = body.to_string();
                let _ = write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                reader.get_mut().conn.send_close_notify();
                let _ = reader.get_mut().flush();
            }
        });
        Self { url, heads, redirect }
    }

    fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }

    /// How often it was asked, every time with `token` and no other.
    fn asked_with(&self, token: &str) -> usize {
        let heads = self.heads();
        for head in &heads {
            assert!(head.to_ascii_lowercase().contains(&format!("authorization: bearer {token}\r\n")), "{head}");
        }
        heads.len()
    }
}

fn follow(address: SocketAddr, url: &str) {
    let (status, body) = request_with_body(address, "PUT", "/inbox-tools/wordstation", Some(TOKEN), Some(json!({ "url": url })));
    assert_eq!((status, &body["url"]), (200, &json!(url)));
}

fn give_token(address: SocketAddr, url: &str, token: &str) -> u16 {
    request_with_body(address, "PUT", "/inbox-tools/wordstation/token", Some(TOKEN), Some(json!({ "token": token, "url": url }))).0
}

fn access(address: SocketAddr) -> Value {
    request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN)).1["access"]["state"].clone()
}

#[test]
fn each_server_is_shown_only_the_token_given_for_it() {
    let directory = FixtureDirectory::new();
    let tls = trusted_tls(&directory);
    let (a, b) = (TlsWordstation::serve(tls.clone()), TlsWordstation::serve(tls));
    // Core's first server, on this machine. Its listener is only ever connected to by mistake.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let local = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let untouched = || assert!(listener.accept().is_err(), "the local server was sent something");
    let (core, address) = start_core_with_inbox(&directory, local);

    // The local server's token is not for A.
    follow(address, &a.url);
    assert_eq!(access(address), "token-missing");
    assert!(a.heads().is_empty());
    assert_eq!(give_token(address, &a.url, "token-a"), 204);
    assert_eq!(access(address), "ok");

    // A caller that still thinks Core follows A cannot leave A's token with B.
    follow(address, &b.url);
    assert_eq!(give_token(address, &a.url, "token-a"), 409);
    assert_eq!(access(address), "token-missing");
    assert!(b.heads().is_empty());
    assert_eq!(give_token(address, &b.url, "token-b"), 204);
    assert_eq!(access(address), "ok");

    // Back to A: B's token stays B's, also in a Core started again over the same files.
    let asked = a.asked_with("token-a");
    follow(address, &a.url);
    assert_eq!(access(address), "token-missing");
    drop(core);
    let (core, address) = start_core_with_kept_token(&directory, local);
    assert_eq!(access(address), "token-missing");
    assert_eq!(a.asked_with("token-a"), asked);
    follow(address, &b.url);
    assert_eq!(access(address), "ok");

    // Nor is it for a server on this machine, before or after a restart.
    follow(address, &format!("http://{local}"));
    assert_eq!(access(address), "token-missing");
    drop(core);
    let (core, address) = start_core_with_kept_token(&directory, local);
    assert_eq!(access(address), "token-missing");

    // The address Core was following cannot be read: it falls back to the environment's, without B's token.
    follow(address, &b.url);
    drop(core);
    fs::remove_dir_all(directory.db_dir()).unwrap();
    let (_core, address) = start_core_with_kept_token(&directory, local);
    assert_eq!(request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN)).1["url"], format!("http://{local}"));
    assert_eq!(access(address), "token-missing");
    untouched();
    assert!(b.asked_with("token-b") > 0);

    // A file replaced by hand names no server, so no other computer gets it.
    fs::write(directory.0.join("wordstation.token"), "bare-token").unwrap();
    let asked = b.asked_with("token-b");
    follow(address, &b.url);
    assert_eq!(access(address), "token-missing");
    assert_eq!(b.asked_with("token-b"), asked);
}

#[test]
fn a_question_reaches_a_remote_wordstation_and_outlives_a_redirect_and_a_restart() {
    let directory = FixtureDirectory::new();
    let tls = trusted_tls(&directory);
    let (server, elsewhere) = (TlsWordstation::serve(tls.clone()), TlsWordstation::serve(tls));
    let local = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (core, address) = start_core_with_inbox(&directory, local);
    follow(address, &server.url);
    assert_eq!(give_token(address, &server.url, "token-a"), 204);

    *server.redirect.lock().unwrap() = Some(elsewhere.url.clone());
    let key = grimoire_tools_key(address, "thread-a", "conv-a");
    request_with_body(address, "POST", "/tools/inbox/items", Some(&key), Some(inbox_question("op-1", "conv-a")));
    let body = wait_for_status(address, |body| body["lastAttempt"]["outcome"] == "unavailable");
    assert_eq!(body["waiting"]["queued"], 1);

    drop(core);
    let (_core, address) = start_core_with_kept_token(&directory, local);
    *server.redirect.lock().unwrap() = None;
    let body = wait_for_status(address, |body| body["waiting"]["queued"] == 0);
    assert_eq!((&body["lastAttempt"]["outcome"], &body["access"]["state"]), (&json!("ok"), &json!("ok")));
    assert!(elsewhere.heads().is_empty(), "the redirect was followed");
    server.asked_with("token-a");
    let registered: Vec<String> = server.heads().into_iter().filter(|head| head.starts_with("POST /api/v1/items ")).collect();
    let idempotency = |head: &String| head.lines().find(|line| line.to_ascii_lowercase().starts_with("idempotency-key: ")).unwrap().to_owned();
    assert!(registered.len() >= 2, "refused by the redirect, then taken");
    assert!(registered.iter().all(|head| idempotency(head) == idempotency(&registered[0])), "one question, asked again");
}

#[test]
fn a_server_whose_certificate_is_not_trusted_is_sent_nothing() {
    let (directory, stranger) = (FixtureDirectory::new(), FixtureDirectory::new());
    let server = TlsWordstation::serve(trusted_tls(&stranger));
    let local = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (_core, address) = start_core_with_inbox(&directory, local);
    follow(address, &server.url);
    assert_eq!(give_token(address, &server.url, "token-a"), 204);
    assert_eq!(access(address), "unreachable");
    assert!(server.heads().is_empty());
}

#[test]
fn a_token_cannot_be_given_where_core_has_no_wordstation() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let (_core, address) = start_core(&directory, &db.join("core.sqlite3"));
    let (status, _) = request_with_body(address, "PUT", "/inbox-tools/wordstation/token", Some(TOKEN), Some(json!({ "token": "ws_adp_x", "url": "http://127.0.0.1:3841" })));
    assert_eq!(status, 503);
}

#[test]
fn the_address_cannot_be_set_where_core_has_no_wordstation() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let (_core, address) = start_core(&directory, &db.join("core.sqlite3"));
    assert_eq!(request_with_body(address, "PUT", "/inbox-tools/wordstation", Some(TOKEN), Some(json!({ "url": "http://127.0.0.1:3841" }))).0, 503);
    let (status, body) = request(address, "GET", "/inbox-tools/wordstation", Some(TOKEN));
    assert_eq!((status, &body["configured"], &body["url"]), (200, &json!(false), &Value::Null));
}

#[test]
fn inbox_tools_are_off_without_a_wordstation() {
    let directory = FixtureDirectory::new();
    let db = directory.db_dir();
    fs::create_dir_all(&db).unwrap();
    let (_core, address) = start_core(&directory, &db.join("core.sqlite3"));
    let body = json!({ "tools": [], "origin": { "conversationId": "c", "providerId": "claude", "threadTitle": "t" }, "openItems": [], "openInVault": 0 });
    assert_eq!(request_with_body(address, "PUT", "/threads/thread-a/grimoire-tools", Some(TOKEN), Some(body)).0, 503);
}

#[test]
fn a_run_works_only_in_a_folder_that_exists_inside_the_vault() {
    let directory = FixtureDirectory::new();
    let vault = directory.0.join("Grimoire-next-dev").join("vault");
    fs::create_dir_all(vault.join("Development")).unwrap();
    fs::create_dir_all(directory.db_dir()).unwrap();
    let (_core, address) = start_core(&directory, &directory.db_dir().join("core.sqlite3"));
    let post = |path: &str, body: Value| {
        request_with_body(address, "POST", path, Some(TOKEN), Some(body))
    };
    assert_eq!(post("/threads", json!({ "threadId": "project-thread" })).0, 201);
    let run = |operation: &str, folder: &str| {
        post("/threads/project-thread/runs", json!({
            "operationId": operation, "providerId": "acp-synthetic", "prompt": "hello",
            "project": { "workingFolder": folder },
        }))
    };

    for (operation, folder) in [("outside", ".."), ("missing", "Development/none")] {
        let (status, body) = run(operation, folder);
        assert_eq!(status, 403, "{folder}");
        assert!(body.to_string().contains("working_folder_invalid"), "{body}");
    }
    assert_eq!(run("inside", "Development").0, 201);
}

// Managed services: processes a thread asks Core to start, outside any run.

fn project_tools_key(address: SocketAddr, thread: &str, project: Option<&str>) -> String {
    let mut origin = json!({ "conversationId": format!("conv-{thread}"), "providerId": "claude", "threadTitle": "A thread" });
    if let Some(project) = project {
        origin["projectId"] = json!(project);
    }
    let (status, body) = request_with_body(address, "PUT", &format!("/threads/{thread}/grimoire-tools"), Some(TOKEN), Some(json!({
        "vaultName": "notebooks", "tools": ["ask_human"], "origin": origin, "openItems": [], "openInVault": 0
    })));
    assert_eq!(status, 200, "{body}");
    body["key"].as_str().unwrap().to_owned()
}

fn system_exe(name: &str) -> String {
    format!(r"{}\System32\{name}", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned()))
}

fn service_call(address: SocketAddr, key: &str, action: &str, body: Value) -> Value {
    let (status, body) = request_with_body(address, "POST", &format!("/tools/services/{action}"), Some(key), Some(body));
    assert_eq!(status, 200, "{body}");
    body
}

fn start_request(directory: &FixtureDirectory, name: &str, args: &[&str]) -> Value {
    json!({ "name": name, "executable": system_exe("cmd.exe"), "args": args, "cwd": directory.0 })
}

fn process_running(pid: u64) -> bool {
    let output = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
    String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
}

fn processes_with(marker: &str) -> usize {
    let script = format!(
        "(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{marker}*' -and $_.Name -eq 'PING.EXE' }} | Measure-Object).Count"
    );
    let output = Command::new("powershell").args(["-NoProfile", "-Command", &script]).output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().parse().unwrap()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[cfg(windows)]
fn a_service_is_stopped_with_its_children_and_replaced_by_name() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let long = ["/c", "ping -n 7771 127.0.0.1 > nul"];

    let first = service_call(address, &key, "start", start_request(&directory, "web", &long));
    assert_eq!(first["status"], "running", "{first}");
    let first_pid = first["pid"].as_u64().unwrap();
    wait_until("the child to start", || processes_with("7771") == 1);

    let again = service_call(address, &key, "start", start_request(&directory, "web", &long));
    assert_eq!(again["status"], "refused", "{again}");
    assert!(process_running(first_pid));

    let replaced = service_call(address, &key, "start", {
        let mut request = start_request(&directory, "web", &["/c", "ping -n 7772 127.0.0.1 > nul"]);
        request["replace"] = json!(true);
        request
    });
    assert_eq!(replaced["status"], "running", "{replaced}");
    assert!(!process_running(first_pid), "the old service is gone");
    wait_until("the old child to go", || processes_with("7771") == 0);
    wait_until("the new child to start", || processes_with("7772") == 1);

    // Another project sees none of it.
    let other = project_tools_key(address, "thread-b", Some("project-b"));
    assert_eq!(service_call(address, &other, "status", json!({}))["services"], json!([]));
    assert_eq!(service_call(address, &other, "stop", json!({ "name": "web" }))["status"], "not_running");
    assert_eq!(processes_with("7772"), 1);

    let stopped = service_call(address, &key, "stop", json!({ "name": "web" }));
    assert_eq!((&stopped["status"], &stopped["state"]), (&json!("stopped"), &json!("stopped")), "{stopped}");
    wait_until("the child to go", || processes_with("7772") == 0);
    let listed = service_call(address, &key, "status", json!({ "name": "web" }));
    let states: Vec<&Value> = listed["services"].as_array().unwrap().iter().map(|row| &row["state"]).collect();
    assert_eq!(states, [&json!("stopped"), &json!("stopped")], "{listed}");
}

#[test]
#[cfg(windows)]
fn a_service_outlives_core_and_is_stopped_by_the_next_one() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let (mut core, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let started = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "ping -n 7773 127.0.0.1 > nul"]));
    let pid = started["pid"].as_u64().unwrap();

    stop_core(&mut core, address);
    assert!(process_running(pid), "Core's end leaves the service running");

    let (_next, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let listed = service_call(address, &key, "status", json!({}));
    assert_eq!((&listed["services"][0]["pid"], &listed["services"][0]["state"]), (&json!(pid), &json!("running")), "{listed}");
    assert_eq!(service_call(address, &key, "stop", json!({ "name": "web" }))["status"], "stopped");
    assert!(!process_running(pid));
    wait_until("the child to go", || processes_with("7773") == 0);
}

#[test]
#[cfg(windows)]
fn a_service_that_ends_is_recorded_with_its_code_and_its_output() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = project_tools_key(address, "thread-a", Some("project-a"));

    let started = service_call(address, &key, "start", start_request(&directory, "short", &["/c", "echo hello & exit 3"]));
    assert!(started["status"] == "running" || started["status"] == "exited", "{started}");
    let mut row = Value::Null;
    wait_until("the service to be recorded as ended", || {
        row = service_call(address, &key, "status", json!({ "name": "short" }))["services"][0].clone();
        row["state"] == "exited"
    });
    assert_eq!(row["exitCode"], 3, "{row}");
    let logs = service_call(address, &key, "logs", json!({ "name": "short", "tail": 10 }));
    assert!(logs["lines"].as_array().unwrap().iter().any(|line| line.as_str().unwrap().contains("hello")), "{logs}");

    // Waiting on a port the process never opens ends as soon as it is gone.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let mut request = start_request(&directory, "never", &["/c", "exit 0"]);
    request["ports"] = json!([port]);
    assert_eq!(service_call(address, &key, "start", request)["status"], "exited");
}

#[test]
#[cfg(windows)]
fn services_need_a_project_and_a_thread_key() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = project_tools_key(address, "thread-a", None);
    let refused = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "exit 0"]));
    assert_eq!(refused["status"], "refused", "{refused}");

    for token in [None, Some(TOKEN), Some(WRONG_TOKEN)] {
        let (status, _) = request_with_body(address, "POST", "/tools/services/status", token, Some(json!({})));
        assert_eq!(status, 401);
    }
    let project = project_tools_key(address, "thread-b", Some("project-a"));
    let mut relative = start_request(&directory, "web", &[]);
    relative["cwd"] = json!("relative");
    assert_eq!(service_call(address, &project, "start", relative)["status"], "refused");
    let mut unknown = start_request(&directory, "web", &[]);
    unknown["environment"] = json!({ "SECRET": "x" });
    // The answer to a malformed body is plain text, not JSON.
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    let body = unknown.to_string();
    write!(
        stream,
        "POST /tools/services/start HTTP/1.0\r\nAuthorization: Bearer {project}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    ).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 422") || response.starts_with("HTTP/1.1 422"), "{response}");
}

#[test]
#[cfg(windows)]
fn a_new_core_does_not_adopt_a_process_that_only_has_the_same_id() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let (mut core, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let started = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "ping -n 7774 127.0.0.1 > nul"]));
    let pid = started["pid"].as_u64().unwrap();
    stop_core(&mut core, address);

    // The id now belongs, as far as the ledger can tell, to a process created at another time.
    let db = Connection::open(directory.db_dir().join("core.sqlite3")).unwrap();
    db.execute("UPDATE managed_services SET created = created + 10000000", []).unwrap();
    drop(db);

    let (_next, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let listed = service_call(address, &key, "status", json!({}));
    assert_eq!(listed["services"][0]["state"], "lost", "{listed}");
    assert_eq!(service_call(address, &key, "stop", json!({ "name": "web" }))["status"], "not_running");
    assert!(process_running(pid), "a process that is not the service is left alone");
    // The name is free again.
    let again = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "exit 0"]));
    assert!(again["status"] == "running" || again["status"] == "exited", "{again}");

    Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output().unwrap();
}

#[test]
#[cfg(windows)]
fn a_service_that_died_while_core_was_down_is_recorded_as_lost() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = listener.local_addr().unwrap();
    let (mut core, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let started = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "ping -n 7775 127.0.0.1 > nul"]));
    let pid = started["pid"].as_u64().unwrap();
    stop_core(&mut core, address);
    Command::new("taskkill").args(["/F", "/T", "/PID", &pid.to_string()]).output().unwrap();
    wait_until("the service to die", || !process_running(pid));

    let (_next, address) = start_core_with_inbox(&directory, server);
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let listed = service_call(address, &key, "status", json!({}));
    assert_eq!(
        (&listed["services"][0]["state"], &listed["services"][0]["stopReason"]),
        (&json!("lost"), &json!("process not found")), "{listed}",
    );
}

#[test]
#[cfg(windows)]
fn a_person_lists_and_stops_the_services_of_a_project_with_cores_token() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = project_tools_key(address, "thread-a", Some("project-a"));
    let started = service_call(address, &key, "start", start_request(&directory, "web", &["/c", "ping -n 7776 127.0.0.1 > nul"]));
    let pid = started["pid"].as_u64().unwrap();

    assert_eq!(request(address, "GET", "/projects/project-a/services", None).0, 401);
    assert_eq!(request(address, "GET", "/projects/project-a/services", Some(&key)).0, 401);
    let (status, listed) = request(address, "GET", "/projects/project-a/services", Some(TOKEN));
    assert_eq!((status, &listed["services"][0]["name"], &listed["services"][0]["state"]), (200, &json!("web"), &json!("running")), "{listed}");
    assert_eq!(request(address, "GET", "/projects/project-b/services", Some(TOKEN)).1["services"], json!([]));

    let (_, other) = request(address, "POST", "/projects/project-b/services/web/stop", Some(TOKEN));
    assert_eq!(other["status"], "not_running");
    assert!(process_running(pid));
    let (_, stopped) = request(address, "POST", "/projects/project-a/services/web/stop", Some(TOKEN));
    assert_eq!(stopped["status"], "stopped", "{stopped}");
    assert!(!process_running(pid));
    let (_, after) = request(address, "GET", "/projects/project-a/services", Some(TOKEN));
    assert_eq!(after["services"][0]["stopReason"], "stopped by a person", "{after}");
    wait_until("the child to go", || processes_with("7776") == 0);
}

fn child_tools_key(address: SocketAddr, thread: &str, project: &str, parent: Option<&str>) -> String {
    let mut origin = json!({ "conversationId": format!("conv-{thread}"), "providerId": "claude", "threadTitle": "Operator", "projectId": project });
    if let Some(parent) = parent {
        origin["parentConversationId"] = json!(parent);
    }
    let (status, body) = request_with_body(address, "PUT", &format!("/threads/{thread}/grimoire-tools"), Some(TOKEN), Some(json!({
        "vaultName": "notebooks", "tools": ["ask_human"], "origin": origin, "openItems": [], "openInVault": 0
    })));
    assert_eq!(status, 200, "{body}");
    body["key"].as_str().unwrap().to_owned()
}

#[test]
#[cfg(windows)]
fn an_exit_nobody_asked_for_reaches_the_parent_once_and_a_stop_reaches_nobody() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let wordstation = Wordstation::serve(listener.try_clone().unwrap());
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = child_tools_key(address, "operator", "project-a", Some("conv-pm"));

    // One that is stopped on purpose.
    let quiet = service_call(address, &key, "start", start_request(&directory, "quiet", &["/c", "ping -n 7777 127.0.0.1 > nul"]));
    assert_eq!(quiet["status"], "running", "{quiet}");
    assert_eq!(service_call(address, &key, "stop", json!({ "name": "quiet" }))["status"], "stopped");
    // One that ends by itself.
    service_call(address, &key, "start", start_request(&directory, "loud", &["/c", "echo boom & exit 2"]));

    wait_until("the notice to reach the inbox", || {
        wordstation.received().iter().any(|(route, _, _)| route.contains("/api/v1/items"))
    });
    std::thread::sleep(Duration::from_secs(5));
    let items: Vec<Value> = wordstation.received().into_iter()
        .filter(|(route, _, _)| route.contains("/api/v1/items")).map(|(_, _, body)| body).collect();
    assert_eq!(items.len(), 1, "{items:?}");
    let item = &items[0];
    assert_eq!(item["title"], "Service loud stopped");
    assert_eq!(item["deliverTo"]["target"]["conversationId"], "conv-pm");
    assert_eq!(item["source"]["parentRef"], "conv-pm");
    assert!(item["question"].as_str().unwrap().contains("code 2"), "{item}");
    assert!(item["detail"].as_str().unwrap().contains("boom"), "{item}");
}

#[test]
#[cfg(windows)]
fn without_a_parent_the_thread_that_started_the_service_is_told() {
    let directory = FixtureDirectory::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let wordstation = Wordstation::serve(listener.try_clone().unwrap());
    let (_core, address) = start_core_with_inbox(&directory, listener.local_addr().unwrap());
    let key = child_tools_key(address, "pm", "project-a", None);
    service_call(address, &key, "start", start_request(&directory, "loud", &["/c", "exit 1"]));

    wait_until("the notice to reach the inbox", || {
        wordstation.received().iter().any(|(route, _, _)| route.contains("/api/v1/items"))
    });
    let received = wordstation.received();
    let item = &received.iter().find(|(route, _, _)| route.contains("/api/v1/items")).unwrap().2;
    assert_eq!(item["deliverTo"]["target"]["conversationId"], "conv-pm");
    assert_eq!(item["deliverTo"]["target"]["providerId"], "claude");
    assert!(item["source"]["parentRef"].is_null(), "{item}");
}

#[test]
fn a_remote_mcp_server_is_accepted_only_when_well_formed_and_never_echoed() {
    let (directory, db) = session_fixture("session-remote-mcp");
    let (mut core, address) = start_core(&directory, &db);
    create_thread_named(address, "remote-mcp");
    let secret = "Bearer sk-very-secret";
    let remote = |url: &str, kind: &str, headers: Value| json!({
        "name": "docs", "type": kind, "url": url, "headers": headers,
    });

    let refused = [
        ("ftp", remote("ftp://example.test/mcp", "http", json!({}))),
        ("file", remote("file:///etc/passwd", "http", json!({}))),
        ("nohost", remote("http://", "http", json!({}))),
        ("space", remote("http://example.test/a b", "http", json!({}))),
        ("kind", remote("http://example.test/mcp", "ws", json!({}))),
        ("name", remote("http://example.test/mcp", "http", json!({ "bad name": "x" }))),
        ("newline", remote("http://example.test/mcp", "http", json!({ "X": "a\r\nInjected: 1" }))),
        ("long", remote("http://example.test/mcp", "http", json!({ "X": "a".repeat(9000) }))),
        ("mixed", json!({ "name": "docs", "command": "node", "type": "http", "url": "http://example.test/mcp" })),
        ("typeless", json!({ "name": "docs", "url": "http://example.test/mcp" })),
        ("stdio-headers", json!({ "name": "docs", "command": "node", "headers": { "A": "b" } })),
    ];
    for (operation, server) in refused {
        let (status, body) = turn(address, "remote-mcp", operation, "go", json!({ "mcpServers": [server] }));
        assert_eq!(status, 400, "{operation}");
        assert!(!body.to_string().contains(secret), "{operation}: {body}");
    }
    let many = (0..40).map(|i| json!({ "name": format!("s{i}"), "type": "http", "url": "http://example.test/mcp" })).collect::<Vec<_>>();
    assert_eq!(turn(address, "remote-mcp", "many", "go", json!({ "mcpServers": many })).0, 400);

    let accepted = completed_turn(address, "remote-mcp", "fine", "go", json!({
        "mcpServers": [
            remote("http://127.0.0.1:9/mcp", "http", json!({ "Authorization": secret })),
            { "name": "feed", "type": "sse", "url": "https://example.test/sse" },
            { "name": "local", "command": "node", "args": ["a.js"] },
        ],
    }));
    assert!(!accepted.to_string().contains(secret), "{accepted}");
    let listed = call(address, "GET", "/provider-sessions").1.to_string();
    assert!(!listed.contains(secret) && !listed.contains("127.0.0.1:9"), "{listed}");
    stop_core(&mut core, address);
}
