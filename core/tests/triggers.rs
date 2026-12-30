//! File and interval triggers against the real Core binary and a stub Task service
//! (`docs/triggers.md`). Windows only, like the other tests of the binary's work.
#![cfg(windows)]

use rusqlite::Connection;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const TRIGGER_TOKEN: &str = "wst_synthetic-trigger-token";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Several scans at the one-second interval and settle of these tests.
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
    inbox: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        let temp = temp.to_str().unwrap().trim_start_matches(r"\\?\");
        let root = PathBuf::from(temp).join(format!("grimoire-core-trigger-{label}-{}-{stamp}", std::process::id()));
        let data = root.join("Grimoire-next-dev");
        let inbox = data.join("vault").join("Triggers").join("inbox");
        fs::create_dir_all(data.join("db")).unwrap();
        fs::create_dir_all(&inbox).unwrap();
        Self { db: data.join("db").join("core.sqlite"), inbox, root }
    }

    fn start(&self) -> Core {
        self.start_as(true)
    }

    /// Without `short`, the intervals a person may set are the ones allowed.
    fn start_with(&self, extra: &[(&str, &str)]) -> Core {
        self.spawn(true, extra)
    }

    fn start_as(&self, short: bool) -> Core {
        self.spawn(short, &[])
    }

    fn spawn(&self, short: bool, extra: &[(&str, &str)]) -> Core {
        let mut command = Command::new(env!("CARGO_BIN_EXE_grimoire-core"));
        command
            .arg("127.0.0.1:0")
            .env("LOCALAPPDATA", &self.root)
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &self.db)
            .env("GRIMOIRE_CORE_TEST_TRIGGER_INTERVALS", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for name in [
            "GRIMOIRE_CORE_A2A", "GRIMOIRE_CORE_A2A_LISTEN", "GRIMOIRE_CORE_VAULT_ROOT", "GRIMOIRE_CORE_WORK_DIR",
            "GRIMOIRE_CORE_OPERATIONAL_VAULT", "GRIMOIRE_CORE_WORDSTATION_URL", "GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE",
            "GRIMOIRE_CORE_TOOLS_NODE", "GRIMOIRE_CORE_TOOLS_SCRIPT", "GRIMOIRE_CORE_TOOLS_CONNECTION_FILE",
        ] {
            command.env_remove(name);
        }
        if !short {
            command.env_remove("GRIMOIRE_CORE_TEST_TRIGGER_INTERVALS");
        }
        command.envs(extra.iter().copied());
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        Core { address: line.trim().parse().unwrap(), child }
    }

    /// Points Core at a Task service and sets up the triggers.
    fn set_up(&self, service: SocketAddr, triggers: Value) {
        let data = self.db.parent().unwrap();
        fs::write(
            data.join("task-service.json"),
            json!({ "url": format!("http://{service}"), "toolToken": "tool-token", "coreToken": "core-token" }).to_string(),
        )
        .unwrap();
        fs::write(data.join("triggers.json"), json!({ "triggers": triggers }).to_string()).unwrap();
    }

    fn drop_file(&self, name: &str, content: &str) {
        fs::write(self.inbox.join(name), content).unwrap();
    }

    fn sql<T: rusqlite::types::FromSql>(&self, query: &str) -> T {
        let db = Connection::open(&self.db).unwrap();
        db.busy_timeout(TIMEOUT).unwrap();
        db.query_row(query, [], |r| r.get(0)).unwrap()
    }

    fn events(&self, state: &str) -> i64 {
        self.sql(&format!("SELECT COUNT(*) FROM trigger_events WHERE state = '{state}'"))
    }
}

fn files() -> Value {
    json!({ "id": "drop", "kind": "files", "folder": "Triggers/inbox", "intervalSeconds": 1, "settleSeconds": 1,
            "token": TRIGGER_TOKEN, "taskFolder": "work" })
}

fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[derive(Clone)]
struct Received {
    path: String,
    bearer: String,
    body: Value,
    at: Instant,
}

/// How the stub answers the next request.
#[derive(Clone, Copy)]
enum Reply {
    Task,
    /// Read, then closed without an answer.
    Drop,
    Status(u16, &'static str),
    /// No room: asked to come back in this many seconds.
    Full(u64),
    /// A limit that waiting does not lift.
    Budget,
}

/// Run once, with the body of the next request, before it is answered.
type Meanwhile = Arc<Mutex<Option<Box<dyn FnOnce(&Value) + Send>>>>;

/// A Task service's trigger route: the same key is the same Task.
struct Stub {
    meanwhile: Meanwhile,
    /// Every request with this token is answered as a full trigger.
    full: Arc<Mutex<Option<String>>>,
    /// As the service at `maxOpen`: past this many keys a new one finds no room, a known one is answered.
    room: Arc<Mutex<Option<(usize, u64)>>>,
    address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    replies: Arc<Mutex<Vec<Reply>>>,
    /// Every request of this title is answered 500.
    failing: Arc<Mutex<Option<String>>>,
}

impl Stub {
    fn new() -> Self {
        Self::on("127.0.0.1:0".parse().unwrap())
    }

    fn on(address: SocketAddr) -> Self {
        let listener = TcpListener::bind(address).unwrap();
        let address = listener.local_addr().unwrap();
        let received: Arc<Mutex<Vec<Received>>> = Arc::default();
        let replies: Arc<Mutex<Vec<Reply>>> = Arc::default();
        let failing: Arc<Mutex<Option<String>>> = Arc::default();
        let meanwhile: Meanwhile = Arc::default();
        let hook = meanwhile.clone();
        let full: Arc<Mutex<Option<String>>> = Arc::default();
        let no_room = full.clone();
        let room: Arc<Mutex<Option<(usize, u64)>>> = Arc::default();
        let places = room.clone();
        let (seen, planned, broken) = (received.clone(), replies.clone(), failing.clone());
        std::thread::spawn(move || {
            let mut keys: Vec<String> = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut path, mut bearer, mut length) = (String::new(), String::new(), 0);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                if let Some(found) = line.split_whitespace().nth(1) {
                    path = found.to_owned();
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
                        break;
                    }
                    let Some((name, value)) = header.split_once(':') else { continue };
                    if name.eq_ignore_ascii_case("authorization") {
                        bearer = value.trim().trim_start_matches("Bearer ").to_owned();
                    } else if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                if reader.read_exact(&mut body).is_err() {
                    continue;
                }
                let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let key = body["eventId"].as_str().unwrap_or_default().to_owned();
                let run = hook.lock().unwrap().take();
                if let Some(run) = run {
                    run(&body);
                }
                seen.lock().unwrap().push(Received { path, bearer, body, at: Instant::now() });
                let fails = broken.lock().unwrap().as_deref() == seen.lock().unwrap().last().unwrap().body["title"].as_str();
                let full_here = no_room.lock().unwrap().as_deref() == Some(&seen.lock().unwrap().last().unwrap().bearer);
                let reply = if full_here {
                    Reply::Full(1)
                } else if fails {
                    Reply::Status(500, "internal")
                } else {
                    let mut planned = planned.lock().unwrap();
                    if planned.is_empty() { Reply::Task } else { planned.remove(0) }
                };
                // A dropped answer comes after the Task is made: the hard case.
                let duplicate = keys.contains(&key);
                let reply = match (*places.lock().unwrap(), reply) {
                    (Some((most, seconds)), Reply::Task) if !duplicate && keys.len() >= most => Reply::Full(seconds),
                    (_, reply) => reply,
                };
                if !duplicate && !matches!(reply, Reply::Status(..) | Reply::Full(_) | Reply::Budget) {
                    keys.push(key.clone());
                }
                let mut header = String::new();
                let (status, answer) = match reply {
                    Reply::Full(seconds) => {
                        header = format!("Retry-After: {seconds}\r\n");
                        (429, json!({ "error": "trigger_open_limit", "retryable": true, "retryAfterSeconds": seconds, "maxOpen": 1 }))
                    }
                    Reply::Budget => (429, json!({ "error": "trigger_budget_limit", "retryable": false })),
                    Reply::Drop => continue,
                    Reply::Task => {
                        let index = keys.iter().position(|k| *k == key).unwrap();
                        (200, json!({ "taskId": format!("task-{index}"), "duplicate": duplicate, "state": "queued" }))
                    }
                    Reply::Status(status, code) => (status, json!({ "error": { "code": code, "message": "no" } })),
                };
                let answer = answer.to_string();
                let _ = write!(stream, "HTTP/1.1 {status} X\r\n{header}Content-Length: {}\r\n\r\n{answer}", answer.len());
            }
        });
        Self { address, received, replies, failing, meanwhile, full, room }
    }

    fn requests(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn reply(&self, replies: &[Reply]) {
        self.replies.lock().unwrap().extend_from_slice(replies);
    }
}

fn get(core: &Core, path: &str, token: &str) -> (u16, String) {
    let mut stream = TcpStream::connect_timeout(&core.address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(stream, "GET {path} HTTP/1.0\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, response.split_once("\r\n\r\n").unwrap().1.to_owned())
}

#[test]
fn nothing_changed_registers_nothing_and_one_file_registers_once_across_restarts() {
    let fixture = Fixture::new("once");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());

    fixture.drop_file("Weekly report.md", "Summarise the week.");
    wait_for("the registration", || fixture.events("registered") == 1);
    std::thread::sleep(QUIET);
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/trigger/tasks");
    assert_eq!(requests[0].bearer, TRIGGER_TOKEN);
    assert_eq!(requests[0].body["title"], "Weekly report");
    assert_eq!(requests[0].body["folder"], "work");
    assert_eq!(requests[0].body["instructions"], "File: Triggers/inbox/Weekly report.md\n\nSummarise the week.");
    assert_eq!(requests[0].body.as_object().unwrap().len(), 4);

    // Saved again with the same content, then Core restarted: the cursor holds.
    fixture.drop_file("Weekly report.md", "Summarise the week.");
    std::thread::sleep(QUIET);
    drop(core);
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);

    // Changed content is a new event.
    fixture.drop_file("Weekly report.md", "Summarise the month.");
    wait_for("the change", || fixture.events("registered") == 2);
    assert_ne!(stub.requests()[1].body["eventId"], stub.requests()[0].body["eventId"]);

    // Nothing was started here, and neither the database nor the list holds a token.
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM runs"), 0);
    let kept: i64 = fixture.sql(&format!(
        "SELECT COUNT(*) FROM trigger_events WHERE body IS NOT NULL OR instr(coalesce(reason, ''), '{TRIGGER_TOKEN}') > 0"
    ));
    assert_eq!(kept, 0);
    let (status, list) = get(&core, "/triggers", TOKEN);
    assert_eq!(status, 200);
    assert!(!list.contains(TRIGGER_TOKEN) && !list.contains("Summarise"));
    let list: Value = serde_json::from_str(&list).unwrap();
    assert_eq!(list["events"][0]["state"], "registered");
    assert_eq!(list["events"][0]["taskId"], "task-1");
    assert_eq!(list["triggers"][0]["problem"], Value::Null);
    assert_eq!(get(&core, "/triggers", "wrong").0, 401);
}

#[test]
fn a_cut_answer_is_sent_again_with_the_same_id_also_after_a_restart() {
    let fixture = Fixture::new("cut");
    let stub = Stub::new();
    stub.reply(&[Reply::Drop, Reply::Status(500, "internal")]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "Do a.");
    wait_for("the first send", || !stub.requests().is_empty());
    drop(core);
    assert_eq!(fixture.events("registered"), 0);

    let _core = fixture.start();
    wait_for("the registration", || fixture.events("registered") == 1);
    let requests = stub.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests.iter().all(|r| r.body == requests[0].body));
    // The stub made the Task at the dropped send, so the answer that arrived was for that one.
    assert_eq!(fixture.sql::<String>("SELECT task_id FROM trigger_events"), "task-0");
}

#[test]
fn while_the_service_is_down_an_event_waits_and_is_registered_once() {
    let fixture = Fixture::new("down");
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    fixture.set_up(closed, json!([files()]));
    let _core = fixture.start();
    fixture.drop_file("a.md", "Do a.");
    wait_for("a try", || fixture.sql::<i64>("SELECT COALESCE(SUM(attempts), 0) FROM trigger_events") > 0);
    std::thread::sleep(QUIET);
    // Backed off, not polled: 2, 4, 8 seconds.
    assert!(fixture.sql::<i64>("SELECT attempts FROM trigger_events") <= 4);
    assert_eq!(fixture.events("detected"), 1);
    assert_eq!(fixture.sql::<i64>("SELECT failures FROM trigger_events"), 0);

    let stub = Stub::on(closed);
    wait_for("the registration", || fixture.events("registered") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn a_refusal_is_recorded_and_not_sent_again_until_the_file_is_saved_again() {
    let fixture = Fixture::new("refused");
    let stub = Stub::new();
    stub.reply(&[
        Reply::Budget,
        Reply::Status(409, "idempotency_conflict"),
        Reply::Status(403, "folder_not_allowed"),
        Reply::Status(401, "unauthorized"),
    ]);
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    for (count, name) in ["a.md", "b.md", "c.md", "d.md"].into_iter().enumerate() {
        fixture.drop_file(name, "Do it.");
        wait_for("the refusal", || fixture.events("rejected") == count as i64 + 1);
    }
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 4);
    assert_eq!(
        fixture.sql::<String>("SELECT group_concat(reason, ' ') FROM (SELECT reason FROM trigger_events ORDER BY rowid)"),
        "http_429:trigger_budget_limit http_409:idempotency_conflict http_403:folder_not_allowed http_401:unauthorized",
    );

    fixture.drop_file("a.md", "Do it.");
    wait_for("the second asking", || fixture.events("registered") == 1);
    assert_eq!(stub.requests().len(), 5);
}

#[test]
fn a_file_being_written_broken_or_too_large_is_not_registered() {
    let fixture = Fixture::new("unfit");
    let stub = Stub::new();
    let mut trigger = files();
    trigger["maxBytes"] = json!(64);
    fixture.set_up(stub.address, json!([trigger]));
    let _core = fixture.start();

    // Held open by a writer, which lets others read.
    let mut writing = fs::OpenOptions::new().write(true).create(true).share_mode(0x1).open(fixture.inbox.join("open.md")).unwrap();
    writing.write_all(b"Half of it").unwrap();
    fixture.drop_file("later.md.part", "Not yet.");
    fixture.drop_file(".hidden.md", "Hidden.");
    fixture.drop_file("empty.md", "");
    fixture.drop_file("bad.json", "{ \"a\":");
    fs::write(fixture.inbox.join("bytes.md"), [0xff, 0xfe, 0x00]).unwrap();
    fixture.drop_file("large.md", &"x".repeat(65));
    fixture.drop_file("leak.md", TRIGGER_TOKEN);
    wait_for("the unfit files", || fixture.events("rejected") == 5);
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());
    assert_eq!(fixture.events("rejected"), 5);

    writing.write_all(b" and the rest.").unwrap();
    drop(writing);
    fs::rename(fixture.inbox.join("later.md.part"), fixture.inbox.join("later.md")).unwrap();
    wait_for("the finished files", || fixture.events("registered") == 2);
    let mut told: Vec<String> =
        stub.requests().iter().map(|r| r.body["instructions"].as_str().unwrap().to_owned()).collect();
    told.sort();
    assert!(told[0].ends_with("later.md\n\nNot yet."));
    assert!(told[1].ends_with("open.md\n\nHalf of it and the rest."));
}

#[test]
fn only_a_plain_folder_inside_the_vault_is_watched() {
    let fixture = Fixture::new("outside");
    let stub = Stub::new();
    let data = fixture.db.parent().unwrap().parent().unwrap();
    let outside = fixture.root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.md"), "Outside.").unwrap();
    fs::create_dir_all(data.join("vault").join(".grimoire")).unwrap();
    fs::write(data.join("vault").join(".grimoire").join("a.md"), "Hidden.").unwrap();
    // A junction inside the vault that leads out of it, and a hard link to a file outside.
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(data.join("vault").join("Triggers").join("link"))
        .arg(&outside)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());
    fs::hard_link(outside.join("secret.md"), fixture.inbox.join("linked.md")).unwrap();
    let folders = ["../../outside", "Triggers/link", ".grimoire", outside.to_str().unwrap(), ""];
    let triggers: Vec<Value> = folders
        .iter()
        .enumerate()
        .map(|(index, folder)| {
            let mut trigger = files();
            trigger["id"] = json!(format!("t{index}"));
            trigger["folder"] = json!(folder);
            trigger
        })
        .chain([files()])
        .collect();
    fixture.set_up(stub.address, json!(triggers));
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 0);
    let list: Value = serde_json::from_str(&get(&core, "/triggers", TOKEN).1).unwrap();
    let refused = list["triggers"].as_array().unwrap().iter().filter(|t| !t["problem"].is_null()).count();
    assert_eq!(refused, folders.len());
    fs::remove_dir(data.join("vault").join("Triggers").join("link")).unwrap();
}

#[test]
fn an_interval_registers_each_new_slot_once_and_holds_one_while_the_service_is_down() {
    let fixture = Fixture::new("interval");
    let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let trigger = json!({ "id": "tick", "kind": "interval", "intervalSeconds": 2, "token": TRIGGER_TOKEN,
                          "taskFolder": "work", "title": "Check", "instructions": "Look." });
    fixture.set_up(closed, json!([trigger]));
    let _core = fixture.start();
    wait_for("the first slot", || fixture.events("detected") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 1);

    let stub = Stub::on(closed);
    wait_for("two slots", || fixture.events("registered") >= 2);
    let requests = stub.requests();
    assert_ne!(requests[0].body["eventId"], requests[1].body["eventId"]);
    assert_eq!(requests[0].body["title"], "Check");
}

#[test]
fn an_event_that_keeps_failing_holds_up_no_other_event_or_trigger() {
    let fixture = Fixture::new("independent");
    let stub = Stub::new();
    *stub.failing.lock().unwrap() = Some("a".to_owned());
    let other = fixture.inbox.with_file_name("other");
    fs::create_dir_all(&other).unwrap();
    let mut second = files();
    second["id"] = json!("other");
    second["folder"] = json!("Triggers/other");
    fixture.set_up(stub.address, json!([files(), second]));
    let _core = fixture.start();
    fixture.drop_file("a.md", "Do a.");
    wait_for("the failing send", || !stub.requests().is_empty());
    fixture.drop_file("b.md", "Do b.");
    fs::write(other.join("c.md"), "Do c.").unwrap();
    wait_for("the others", || fixture.events("registered") == 2);
    wait_for("another try of a", || stub.requests().iter().filter(|r| r.body["title"] == "a").count() >= 2);
    assert_eq!(fixture.events("detected"), 1);
}

#[test]
fn a_name_that_holds_a_token_is_neither_sent_nor_written_down() {
    let fixture = Fixture::new("names");
    let stub = Stub::new();
    let ignored = json!({ "id": "off", "kind": "files", "token": "wst_token-of-an-ignored-entry", "taskFolder": "work" });
    fixture.set_up(stub.address, json!([files(), ignored]));
    let core = fixture.start();
    let secrets = [TRIGGER_TOKEN, "tool-token", "core-token", TOKEN, "wst_token-of-an-ignored-entry"];
    for (index, secret) in secrets.iter().enumerate() {
        fixture.drop_file(&format!("name-{index}-{secret}.md"), "Harmless.");
    }
    wait_for("the refusals", || fixture.events("rejected") == secrets.len() as i64);
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());
    assert_eq!(fixture.events("rejected"), secrets.len() as i64);
    let db = Connection::open(&fixture.db).unwrap();
    let list = get(&core, "/triggers", TOKEN).1;
    for secret in secrets {
        let kept: i64 = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM trigger_cursors WHERE instr(name, ?1) > 0)
                      + (SELECT COUNT(*) FROM trigger_events
                          WHERE instr(subject || coalesce(body, '') || coalesce(reason, ''), ?1) > 0)",
                [secret],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(kept, 0);
        assert!(!list.contains(secret));
    }
}

#[test]
fn no_file_is_read_while_the_task_service_tokens_are_unknown() {
    let fixture = Fixture::new("unknown-tokens");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let config = fixture.db.parent().unwrap().join("task-service.json");
    let readable = fs::read_to_string(&config).unwrap();
    fs::remove_file(&config).unwrap();
    fixture.drop_file("tool.md", "The token is tool-token.");
    fixture.drop_file("name-core-token.md", "Harmless.");
    let _core = fixture.start();
    std::thread::sleep(QUIET);
    // Half written is as unknown as missing.
    fs::write(&config, &readable[..readable.len() / 2]).unwrap();
    std::thread::sleep(QUIET);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 0);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_cursors"), 0);

    fs::write(&config, readable).unwrap();
    wait_for("the refusals", || fixture.events("rejected") == 2);
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());
}

#[test]
fn hidden_and_system_files_are_left_alone() {
    let fixture = Fixture::new("hidden");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    // Marked before Core looks.
    for (name, attributes) in [("desktop.ini", vec!["+h", "+s"]), ("hidden.md", vec!["+h"]), ("system.md", vec!["+s"])] {
        fixture.drop_file(name, "[.ShellClassInfo]");
        let marked = Command::new("attrib").args(attributes).arg(fixture.inbox.join(name)).status().unwrap();
        assert!(marked.success());
    }
    fixture.drop_file("plain.md", "Do it.");
    let _core = fixture.start();
    wait_for("the plain file", || fixture.events("registered") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 1);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_cursors"), 1);
}

#[test]
fn an_interval_under_five_seconds_is_refused() {
    let fixture = Fixture::new("floor");
    let stub = Stub::new();
    let mut under = files();
    under["intervalSeconds"] = json!(4);
    let mut at = files();
    at["id"] = json!("at");
    at["intervalSeconds"] = json!(5);
    fixture.set_up(stub.address, json!([under, at]));
    let core = fixture.start_as(false);
    let list: Value = serde_json::from_str(&get(&core, "/triggers", TOKEN).1).unwrap();
    assert_eq!(
        list["triggers"],
        json!([
            { "id": "at", "kind": "files", "problem": null },
            { "id": "drop", "problem": "intervalSeconds must be 5 to 86400" },
        ]),
    );
}

/// F1: saved again with the same content, moved away and moved back.
#[test]
fn a_file_put_back_as_it_was_is_not_asked_again_also_after_a_restart() {
    let fixture = Fixture::new("put-back");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    let file = fixture.inbox.join("same.md");
    let away = fixture.root.join("same.md");
    let modified = || fs::metadata(&file).unwrap().modified().unwrap();
    let cursor_at = || -> i64 { fixture.sql("SELECT modified FROM trigger_cursors WHERE name = 'same.md'") };
    let gone = || -> i64 { fixture.sql("SELECT COUNT(*) FROM trigger_gone") };
    fixture.drop_file("same.md", "Do this once.");
    wait_for("the first registration", || fixture.events("registered") == 1);

    let before = cursor_at();
    std::thread::sleep(Duration::from_millis(100));
    fixture.drop_file("same.md", "Do this once.");
    wait_for("the save to be seen", || cursor_at() != before);
    fs::rename(&file, &away).unwrap();
    wait_for("the file to be missed", || gone() == 1);
    fs::rename(&away, &file).unwrap();
    wait_for("the file to be seen again", || gone() == 0);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);

    // Gone while Core restarts.
    fs::rename(&file, &away).unwrap();
    wait_for("the file to be missed", || gone() == 1);
    drop(core);
    let _core = fixture.start();
    std::thread::sleep(QUIET);
    fs::rename(&away, &file).unwrap();
    wait_for("the file to be seen again", || gone() == 0);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);

    // Removed and written anew is a new request, with the same content too.
    let old = modified();
    fs::remove_file(&file).unwrap();
    wait_for("the file to be missed", || gone() == 1);
    fixture.drop_file("same.md", "Do this once.");
    assert_ne!(modified(), old);
    wait_for("the second registration", || fixture.events("registered") == 2);
    assert_eq!(stub.requests().len(), 2);
}

/// F3: the same slot of two triggers with one token is two keys.
#[test]
fn interval_triggers_that_share_a_token_do_not_share_event_ids() {
    let fixture = Fixture::new("shared-token");
    let stub = Stub::new();
    let interval = |id: &str| {
        json!({ "id": id, "kind": "interval", "intervalSeconds": 2, "token": TRIGGER_TOKEN, "taskFolder": "work",
                "title": id, "instructions": "Look." })
    };
    fixture.set_up(stub.address, json!([interval("one"), interval("two")]));
    let _core = fixture.start();
    wait_for("two slots of each", || stub.requests().len() >= 4);
    let mut keys = std::collections::HashSet::new();
    for received in stub.requests() {
        let id = received.body["eventId"].as_str().unwrap();
        let title = received.body["title"].as_str().unwrap();
        assert!(id.starts_with(&format!("interval-{title}-2-")), "{id}");
        assert!(keys.insert(id.to_owned()), "{id} was used twice");
    }
}

/// Other content under the same name, size and modification time is another request.
#[test]
fn other_content_put_in_place_of_a_gone_file_is_asked_even_with_the_same_size_and_time() {
    let fixture = Fixture::new("same-time");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    let file = fixture.inbox.join("order.md");
    let gone = || -> i64 { fixture.sql("SELECT COUNT(*) FROM trigger_gone") };
    fixture.drop_file("order.md", "Buy 1 apple.");
    wait_for("the first registration", || fixture.events("registered") == 1);
    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    fs::remove_file(&file).unwrap();
    wait_for("the file to be missed", || gone() == 1);

    let other = fixture.root.join("order.md");
    fs::write(&other, "Buy 9 pears.").unwrap();
    fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
    fs::rename(&other, &file).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), modified);
    wait_for("the second registration", || fixture.events("registered") == 2);
    assert!(stub.requests()[1].body["instructions"].as_str().unwrap().contains("Buy 9 pears."));
}

/// With as many events waiting as may, a file that is back is still seen to be back.
#[test]
fn a_file_put_back_while_events_are_full_is_not_asked_again_when_saved_again() {
    let fixture = Fixture::new("full");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    // Sorted after the files that fill the wait.
    let file = fixture.inbox.join("zzz.md");
    let away = fixture.root.join("zzz.md");
    let cursor_at = || -> i64 { fixture.sql("SELECT modified FROM trigger_cursors WHERE name = 'zzz.md'") };
    let gone = || -> i64 { fixture.sql("SELECT COUNT(*) FROM trigger_gone") };
    let own = || -> i64 { fixture.sql("SELECT COUNT(*) FROM trigger_events WHERE subject = 'Triggers/inbox/zzz.md'") };
    fixture.drop_file("zzz.md", "Do this once.");
    wait_for("the first registration", || fixture.events("registered") == 1);
    fs::rename(&file, &away).unwrap();
    wait_for("the file to be missed", || gone() == 1);

    let nobody = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    fixture.set_up(nobody, json!([files()]));
    for n in 0..100 {
        fixture.drop_file(&format!("f{n:03}.md"), "Waits.");
    }
    wait_for("the wait to be full", || fixture.events("detected") == 100);

    fs::rename(&away, &file).unwrap();
    wait_for("the file to be seen again", || gone() == 0);
    let before = cursor_at();
    fixture.drop_file("zzz.md", "Do this once.");
    wait_for("the save to be seen", || cursor_at() != before);
    assert_eq!(own(), 1);
    assert_eq!(fixture.events("detected"), 100);
}

/// An address nothing listens on.
fn nobody() -> SocketAddr {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap()
}

fn events_because(fixture: &Fixture, reason: &str) -> i64 {
    fixture.sql(&format!("SELECT COUNT(*) FROM trigger_events WHERE reason = '{reason}'"))
}

/// The service tells senders apart by the token: a registration whose answer was lost is not sent as another's.
#[test]
fn an_event_is_only_sent_with_the_token_it_was_detected_under() {
    const OTHER: &str = "wst_synthetic-other-token";
    let fixture = Fixture::new("rebind");
    let stub = Stub::new();
    stub.reply(&[Reply::Drop]);
    let with = |token: &str| {
        let mut entry = files();
        entry["token"] = json!(token);
        json!([entry])
    };
    fixture.set_up(stub.address, with(TRIGGER_TOKEN));
    let core = fixture.start();
    fixture.drop_file("once.md", "Do this once.");
    wait_for("the request that is not answered", || stub.requests().len() == 1);
    fixture.set_up(stub.address, with(OTHER));
    wait_for("the event to be held", || events_because(&fixture, "token_changed") == 1);
    drop(core);
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    assert_eq!(fixture.events("detected"), 1);
    let (_, list) = get(&core, "/triggers", TOKEN);
    assert!(list.contains("token_changed") && !list.contains("Do this once"));
    // Only the fingerprint of the token is kept.
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE token_hash LIKE 'wst_%'"), 0);

    fixture.set_up(stub.address, with(TRIGGER_TOKEN));
    wait_for("the registration", || fixture.events("registered") == 1);
    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.bearer == TRIGGER_TOKEN));
    assert_eq!(requests[0].body, requests[1].body);
}

/// A held event of an interval holds up none of its later slots.
#[test]
fn an_interval_goes_on_under_a_new_token_while_the_old_event_is_held() {
    let fixture = Fixture::new("rebind-interval");
    let stub = Stub::new();
    let with = |token: &str| {
        json!([{ "id": "tick", "kind": "interval", "intervalSeconds": 1, "token": token, "taskFolder": "work",
                 "title": "Tick", "instructions": "Look." }])
    };
    fixture.set_up(nobody(), with(TRIGGER_TOKEN));
    let _core = fixture.start();
    wait_for("an event that waits", || fixture.events("detected") == 1);
    fixture.set_up(stub.address, with("wst_synthetic-other-token"));
    wait_for("a later slot", || fixture.events("registered") >= 1);
    assert_eq!(events_because(&fixture, "token_changed"), 1);
    assert!(stub.requests().iter().all(|request| request.bearer != TRIGGER_TOKEN));
}

/// Writes `content` beside the vault with the time of `file` and renames it over it.
fn replace_keeping_time(fixture: &Fixture, file: &std::path::Path, content: &str) {
    let modified = fs::metadata(file).unwrap().modified().unwrap();
    let other = fixture.root.join("replacement");
    fs::write(&other, content).unwrap();
    fs::File::options().write(true).open(&other).unwrap().set_modified(modified).unwrap();
    fs::rename(&other, file).unwrap();
    assert_eq!(fs::metadata(file).unwrap().modified().unwrap(), modified);
}

/// Replaced in one step, so never seen to be gone.
#[test]
fn other_content_put_over_a_file_with_the_same_size_and_time_is_asked_once() {
    let fixture = Fixture::new("stat");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    let file = fixture.inbox.join("fixed.md");
    fixture.drop_file("fixed.md", "AAAA");
    wait_for("the first registration", || fixture.events("registered") == 1);
    replace_keeping_time(&fixture, &file, "BBBB");
    wait_for("the second registration", || fixture.events("registered") == 2);
    assert!(stub.requests()[1].body["instructions"].as_str().unwrap().ends_with("BBBB"));
    // While Core is down too. Also written in place, keeping the time.
    drop(core);
    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, "CCCC").unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    let _core = fixture.start();
    wait_for("the third registration", || fixture.events("registered") == 3);
    // The same content put over it is nothing new.
    replace_keeping_time(&fixture, &file, "CCCC");
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 3);
}

/// Where the metadata cannot be trusted: every file is read again in time, and that alone asks nothing.
#[test]
fn every_file_is_read_again_in_time_without_being_asked_again() {
    let fixture = Fixture::new("recheck");
    let stub = Stub::new();
    stub.reply(&[Reply::Budget]);
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start_with(&[("GRIMOIRE_CORE_TEST_TRIGGER_RECHECK_SECONDS", "3")]);
    fixture.drop_file("refused.md", "No room.");
    wait_for("the refusal", || fixture.events("rejected") == 1);
    let db = Connection::open(&fixture.db).unwrap();
    db.busy_timeout(TIMEOUT).unwrap();
    db.execute("UPDATE trigger_cursors SET hash = 'not read'", []).unwrap();
    wait_for("the file to be read again", || {
        fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_cursors WHERE hash = 'not read'") == 0
    });
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
}

/// What became a credential after it was detected, and what the settings say, is looked for before sending.
#[test]
fn a_request_that_holds_a_credential_by_the_time_it_is_sent_is_not_sent() {
    const SECRET: &str = "synthetic-later-secret";
    let fixture = Fixture::new("guard");
    let stub = Stub::new();
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("waits.md", &format!("Use {SECRET} here."));
    wait_for("the event that waits", || fixture.events("detected") == 1);

    let said = |id: &str, title: &str, instructions: &str| {
        json!({ "id": id, "kind": "interval", "intervalSeconds": 1, "token": TRIGGER_TOKEN, "taskFolder": "work",
                "title": title, "instructions": instructions })
    };
    fixture.set_up(
        stub.address,
        json!([
            files(),
            // Ignored, and its token is a secret all the same.
            { "id": "broken", "token": SECRET },
            said("set-up", "Settings", &format!("Use {SECRET} here.")),
            said("service", "Holds tool-token", "Look."),
        ]),
    );
    wait_for("the refusals", || events_because(&fixture, "holds_a_credential") >= 2);
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty(), "a credential was sent");
    let kept: i64 = fixture.sql(&format!(
        "SELECT COUNT(*) FROM trigger_events WHERE instr(subject || coalesce(body, '') || coalesce(reason, ''), '{SECRET}') > 0
            OR instr(coalesce(body, ''), 'tool-token') > 0"
    ));
    assert_eq!(kept, 0);
    let (_, list) = get(&core, "/triggers", TOKEN);
    assert!(list.contains("it holds a credential") && !list.contains(SECRET));
}

/// A refused file can be asked again also after its event has been removed, and only when saved again.
#[test]
fn a_refused_file_is_asked_again_when_saved_after_its_event_is_removed() {
    let fixture = Fixture::new("retention");
    let stub = Stub::new();
    stub.reply(&[Reply::Budget]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("full.md", "No room yet.");
    wait_for("the refusal", || fixture.events("rejected") == 1);
    drop(core);
    let db = Connection::open(&fixture.db).unwrap();
    db.execute("UPDATE trigger_events SET updated_at = 0", []).unwrap();
    drop(db);
    let core = fixture.start();
    wait_for("the event to be removed", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events") == 0);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    fixture.drop_file("full.md", "No room yet.");
    wait_for("the registration", || fixture.events("registered") == 1);
    // Taken: saving again or restarting asks no more.
    fixture.drop_file("full.md", "No room yet.");
    std::thread::sleep(QUIET);
    drop(core);
    let db = Connection::open(&fixture.db).unwrap();
    db.execute("UPDATE trigger_events SET updated_at = 0", []).unwrap();
    drop(db);
    let _core = fixture.start();
    wait_for("the event to be removed", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events") == 0);
    fixture.drop_file("full.md", "No room yet.");
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 2);
}

/// Two files triggers on one folder would give a file one event id: neither is used.
#[test]
fn files_triggers_that_watch_the_same_folder_are_set_aside() {
    let fixture = Fixture::new("alias");
    let stub = Stub::new();
    let named = |id: &str, folder: &str| {
        let mut entry = files();
        entry["id"] = json!(id);
        entry["folder"] = json!(folder);
        entry["title"] = json!(id);
        entry
    };
    fixture.set_up(stub.address, json!([named("a", "Triggers/inbox"), named("b", "Triggers/Inbox")]));
    fixture.drop_file("one.md", "Do it.");
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert!(stub.requests().is_empty());
    let (_, list) = get(&core, "/triggers", TOKEN);
    let list: Value = serde_json::from_str(&list).unwrap();
    for (entry, id) in list["triggers"].as_array().unwrap().iter().zip(["a", "b"]) {
        assert_eq!(entry["id"], id);
        assert_eq!(entry["problem"], "another files trigger watches the same folder");
    }
    fixture.set_up(stub.address, json!([named("a", "Triggers/inbox")]));
    wait_for("the registration", || fixture.events("registered") == 1);
}

#[test]
fn a_folder_with_too_many_entries_is_listed_as_a_problem() {
    let fixture = Fixture::new("crowded");
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    for n in 0..1001 {
        fixture.drop_file(&format!("{n}.tmp"), "");
    }
    let core = fixture.start();
    let (_, list) = get(&core, "/triggers", TOKEN);
    let list: Value = serde_json::from_str(&list).unwrap();
    assert_eq!(list["triggers"][0]["problem"], "the folder holds too many files");
}

/// Writes `triggers.json` with another entry that cannot be used, whose "token" is then looked for.
fn also_look_for(data: &std::path::Path, secret: &str) {
    fs::write(data.join("triggers.json"), json!({ "triggers": [files(), { "id": "other", "token": secret }] }).to_string())
        .unwrap();
}

fn listed(core: &Core) -> Value {
    let (status, body) = get(core, "/triggers", TOKEN);
    assert_eq!(status, 200);
    serde_json::from_str(&body).unwrap()
}

fn post(core: &Core, path: &str, body: Value) -> (u16, String) {
    post_to(core.address, path, body)
}

fn post_to(address: SocketAddr, path: &str, body: Value) -> (u16, String) {
    let body = body.to_string();
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(
        stream,
        "POST {path} HTTP/1.0\r\nHost: x\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    let status = response.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, response.split_once("\r\n\r\n").unwrap().1.to_owned())
}

/// Makes the stored events look as a build that kept no token left them.
fn as_an_earlier_build_left_them(fixture: &Fixture) {
    let db = Connection::open(&fixture.db).unwrap();
    db.busy_timeout(TIMEOUT).unwrap();
    db.execute("UPDATE trigger_events SET token_hash = NULL, next_at = 0", []).unwrap();
}

fn with_token(token: &str) -> Value {
    let mut entry = files();
    entry["token"] = json!(token);
    entry
}

#[test]
fn an_unanswered_event_of_an_earlier_build_is_sent_under_no_token() {
    let fixture = Fixture::new("legacy-unknown");
    let stub = Stub::new();
    stub.reply(&[Reply::Drop]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "the work");
    wait_for("the unanswered request", || events_because(&fixture, "no_answer") == 1);
    drop(core);
    as_an_earlier_build_left_them(&fixture);

    fixture.set_up(stub.address, json!([with_token("wst_another-token")]));
    let core = fixture.start();
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    assert_eq!(events_because(&fixture, "sender_unknown"), 1);
    assert_eq!(listed(&core)["held"]["byReason"]["sender_unknown"], 1);
    // Not even under the token it may have been sent with: that cannot be told.
    fixture.set_up(stub.address, json!([files()]));
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn an_untried_event_of_an_earlier_build_is_sent_with_the_token_in_use() {
    let fixture = Fixture::new("legacy-untried");
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "the work");
    wait_for("the event to wait", || events_because(&fixture, "unreachable") == 1);
    drop(core);
    as_an_earlier_build_left_them(&fixture);

    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    wait_for("the registration", || fixture.events("registered") == 1);
    assert_eq!(stub.requests()[0].bearer, TRIGGER_TOKEN);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE token_hash IS NULL"), 0);
}

/// Two events wait; while the first is unanswered, `change` is applied to the data directory.
fn changed_while_the_first_is_in_flight(label: &str, change: fn(&std::path::Path, &str)) -> (Fixture, Stub, Core) {
    let fixture = Fixture::new(label);
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "words-of-a");
    fixture.drop_file("b.md", "words-of-b");
    wait_for("both events", || fixture.events("detected") == 2);
    drop(core);
    Connection::open(&fixture.db).unwrap().execute("UPDATE trigger_events SET next_at = 0", []).unwrap();

    let stub = Stub::new();
    let data = fixture.db.parent().unwrap().to_owned();
    *stub.meanwhile.lock().unwrap() = Some(Box::new(move |body: &Value| {
        let first = body["instructions"].as_str().unwrap();
        change(&data, if first.contains("words-of-a") { "words-of-b" } else { "words-of-a" });
    }));
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    (fixture, stub, core)
}

#[test]
fn a_credential_added_while_one_request_waits_stops_the_next() {
    let (fixture, stub, _core) = changed_while_the_first_is_in_flight("meanwhile-secret", also_look_for);
    wait_for("the second to be turned down", || events_because(&fixture, "holds_a_credential") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn a_token_changed_while_one_request_waits_holds_the_next() {
    let (fixture, stub, _core) = changed_while_the_first_is_in_flight("meanwhile-token", |data, _| {
        fs::write(data.join("triggers.json"), json!({ "triggers": [with_token("wst_another-token")] }).to_string()).unwrap();
    });
    wait_for("the second to be held", || events_because(&fixture, "token_changed") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
}

#[test]
fn held_events_are_counted_beyond_the_newest_stop_detection_and_can_be_given_up() {
    let fixture = Fixture::new("held");
    let entry = |token: &str| {
        let mut entry = with_token(token);
        entry["maxHeld"] = json!(2);
        entry
    };
    fixture.set_up(nobody(), json!([entry(TRIGGER_TOKEN)]));
    let core = fixture.start();
    for name in ["a.md", "b.md", "c.md"] {
        fixture.drop_file(name, name);
    }
    wait_for("the events", || fixture.events("detected") == 3);
    fixture.set_up(nobody(), json!([entry("wst_another-token")]));
    wait_for("the hold", || events_because(&fixture, "token_changed") == 3);
    fixture.drop_file("d.md", "more");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.events("detected"), 3);
    // Newer events push the held ones out of the list.
    Connection::open(&fixture.db)
        .unwrap()
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
             INSERT INTO trigger_events (trigger_id, event_id, subject, state, reason, detected_at, updated_at)
             SELECT 'drop', 'filler-' || i, 'filler', 'rejected', 'broken', 9999999999999, 9999999999999 FROM n",
        )
        .unwrap();
    let answer = listed(&core);
    assert!(answer["events"].as_array().unwrap().iter().all(|event| event["state"] == "rejected"));
    assert_eq!(answer["held"]["total"], 3);
    assert_eq!(answer["held"]["byReason"]["token_changed"], 3);
    assert_eq!(answer["held"]["byTrigger"]["drop"], 3);
    assert!(answer["held"]["oldestDetectedAt"].as_i64().is_some_and(|at| at > 0));
    assert!(answer["triggers"][0]["problem"].as_str().unwrap().starts_with("too many events are held"));
    // Also while the configuration cannot be read, and then nothing may be given up.
    fs::write(fixture.db.parent().unwrap().join("triggers.json"), "{ broken").unwrap();
    let answer = listed(&core);
    assert_eq!(answer["held"]["total"], 3);
    assert_eq!(answer["held"]["byReason"]["not_set_up"], 3);
    assert_eq!(post(&core, "/triggers/discard", json!({ "triggerId": "drop" })).0, 409);

    fixture.set_up(nobody(), json!([entry("wst_another-token")]));
    let (status, body) = post(&core, "/triggers/discard", json!({ "triggerId": "drop" }));
    assert_eq!((status, body.as_str()), (200, r#"{"discarded":3,"sending":0}"#));
    assert_eq!(events_because(&fixture, "discarded"), 3);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE reason = 'discarded' AND body IS NOT NULL"), 0);
    wait_for("detection to go on", || fixture.events("detected") == 1);
    // What only waits for the service is not held, and stays.
    assert_eq!(post(&core, "/triggers/discard", json!({ "triggerId": "drop" })).1, r#"{"discarded":0,"sending":0}"#);
}

#[test]
fn a_stored_name_that_has_become_a_credential_is_not_shown_or_kept() {
    let fixture = Fixture::new("late-name");
    let data = fixture.db.parent().unwrap().to_owned();
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("late-secret-name.md", "the work");
    wait_for("the event", || fixture.events("detected") == 1);
    fixture.set_up(nobody(), json!([with_token("wst_another-token")]));
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);

    also_look_for(&data, "late-secret");
    // In the answer at once, whether or not the stored names have been looked through yet.
    assert!(!get(&core, "/triggers", TOKEN).1.contains("late-secret"));
    let named = "SELECT (SELECT COUNT(*) FROM trigger_cursors WHERE name LIKE '%late-secret%')
                      + (SELECT COUNT(*) FROM trigger_events WHERE subject LIKE '%late-secret%')";
    wait_for("the stored names", || fixture.sql::<i64>(named) == 0);
    std::thread::sleep(QUIET);
    // Known by its other name, the unchanged file is no new event.
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 1);
    // Without the configuration, what is a credential cannot be told.
    fs::remove_file(data.join("triggers.json")).unwrap();
    assert!(listed(&core)["events"][0]["subject"].as_str().unwrap().starts_with("(withheld"));
}

/// Saves the file again as it is, with a later modification time, and waits until Core has seen it.
fn save_again(fixture: &Fixture, name: &str, seconds: u64) {
    let file = fixture.inbox.join(name);
    let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds);
    fs::File::options().write(true).open(file).unwrap().set_modified(at).unwrap();
    let query = format!("SELECT modified FROM trigger_cursors WHERE trigger_id = 'drop' ORDER BY modified = {} DESC", at
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos());
    wait_for("the save to be seen", || fixture.sql::<i64>(&query) as u128 == at.duration_since(UNIX_EPOCH).unwrap().as_nanos());
}

/// The token is changed and everything held is given up while a request is unanswered. `with_held`:
/// another event of the trigger is held already.
fn given_up_while_in_flight(label: &str, restart: bool, with_held: bool) {
    let fixture = Fixture::new(label);
    let data = fixture.db.parent().unwrap().to_owned();
    fixture.set_up(nobody(), json!([with_token("wst_earlier-token")]));
    let mut core = fixture.start();
    if with_held {
        fixture.drop_file("held.md", "waits for a person");
        wait_for("the older event", || fixture.events("detected") == 1);
    }
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    if with_held {
        wait_for("the hold", || events_because(&fixture, "token_changed") == 1);
    } else {
        // Looked through once, so that the file below is detected under this token.
        std::thread::sleep(Duration::from_secs(2));
    }
    let answered: Arc<Mutex<Vec<(u16, String)>>> = Arc::default();
    let (seen, address) = (answered.clone(), core.address);
    *stub.meanwhile.lock().unwrap() = Some(Box::new(move |_: &Value| {
        fs::write(data.join("triggers.json"), json!({ "triggers": [with_token("wst_another-token")] }).to_string()).unwrap();
        let ask = |body| post_to(address, "/triggers/discard", body);
        seen.lock().unwrap().push(ask(json!({ "triggerId": "drop" })));
    }));
    fixture.drop_file("fixed.md", "the work");
    wait_for("the late answer", || fixture.events("registered") == 1);
    let discarded = i64::from(with_held);
    assert_eq!(answered.lock().unwrap()[0], (200, format!(r#"{{"discarded":{discarded},"sending":1}}"#)));
    assert_eq!(events_because(&fixture, "discarded"), discarded);
    let refused = "SELECT refused FROM trigger_cursors WHERE name = 'fixed.md'";
    assert_eq!(fixture.sql::<i64>(refused), 0);

    fixture.set_up(stub.address, json!([files()]));
    if restart {
        drop(core);
        core = fixture.start();
    }
    save_again(&fixture, "fixed.md", 5);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    drop(core);
}

#[test]
fn giving_up_leaves_the_request_on_its_way() {
    given_up_while_in_flight("inflight", false, false);
}

#[test]
fn giving_up_leaves_the_request_on_its_way_also_across_a_restart_beside_a_held_one() {
    given_up_while_in_flight("inflight-restart", true, true);
}

#[test]
fn a_name_hidden_once_stays_the_same_file_when_no_longer_looked_for() {
    let fixture = Fixture::new("hidden-again");
    let data = fixture.db.parent().unwrap().to_owned();
    let stub = Stub::new();
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    fixture.drop_file("was-secret-kept.md", "the work");
    fixture.drop_file("was-secret-gone.md", "other work");
    wait_for("both", || fixture.events("registered") == 2);
    save_again(&fixture, "was-secret-kept.md", 1);
    // One of them is away while its name is hidden.
    let away = fixture.root.join("away.md");
    fs::rename(fixture.inbox.join("was-secret-gone.md"), &away).unwrap();
    wait_for("its absence", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_gone") == 1);

    also_look_for(&data, "was-secret");
    let written = "SELECT (SELECT COUNT(*) FROM trigger_cursors WHERE name LIKE '%was-secret%')
                        + (SELECT COUNT(*) FROM trigger_gone WHERE name LIKE '%was-secret%')";
    wait_for("the names to be hidden", || fixture.sql::<i64>(written) == 0);
    fixture.set_up(stub.address, json!([files()]));
    std::thread::sleep(QUIET);
    fs::rename(&away, fixture.inbox.join("was-secret-gone.md")).unwrap();
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 2);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 2);
    assert_eq!(fixture.sql::<i64>(written), 0);

    // Changed, it is asked as any file, and still not written back by name.
    fixture.drop_file("was-secret-kept.md", "new work");
    wait_for("the new content", || fixture.events("registered") == 3);
    assert_eq!(fixture.sql::<i64>(written), 0);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE subject LIKE '%was-secret%'"), 0);
}

#[test]
fn a_trigger_id_that_holds_a_credential_is_hidden_and_still_counted() {
    let fixture = Fixture::new("held-ids");
    let data = fixture.db.parent().unwrap().to_owned();
    fs::create_dir_all(fixture.inbox.with_file_name("second")).unwrap();
    let entries = |token: &str| {
        let mut one = with_token(token);
        one["id"] = json!("zzmarker-one");
        let mut two = with_token(token);
        two["id"] = json!("yymarker-two");
        two["folder"] = json!("Triggers/second");
        vec![one, two]
    };
    fixture.set_up(nobody(), json!(entries(TRIGGER_TOKEN)));
    let core = fixture.start();
    fixture.drop_file("a.md", "one");
    fs::write(fixture.inbox.with_file_name("second").join("b.md"), "two").unwrap();
    wait_for("both", || fixture.events("detected") == 2);
    let mut all = entries("wst_another-token");
    all.push(json!({ "id": "x", "token": "zzmarker" }));
    all.push(json!({ "id": "y", "token": "yymarker" }));
    fs::write(data.join("triggers.json"), json!({ "triggers": all }).to_string()).unwrap();
    wait_for("the holds", || events_because(&fixture, "token_changed") == 2);
    let (_, body) = get(&core, "/triggers", TOKEN);
    assert!(!body.contains("zzmarker") && !body.contains("yymarker"), "{body}");
    let held = &serde_json::from_str::<Value>(&body).unwrap()["held"];
    assert_eq!(held["total"], 2);
    let counts = held["byTrigger"].as_object().unwrap();
    assert_eq!((counts.len(), counts.values().filter_map(Value::as_i64).sum::<i64>()), (2, 2));
}

#[test]
fn nothing_is_given_up_without_the_file_or_when_the_count_is_another() {
    let fixture = Fixture::new("discard-guard");
    let file = fixture.db.parent().unwrap().join("triggers.json");
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "the work");
    wait_for("the event to wait", || events_because(&fixture, "unreachable") == 1);
    let ask = |extra: Value| {
        let mut body = json!({ "triggerId": "drop" });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        post(&core, "/triggers/discard", body)
    };
    fs::remove_file(&file).unwrap();
    assert_eq!(ask(json!({})).0, 409);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE body IS NOT NULL"), 1);
    // A file that can be read and no longer names the trigger is another matter.
    fs::write(&file, r#"{"triggers":[]}"#).unwrap();
    let (status, body) = ask(json!({ "dryRun": true }));
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((status, body["count"].as_i64(), body["eventIds"].as_array().map(Vec::len)), (200, Some(1), Some(1)));
    assert!(body["checkedAt"].as_i64().is_some_and(|at| at > 0));
    assert_eq!(ask(json!({ "expectedCount": 2 })).0, 409);
    assert_eq!(fixture.events("detected"), 1);
    assert_eq!(ask(json!({ "expectedCount": 1 })), (200, r#"{"discarded":1,"sending":0}"#.to_owned()));
}

/// The Tasks a service would have made: it tells a request apart by its sender and event id.
fn tasks_of(stub: &Stub) -> usize {
    let keys: std::collections::HashSet<(String, String)> = stub
        .requests()
        .iter()
        .map(|r| (r.bearer.clone(), r.body["eventId"].as_str().unwrap().to_owned()))
        .collect();
    keys.len()
}

fn discard(core: &Core, extra: Value) -> (u16, Value) {
    let mut body = json!({ "triggerId": "drop" });
    body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    let (status, body) = post(core, "/triggers/discard", body);
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

/// The request arrives and its answer is lost; the token is changed and the held event given up.
fn given_up_with_no_answer(label: &str, stub: &Stub) -> (Fixture, Core) {
    let fixture = Fixture::new(label);
    stub.reply(&[Reply::Drop]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the lost answer", || events_because(&fixture, "no_answer") == 1);
    fixture.set_up(stub.address, json!([with_token("wst_another-token")]));
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);

    let (status, body) = discard(&core, json!({ "dryRun": true }));
    assert_eq!((status, body["count"].as_i64(), body["resultUnknown"]["count"].as_i64()), (200, Some(1), Some(1)));
    assert_eq!(body["resultUnknown"]["eventIds"], body["eventIds"]);
    let (status, body) = discard(&core, json!({ "expectedCount": 1 }));
    assert_eq!((status, body["reason"].as_str()), (409, Some("result_unknown")));
    assert_eq!(fixture.events("detected"), 1);
    let (status, body) = discard(&core, json!({ "acceptUnknownResult": true }));
    assert_eq!((status, body["discarded"].as_i64()), (200, Some(1)));
    assert_eq!(events_because(&fixture, "discarded_unknown"), 1);
    assert_eq!(fixture.sql::<i64>("SELECT refused FROM trigger_cursors"), 0);
    (fixture, core)
}

fn asked_again_as_the_same_event(label: &str, restart: bool) {
    let stub = Stub::new();
    let (fixture, mut core) = given_up_with_no_answer(label, &stub);
    fixture.set_up(stub.address, json!([files()]));
    if restart {
        drop(core);
        core = fixture.start();
    }
    std::thread::sleep(QUIET);
    // Nothing by itself.
    assert_eq!(stub.requests().len(), 1);
    save_again(&fixture, "fixed.md", 5);
    wait_for("the registration", || fixture.events("registered") == 1);
    assert_eq!((stub.requests().len(), tasks_of(&stub)), (2, 1));
    assert_eq!(stub.requests()[0].body, stub.requests()[1].body);
    // Answered, it is an ordinary file again.
    save_again(&fixture, "fixed.md", 9);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 2);
    drop(core);
}

#[test]
fn a_file_given_up_with_no_answer_sends_the_same_event_when_saved_again() {
    asked_again_as_the_same_event("unknown", false);
}

#[test]
fn a_file_given_up_with_no_answer_sends_the_same_event_also_after_a_restart() {
    asked_again_as_the_same_event("unknown-restart", true);
}

#[test]
fn an_event_given_up_with_no_answer_is_not_sent_under_another_token() {
    let stub = Stub::new();
    let (fixture, core) = given_up_with_no_answer("unknown-other", &stub);
    drop(core);
    // Also once the event itself is removed.
    Connection::open(&fixture.db).unwrap().execute("DELETE FROM trigger_events", []).unwrap();
    let _core = fixture.start();
    save_again(&fixture, "fixed.md", 5);
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    fixture.set_up(stub.address, json!([files()]));
    wait_for("the registration", || fixture.events("registered") == 1);
    assert_eq!((stub.requests().len(), tasks_of(&stub)), (2, 1));
}

#[test]
fn a_file_given_up_unsent_is_a_new_request_when_saved_again() {
    let fixture = Fixture::new("unsent");
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the event to wait", || events_because(&fixture, "unreachable") == 1);
    let stub = Stub::new();
    fixture.set_up(nobody(), json!([with_token("wst_another-token")]));
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);
    assert_eq!(discard(&core, json!({})).1["discarded"], 1);
    fixture.set_up(stub.address, json!([with_token("wst_another-token")]));
    save_again(&fixture, "fixed.md", 5);
    wait_for("the registration", || fixture.events("registered") == 1);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(DISTINCT event_id) FROM trigger_events"), 2);
}

#[test]
fn a_request_cut_off_by_a_stop_is_not_taken_for_unsent() {
    let fixture = Fixture::new("cut-off");
    let stub = Stub::new();
    let arrived: Arc<Mutex<bool>> = Arc::default();
    let seen = arrived.clone();
    *stub.meanwhile.lock().unwrap() = Some(Box::new(move |_: &Value| {
        *seen.lock().unwrap() = true;
        std::thread::sleep(Duration::from_secs(3));
    }));
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the request", || *arrived.lock().unwrap());
    drop(core);
    assert_eq!(fixture.sql::<i64>("SELECT failures FROM trigger_events"), 0);

    fixture.set_up(stub.address, json!([with_token("wst_another-token")]));
    let core = fixture.start();
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);
    let (status, body) = discard(&core, json!({}));
    assert_eq!((status, body["reason"].as_str()), (409, Some("result_unknown")));
}

#[test]
fn an_event_that_failed_is_sent_as_itself_when_saved_again() {
    let fixture = Fixture::new("failed-again");
    let stub = Stub::new();
    stub.reply(&[Reply::Status(500, "internal")]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the unusable answer", || events_because(&fixture, "http_500:internal") == 1);
    drop(core);
    Connection::open(&fixture.db).unwrap().execute("UPDATE trigger_events SET failures = 99, next_at = 0", []).unwrap();
    stub.reply(&[Reply::Status(500, "internal")]);
    let _core = fixture.start();
    wait_for("the failure", || fixture.events("failed") == 1);
    save_again(&fixture, "fixed.md", 5);
    wait_for("the registration", || fixture.events("registered") == 1);
    assert_eq!((stub.requests().len(), tasks_of(&stub)), (3, 1));
}

fn event_ids(stub: &Stub, bearer: &str) -> Vec<String> {
    let requests = stub.requests();
    requests.iter().filter(|r| r.bearer == bearer).map(|r| r.body["eventId"].as_str().unwrap().to_owned()).collect()
}

fn with(mut entry: Value, field: &str, value: Value) -> Value {
    entry[field] = value;
    entry
}

/// A file whose request the service had no room for.
fn waiting_for_room(label: &str, reply: Reply, entry: Value) -> (Fixture, Stub, Core) {
    let fixture = Fixture::new(label);
    let stub = Stub::new();
    stub.reply(&[reply]);
    fixture.set_up(stub.address, json!([entry]));
    let core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the answer", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 1);
    (fixture, stub, core)
}

/// Sent twice, as the same event, and registered once.
fn taken_once(fixture: &Fixture, stub: &Stub) {
    wait_for("the registration", || fixture.events("registered") == 1);
    let sent = event_ids(stub, TRIGGER_TOKEN);
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    assert_eq!(stub.requests()[0].body, stub.requests()[1].body);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0 OR body IS NOT NULL"), 0);
}

#[test]
fn an_event_there_is_no_room_for_waits_and_is_sent_again_as_itself() {
    let (fixture, stub, core) = waiting_for_room("full", Reply::Full(4), files());
    let answer = listed(&core);
    assert_eq!(answer["events"][0]["state"], "waiting_capacity");
    assert_eq!(answer["events"][0]["reason"], "http_429:trigger_open_limit");
    let waiting = &answer["waitingCapacity"];
    assert_eq!((waiting["total"].as_i64(), waiting["byTrigger"]["drop"].as_i64()), (Some(1), Some(1)));
    assert!(waiting["oldestDetectedAt"].as_i64().unwrap() > 0);
    // Not sooner than it was asked to.
    let next = waiting["nextRetryAt"].as_i64().unwrap() - fixture.sql::<i64>("SELECT updated_at FROM trigger_events");
    assert!((3_900..=4_000).contains(&next), "{next}");
    assert_eq!(answer["held"]["total"], 0);
    taken_once(&fixture, &stub);
    assert_eq!(listed(&core)["waitingCapacity"]["total"], 0);
}

#[test]
fn a_429_of_a_service_that_does_not_say_is_waited_out_too() {
    let entry = with(files(), "maxRetrySeconds", json!(2));
    let (fixture, stub, _core) = waiting_for_room("full-old", Reply::Status(429, "trigger_open_limit"), entry);
    taken_once(&fixture, &stub);
}

#[test]
fn an_event_waiting_for_room_is_still_there_after_a_restart() {
    let (fixture, stub, core) = waiting_for_room("full-restart", Reply::Full(3), files());
    drop(core);
    let core = fixture.start();
    assert_eq!(listed(&core)["waitingCapacity"]["total"], 1);
    taken_once(&fixture, &stub);
}

#[test]
fn a_429_that_says_waiting_will_not_help_is_a_refusal() {
    let fixture = Fixture::new("budget");
    let stub = Stub::new();
    stub.reply(&[Reply::Budget]);
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    fixture.drop_file("fixed.md", "fixed");
    wait_for("the refusal", || events_because(&fixture, "http_429:trigger_budget_limit") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    assert_eq!(fixture.events("rejected"), 1);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE body IS NOT NULL OR waiting > 0"), 0);
}

#[test]
fn a_full_trigger_is_probed_with_one_event_and_holds_up_no_other_trigger() {
    let fixture = Fixture::new("full-probe");
    let stub = Stub::new();
    *stub.full.lock().unwrap() = Some(TRIGGER_TOKEN.to_owned());
    fs::create_dir_all(fixture.inbox.with_file_name("second")).unwrap();
    let mut other = with_token("wst_another-token");
    other["id"] = json!("second");
    other["folder"] = json!("Triggers/second");
    for name in ["a.md", "b.md", "c.md"] {
        fixture.drop_file(name, name);
    }
    fixture.set_up(stub.address, json!([files(), other]));
    let core = fixture.start();
    wait_for("some probes", || event_ids(&stub, TRIGGER_TOKEN).len() >= 3);
    fs::write(fixture.inbox.with_file_name("second").join("d.md"), "d").unwrap();
    wait_for("the other trigger", || fixture.events("registered") == 1);
    let probes = event_ids(&stub, TRIGGER_TOKEN);
    assert!(probes.iter().all(|id| *id == probes[0]), "{probes:?}");
    assert_eq!(listed(&core)["waitingCapacity"]["byTrigger"]["drop"], 3);

    *stub.full.lock().unwrap() = None;
    wait_for("all of them", || fixture.events("registered") == 4);
    // Each got through once; only the probe was asked more than that.
    let sent = event_ids(&stub, TRIGGER_TOKEN);
    for id in sent.iter().filter(|id| **id != probes[0]) {
        assert_eq!(sent.iter().filter(|other| *other == id).count(), 1, "{sent:?}");
    }
    assert_eq!(sent.iter().collect::<std::collections::HashSet<_>>().len(), 3);
}

#[test]
fn a_trigger_with_max_waiting_events_detects_nothing_new_until_there_is_room() {
    let fixture = Fixture::new("full-bounded");
    let stub = Stub::new();
    *stub.full.lock().unwrap() = Some(TRIGGER_TOKEN.to_owned());
    fixture.set_up(stub.address, json!([with(files(), "maxWaiting", json!(2))]));
    let core = fixture.start();
    fixture.drop_file("a.md", "a");
    fixture.drop_file("b.md", "b");
    wait_for("both waiting", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 2);
    fixture.drop_file("c.md", "c");
    std::thread::sleep(QUIET);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 2);
    assert!(listed(&core)["triggers"][0]["problem"].as_str().unwrap().starts_with("too many events wait for room"));
    *stub.full.lock().unwrap() = None;
    wait_for("all of them", || fixture.events("registered") == 3);
    assert!(listed(&core)["triggers"][0]["problem"].is_null());
}

#[test]
fn a_max_waiting_of_nothing_is_refused() {
    let fixture = Fixture::new("full-none");
    fixture.set_up(nobody(), json!([with(files(), "maxWaiting", json!(0))]));
    let core = fixture.start();
    assert_eq!(listed(&core)["triggers"][0]["problem"], "maxWaiting");
}

#[test]
fn an_interval_adds_nothing_while_there_is_no_room() {
    let fixture = Fixture::new("full-interval");
    let stub = Stub::new();
    *stub.full.lock().unwrap() = Some(TRIGGER_TOKEN.to_owned());
    fixture.set_up(
        stub.address,
        json!([{ "id": "tick", "kind": "interval", "intervalSeconds": 1, "token": TRIGGER_TOKEN, "taskFolder": "work",
                 "title": "Tick", "instructions": "Look." }]),
    );
    let _core = fixture.start();
    wait_for("some probes", || stub.requests().len() >= 3);
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events"), 1);
    *stub.full.lock().unwrap() = None;
    wait_for("the waiting one and a later slot", || fixture.events("registered") >= 2);
}

#[test]
fn a_change_of_token_holds_an_event_that_waited_for_room() {
    let (fixture, stub, core) = waiting_for_room("full-token", Reply::Full(2), files());
    fixture.set_up(stub.address, json!([with_token("wst_another-token")]));
    wait_for("the hold", || events_because(&fixture, "token_changed") == 1);
    std::thread::sleep(QUIET);
    assert_eq!(stub.requests().len(), 1);
    let answer = listed(&core);
    assert_eq!((answer["held"]["total"].as_i64(), answer["waitingCapacity"]["total"].as_i64()), (Some(1), Some(0)));
    assert_eq!(answer["events"][0]["state"], "detected");
    fixture.set_up(stub.address, json!([files()]));
    taken_once(&fixture, &stub);
}

#[test]
fn an_event_waiting_for_room_can_be_given_up_when_asked_for_and_then_asked_anew() {
    let (fixture, stub, core) = waiting_for_room("full-discard", Reply::Full(30), files());
    assert_eq!(discard(&core, json!({})).1["discarded"], 0);
    // Turned down for want of room, it is known not to have arrived.
    let (status, body) = discard(&core, json!({ "waitingCapacity": true }));
    assert_eq!((status, body["discarded"].as_i64()), (200, Some(1)));
    save_again(&fixture, "fixed.md", 5);
    wait_for("the registration", || fixture.events("registered") == 1);
    let sent = event_ids(&stub, TRIGGER_TOKEN);
    assert_ne!(sent[0], sent[1]);
}

#[test]
fn an_event_waiting_for_room_is_looked_through_again_before_it_is_sent() {
    let (fixture, stub, _core) = waiting_for_room("full-secret", Reply::Full(3), files());
    also_look_for(fixture.db.parent().unwrap(), "fixed");
    wait_for("the refusal", || events_because(&fixture, "holds_a_credential") == 1);
    assert_eq!(stub.requests().len(), 1);
}

/// Seconds between the first and the second request for the file of this title.
fn gap(stub: &Stub, title: &str) -> f64 {
    let at: Vec<Instant> = stub.requests().iter().filter(|r| r.body["title"] == title).map(|r| r.at).collect();
    at[1].duration_since(at[0]).as_secs_f64()
}

/// `a` was never sent and `b` arrived without its answer; `b` is due first and takes the one place.
fn one_place_taken_by_an_event_with_no_answer(label: &str, restart: bool) {
    let fixture = Fixture::new(label);
    fixture.set_up(nobody(), json!([files()]));
    let mut core = fixture.start();
    fixture.drop_file("a.md", "a");
    fixture.drop_file("b.md", "b");
    wait_for("both", || fixture.events("detected") == 2);
    drop(core);
    let db = Connection::open(&fixture.db).unwrap();
    let later = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64 + 3_000;
    db.execute("UPDATE trigger_events SET next_at = CASE subject WHEN 'Triggers/inbox/a.md' THEN ?1 ELSE 0 END", [later]).unwrap();
    drop(db);

    let stub = Stub::new();
    stub.reply(&[Reply::Drop]);
    *stub.room.lock().unwrap() = Some((1, 30));
    fixture.set_up(stub.address, json!([files()]));
    core = fixture.start();
    wait_for("no room for the other", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 1);
    if restart {
        drop(core);
        core = fixture.start();
    }
    // Asked while the trigger is full, the service answers with the Task it has.
    wait_for("the unanswered one", || fixture.events("registered") == 1);
    assert_eq!(fixture.sql::<String>("SELECT subject FROM trigger_events WHERE state = 'registered'"), "Triggers/inbox/b.md");
    let titles: Vec<String> = stub.requests().iter().map(|r| r.body["title"].as_str().unwrap().to_owned()).collect();
    assert_eq!(titles, ["b", "a", "b"]);
    let answer = listed(&core);
    let states: Vec<(&str, &str)> = answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["subject"].as_str().unwrap(), e["state"].as_str().unwrap()))
        .collect();
    assert!(states.contains(&("Triggers/inbox/a.md", "waiting_capacity")), "{states:?}");
    assert!(states.contains(&("Triggers/inbox/b.md", "registered")), "{states:?}");
    assert_eq!(answer["waitingCapacity"]["total"], 1);
}

#[test]
fn a_full_trigger_still_asks_after_an_event_that_may_have_arrived() {
    one_place_taken_by_an_event_with_no_answer("full-unknown", false);
}

#[test]
fn a_full_trigger_still_asks_after_an_event_that_may_have_arrived_also_after_a_restart() {
    one_place_taken_by_an_event_with_no_answer("full-unknown-restart", true);
}

#[test]
fn an_older_event_that_comes_back_does_not_shorten_what_the_service_asked_of_another() {
    let stub = Stub::new();
    let (fixture, core) = given_up_with_no_answer("full-come-back", &stub);
    fixture.set_up(stub.address, json!([files()]));
    *stub.room.lock().unwrap() = Some((1, 8));
    fixture.drop_file("y.md", "y");
    wait_for("no room", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 1);
    save_again(&fixture, "fixed.md", 5);
    wait_for("the older one", || fixture.events("registered") == 1);
    *stub.room.lock().unwrap() = None;
    wait_for("the newer one", || fixture.events("registered") == 2);
    assert!(gap(&stub, "y") >= 7.9, "{}", gap(&stub, "y"));
    drop(core);
}

/// `a` is turned down for want of room, `b` waits behind it, and the next try of `a` decides nothing.
fn two_waiting_then(label: &str, reply: Reply) -> (Fixture, Stub, Core) {
    let fixture = Fixture::new(label);
    let stub = Stub::new();
    stub.reply(&[Reply::Full(4), reply]);
    fixture.set_up(stub.address, json!([files()]));
    let core = fixture.start();
    fixture.drop_file("a.md", "a");
    wait_for("no room", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 1);
    fixture.drop_file("b.md", "b");
    wait_for("both waiting", || fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0") == 2);
    (fixture, stub, core)
}

fn titles(stub: &Stub) -> Vec<String> {
    stub.requests().iter().map(|r| r.body["title"].as_str().unwrap().to_owned()).collect()
}

fn the_batch_waits_over_an_undecided_answer(label: &str, reply: Reply, restart: bool) {
    let (fixture, stub, mut core) = two_waiting_then(label, reply);
    wait_for("the undecided answer", || {
        fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE failures = 1") == 1
    });
    if restart {
        drop(core);
        core = fixture.start();
    }
    assert_eq!(listed(&core)["waitingCapacity"]["total"], 2);
    wait_for("both registered", || fixture.events("registered") == 2);
    assert_eq!(titles(&stub), ["a", "a", "a", "b"]);
    let at: Vec<Instant> = stub.requests().iter().map(|r| r.at).collect();
    let after = at[2].duration_since(at[1]).as_secs_f64();
    assert!(after >= 3.9, "{after}");
    assert_eq!(listed(&core)["waitingCapacity"]["total"], 0);
}

#[test]
fn a_503_after_no_room_does_not_release_those_waiting() {
    the_batch_waits_over_an_undecided_answer("full-503", Reply::Status(503, "unavailable"), false);
}

#[test]
fn no_answer_after_no_room_does_not_release_those_waiting_also_after_a_restart() {
    the_batch_waits_over_an_undecided_answer("full-silent", Reply::Drop, true);
}

#[test]
fn the_next_one_keeps_the_interval_when_the_one_tried_is_given_up() {
    let (fixture, stub, core) = two_waiting_then("full-given-up", Reply::Task);
    drop(core);
    let db = Connection::open(&fixture.db).unwrap();
    db.execute("UPDATE trigger_events SET failures = 99, next_at = 0, not_before = 0 WHERE subject LIKE '%a.md'", [])
        .unwrap();
    drop(db);
    stub.replies.lock().unwrap().clear();
    stub.reply(&[Reply::Status(503, "unavailable")]);
    let _core = fixture.start();
    wait_for("the one given up", || fixture.events("failed") == 1);
    wait_for("the next one", || fixture.events("registered") == 1);
    assert_eq!(titles(&stub), ["a", "a", "b"]);
    let at: Vec<Instant> = stub.requests().iter().map(|r| r.at).collect();
    let after = at[2].duration_since(at[1]).as_secs_f64();
    assert!(after >= 3.9, "{after}");
}

#[test]
fn a_service_not_reached_after_no_room_does_not_shorten_the_interval_also_after_a_restart() {
    let (fixture, stub, core) = two_waiting_then("full-unreached", Reply::Task);
    drop(core);
    stub.replies.lock().unwrap().clear();
    // The one tried was asked to wait 8 s; its next try finds no service.
    let db = Connection::open(&fixture.db).unwrap();
    db.execute("UPDATE trigger_events SET capacity_wait = 8, next_at = 0, not_before = 0 WHERE subject LIKE '%a.md'", [])
        .unwrap();
    drop(db);
    fixture.set_up(nobody(), json!([files()]));
    let core = fixture.start();
    wait_for("not reached", || events_because(&fixture, "unreachable") == 1);
    let failed = Instant::now();
    drop(core);
    let next: i64 = fixture.sql("SELECT next_at - updated_at FROM trigger_events WHERE reason = 'unreachable'");
    assert!((7_900..=8_000).contains(&next), "{next}");
    assert_eq!(fixture.sql::<i64>("SELECT COUNT(*) FROM trigger_events WHERE waiting > 0"), 2);
    fixture.set_up(stub.address, json!([files()]));
    let _core = fixture.start();
    wait_for("both registered", || fixture.events("registered") == 2);
    assert_eq!(titles(&stub), ["a", "a", "b"]);
    let after = stub.requests()[1].at.duration_since(failed).as_secs_f64();
    assert!(after >= 7.5, "{after}");
}
