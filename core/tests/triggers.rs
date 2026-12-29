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
        let mut command = Command::new(env!("CARGO_BIN_EXE_grimoire-core"));
        command
            .arg("127.0.0.1:0")
            .env("LOCALAPPDATA", &self.root)
            .env("GRIMOIRE_CORE_TOKEN", TOKEN)
            .env("GRIMOIRE_CORE_DB_PATH", &self.db)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        for name in [
            "GRIMOIRE_CORE_A2A", "GRIMOIRE_CORE_A2A_LISTEN", "GRIMOIRE_CORE_VAULT_ROOT", "GRIMOIRE_CORE_WORK_DIR",
            "GRIMOIRE_CORE_OPERATIONAL_VAULT", "GRIMOIRE_CORE_WORDSTATION_URL", "GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE",
            "GRIMOIRE_CORE_TOOLS_NODE", "GRIMOIRE_CORE_TOOLS_SCRIPT", "GRIMOIRE_CORE_TOOLS_CONNECTION_FILE",
        ] {
            command.env_remove(name);
        }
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
}

/// How the stub answers the next request.
#[derive(Clone, Copy)]
enum Reply {
    Task,
    /// Read, then closed without an answer.
    Drop,
    Status(u16, &'static str),
}

/// A Task service's trigger route: the same key is the same Task.
struct Stub {
    address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    replies: Arc<Mutex<Vec<Reply>>>,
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
        let (seen, planned) = (received.clone(), replies.clone());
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
                seen.lock().unwrap().push(Received { path, bearer, body });
                let reply = {
                    let mut planned = planned.lock().unwrap();
                    if planned.is_empty() { Reply::Task } else { planned.remove(0) }
                };
                // A dropped answer comes after the Task is made: the hard case.
                let duplicate = keys.contains(&key);
                if !duplicate && !matches!(reply, Reply::Status(..)) {
                    keys.push(key.clone());
                }
                let (status, answer) = match reply {
                    Reply::Drop => continue,
                    Reply::Task => {
                        let index = keys.iter().position(|k| *k == key).unwrap();
                        (200, json!({ "taskId": format!("task-{index}"), "duplicate": duplicate, "state": "queued" }))
                    }
                    Reply::Status(status, code) => (status, json!({ "error": { "code": code, "message": "no" } })),
                };
                let answer = answer.to_string();
                let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{answer}", answer.len());
            }
        });
        Self { address, received, replies }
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
        Reply::Status(429, "trigger_open_limit"),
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
        "http_429:trigger_open_limit http_409:idempotency_conflict http_403:folder_not_allowed http_401:unauthorized",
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
