//! `ask_human` for runs Core owns: the grimoire tool script asks here with a key
//! of its thread, and Core registers with wordstation, which runs apart from
//! Obsidian. See `core/docs/inbox-mailbox.md`.

use crate::{AppState, events::DurableEvent, provider::McpServer, runs::Runs};
use crate::a2a_serve::secretary::cleanup as secretary;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use reqwest::Url;
use reqwest::blocking::Client;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::env;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A refused loopback connection takes about two seconds on Windows.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Another computer: name resolution and a TLS handshake over a VPN or the internet.
const REMOTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// A longer answer is cut off and reads as none, so it holds a full page of the longest items.
const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// The wordstation server, and the file holding Core's own token for it.
#[derive(Clone)]
struct Server {
    endpoint: Endpoint,
    token_file: PathBuf,
}

/// The token file as Core writes it. The server a token was made for is in the same file, so the
/// two are replaced together and a crash cannot leave one server's token under another's name.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredToken {
    endpoint: String,
    token: String,
}

fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 512 && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn store_token(file: &std::path::Path, stored: &StoredToken) -> io::Result<()> {
    let temporary = file.with_extension(format!("{}.tmp", random_hex(4)?));
    // Pretty, because a Core from before this format reads a line break as no token at all.
    let written = serde_json::to_string_pretty(stored).map_err(io::Error::other).and_then(|text| {
        let mut out = std::fs::File::create(&temporary)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()
    }).and_then(|()| std::fs::rename(&temporary, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

const WORDSTATION_ADDRESS: &str = "wordstation_address";

/// Where wordstation answers: this machine in plain HTTP, or any host over HTTPS.
#[derive(Clone, PartialEq, Eq)]
enum Endpoint {
    Local(SocketAddr),
    Remote(Url),
}

impl Endpoint {
    fn parse(url: &str) -> Option<Self> {
        if let Some(address) = parse_address(url) {
            return Some(Self::Local(address));
        }
        let url = Url::parse(url).ok()?;
        let plain = url.username().is_empty() && url.password().is_none()
            && url.query().is_none() && url.fragment().is_none();
        (url.scheme() == "https" && url.has_host() && plain).then_some(Self::Remote(url))
    }
}

impl std::fmt::Display for Endpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(address) => write!(formatter, "http://{address}"),
            Self::Remote(url) => formatter.write_str(url.as_str().trim_end_matches('/')),
        }
    }
}

/// Built at the first remote request and kept: loading the system's certificates is slow.
fn remote_client() -> io::Result<&'static Client> {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(REMOTE_CONNECT_TIMEOUT)
        .timeout(IO_TIMEOUT)
        // A redirect would take the token somewhere the person did not choose.
        .redirect(reqwest::redirect::Policy::none())
        // The plugin's own connection uses no proxy either.
        .no_proxy()
        .user_agent("grimoire-core")
        .build()
        .map_err(io::Error::other)?;
    Ok(CLIENT.get_or_init(|| client))
}

/// `http://127.0.0.1:<port>` and nothing else: plain HTTP stays on this machine.
pub(crate) fn parse_address(url: &str) -> Option<SocketAddr> {
    url.strip_prefix("http://")
        .and_then(|host| host.trim_end_matches('/').parse::<SocketAddr>().ok())
        .filter(|address| address.ip().is_loopback())
}

/// How a run Core owns starts the `grimoire` tool server.
struct Script {
    node: String,
    script: String,
    connection_file: String,
}

impl Script {
    fn server(&self, key: String) -> McpServer {
        McpServer {
            name: "grimoire".to_owned(),
            command: self.node.clone(),
            args: vec![self.script.clone(), self.connection_file.clone(), key],
            env: Default::default(),
            transport: None,
            url: None,
            headers: Default::default(),
        }
    }

    fn from_env() -> Result<Option<Self>, &'static str> {
        const INVALID: &str = "Set GRIMOIRE_CORE_TOOLS_NODE, GRIMOIRE_CORE_TOOLS_SCRIPT and \
            GRIMOIRE_CORE_TOOLS_CONNECTION_FILE to absolute paths, or none of them.";
        let paths = [
            "GRIMOIRE_CORE_TOOLS_NODE",
            "GRIMOIRE_CORE_TOOLS_SCRIPT",
            "GRIMOIRE_CORE_TOOLS_CONNECTION_FILE",
        ]
        .map(env::var_os);
        match paths {
            [None, None, None] => Ok(None),
            [Some(node), Some(script), Some(connection_file)] => {
                let absolute = |path: std::ffi::OsString| {
                    path.into_string().ok()
                        .filter(|path| std::path::Path::new(path).is_absolute())
                        .ok_or(INVALID)
                };
                Ok(Some(Self {
                    node: absolute(node)?,
                    script: absolute(script)?,
                    connection_file: absolute(connection_file)?,
                }))
            }
            _ => Err(INVALID),
        }
    }
}

/// What Core's wordstation token must allow: registering and withdrawing items, and reading
/// answers to tasks and reporting them delivered.
const CORE_SCOPES: [&str; 5] =
    ["items:register", "items:read", "items:write", "deliveries:read", "deliveries:ack"];

/// How the last conversation with wordstation went, so a person can be told
/// why items wait instead of finding them still waiting.
#[derive(Clone, Copy)]
struct Attempt {
    outcome: &'static str,
    at: i64,
}

pub(crate) struct InboxTools {
    /// Starts as the environment says and follows the address the plugin sets.
    server: Mutex<Option<Server>>,
    last: Mutex<Option<Attempt>>,
    script: Option<Script>,
    /// What the tool server on disk offered when last asked, by when it was last written.
    offers: Mutex<Option<(std::time::SystemTime, ToolServer)>>,
    /// Held while the server is spoken to, so a retry and a withdrawal of the
    /// same item cannot cross.
    sending: Mutex<()>,
}

enum Sent {
    /// The server has it: its answer.
    Done(Value),
    /// Worth asking again: unreachable, busy, or a token to be put right.
    Later,
    /// The server will never take it. Carries its reason and code.
    Refused(String, String),
}

/// Whether the tool server Core hands to its runs offers every task tool this Core has.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolServer {
    /// `ok`, `outdated`, or `none` where Core was given no tool server.
    pub state: &'static str,
    pub missing: Vec<&'static str>,
}

/// The names `script` says it offers. A tool server from before it could say answers nothing.
fn offered_by(node: &str, script: &str) -> Vec<String> {
    let mut command = std::process::Command::new(node);
    command
        .args([script, "--capabilities"])
        .env_remove("GRIMOIRE_CORE_TOKEN")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let Ok(mut child) = command.spawn() else { return Vec::new() };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while matches!(child.try_wait(), Ok(None)) {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    // A short line: it cannot fill the pipe before the process ends.
    let Ok(output) = child.wait_with_output() else { return Vec::new() };
    serde_json::from_slice::<Value>(&output.stdout)
        .ok()
        .and_then(|said| serde_json::from_value(said["tools"].clone()).ok())
        .unwrap_or_default()
}

impl InboxTools {
    /// Asked again when the file changes: a deploy replaces it under a running Core.
    pub(crate) fn tool_server(&self) -> ToolServer {
        let Some(script) = &self.script else { return ToolServer { state: "none", missing: Vec::new() } };
        let written = std::fs::metadata(&script.script)
            .and_then(|found| found.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        let mut kept = self.offers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, found)) = kept.as_ref()
            && *at == written
        {
            return found.clone();
        }
        let offered = offered_by(&script.node, &script.script);
        let missing: Vec<&'static str> =
            TASK_TOOLS.into_iter().filter(|tool| !offered.iter().any(|name| name == tool)).collect();
        let found = ToolServer { state: if missing.is_empty() { "ok" } else { "outdated" }, missing };
        *kept = Some((written, found.clone()));
        found
    }

    pub(crate) fn from_env() -> Result<Self, &'static str> {
        const INVALID: &str = "Set both GRIMOIRE_CORE_WORDSTATION_URL (http://127.0.0.1:<port> or \
            https://<host>) and GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE (absolute path), or neither.";
        let url = env::var_os("GRIMOIRE_CORE_WORDSTATION_URL");
        let token_file = env::var_os("GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE");
        let server = match (url, token_file) {
            (None, None) => None,
            (Some(url), Some(token_file)) => {
                let endpoint = url.to_str().and_then(Endpoint::parse).ok_or(INVALID)?;
                let token_file = PathBuf::from(token_file);
                if !token_file.is_absolute() {
                    return Err(INVALID);
                }
                Some(Server { endpoint, token_file })
            }
            _ => return Err(INVALID),
        };
        // The script alone serves the task tools, which need no inbox.
        let script = Script::from_env()?;
        Ok(Self { server: Mutex::new(server), last: Mutex::default(), script, offers: Mutex::default(), sending: Mutex::default() })
    }

    pub(crate) fn configured(&self) -> bool {
        self.current().is_some()
    }

    fn current(&self) -> Option<Server> {
        self.server.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn record(&self, outcome: &'static str) {
        *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(Attempt { outcome, at: now() });
    }

    /// Points Core at another server, keeping its token file. A token made for
    /// one server is not taken by another, which the next attempt will report.
    /// False when Core was started with no wordstation to follow.
    fn set_endpoint(&self, endpoint: Endpoint) -> bool {
        let mut server = self.server.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(server) = server.as_mut() else {
            return false;
        };
        if server.endpoint != endpoint {
            server.endpoint = endpoint;
            // What was learned about the old server says nothing of this one.
            *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        true
    }

    /// The address kept from the plugin's last word, over what the environment says.
    pub(crate) fn restore(&self, runs: &Runs) {
        let kept = runs.setting(WORDSTATION_ADDRESS).ok().flatten()
            .and_then(|url| Endpoint::parse(&url));
        if let Some(endpoint) = kept {
            self.set_endpoint(endpoint);
        }
    }

    /// The `grimoire` server of a thread the plugin has described, when Core can run one.
    pub(crate) fn server_for(&self, runs: &Runs, thread: &str) -> rusqlite::Result<Option<McpServer>> {
        let Some(script) = &self.script else {
            return Ok(None);
        };
        let Some(key) = runs.tool_key(thread)? else { return Ok(None) };
        let mut server = script.server(key);
        // A thread whose context holds only the task tools keeps whatever `grimoire` server the
        // surface sent for itself, so Core's goes under its own name beside it.
        if runs.only_task_tools(thread)? {
            server.name = TASK_SERVER.to_owned();
        }
        Ok(Some(server))
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.sending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn post(&self, path: &str, idempotency_key: &str, body: &Value) -> Sent {
        let Some(server) = self.current() else {
            return Sent::Later;
        };
        let token = match server.token() {
            Ok(token) => token,
            Err(_) => {
                self.record("token-missing");
                return Sent::Later;
            }
        };
        match server.post(&token, path, idempotency_key, body) {
            Ok((200..=299, body)) => {
                self.record("ok");
                Sent::Done(body)
            }
            Ok((401 | 403, _)) => {
                self.record("unauthorized");
                Sent::Later
            }
            // A redirect comes from something in front of the server, not from the server.
            Ok((300..=399 | 408 | 429 | 500.., _)) => {
                self.record("unavailable");
                Sent::Later
            }
            Err(_) => {
                self.record("unreachable");
                Sent::Later
            }
            // The server answered: it only will not take this one.
            Ok((status, body)) => {
                self.record("ok");
                Sent::Refused(
                body["error"]["message"].as_str()
                    .map_or_else(|| format!("HTTP {status}"), str::to_owned),
                body["error"]["code"].as_str().unwrap_or("").to_owned(),
                )
            }
        }
    }

    /// Registers one item. A question that was asked and closed before has used
    /// its source key up, so it goes again under one of this record's own.
    fn register(&self, id: &str, request: &Value) -> Sent {
        let sent = self.post("/api/v1/items", &format!("grimoire-core-{id}"), request);
        match &sent {
            Sent::Refused(_, code) if code == "SOURCE_KEY_ALREADY_CLOSED" => {
                let mut request = request.clone();
                let key = request["source"]["key"].as_str().unwrap_or("");
                request["source"]["key"] = json!(format!("{key}:{}", &id[..8]));
                self.post("/api/v1/items", &format!("grimoire-core-{id}-2"), &request)
            }
            _ => sent,
        }
    }

    fn withdraw(&self, server_id: &str) -> Sent {
        self.post(
            &format!("/api/v1/items/{server_id}/withdraw"),
            &format!("grimoire-core-wd-{server_id}"),
            &json!({ "by": "source" }),
        )
    }
}

impl Server {
    /// Whether the token may do everything Core does with it, asked of the server now. Without
    /// this a token that registers questions but may not read answers fails without a word.
    fn access(&self) -> Value {
        let Ok(token) = self.token() else {
            return json!({ "state": "token-missing" });
        };
        match self.request("GET", &token, "/api/v1/me", "grimoire-core-access", "") {
            Ok((200, body)) => {
                let held = body["scopes"].as_array().map(Vec::as_slice).unwrap_or_default();
                let missing: Vec<&str> = CORE_SCOPES.into_iter()
                    .filter(|scope| !held.iter().any(|one| one.as_str() == Some(*scope)))
                    .collect();
                if missing.is_empty() {
                    json!({ "state": "ok" })
                } else {
                    json!({ "state": "missing-scopes", "missing": missing })
                }
            }
            Ok((401 | 403, _)) => json!({ "state": "unauthorized" }),
            _ => json!({ "state": "unreachable" }),
        }
    }

    fn token(&self) -> io::Result<String> {
        let kept = std::fs::read_to_string(&self.token_file)?;
        let kept = kept.trim();
        let token = if kept.starts_with('{') {
            let stored: StoredToken = serde_json::from_str(kept).map_err(|_| io::ErrorKind::InvalidData)?;
            // A token made for one server is shown to no other, on this machine or elsewhere.
            if stored.endpoint != self.endpoint.to_string() {
                return Err(io::ErrorKind::NotFound.into());
            }
            stored.token
        } else if matches!(self.endpoint, Endpoint::Local(_)) {
            // A bare token, written by hand or before the format: from when only this machine was served.
            kept.to_owned()
        } else {
            return Err(io::ErrorKind::NotFound.into());
        };
        if !valid_token(&token) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(token)
    }

    fn post(&self, token: &str, path: &str, idempotency_key: &str, body: &Value) -> io::Result<(u16, Value)> {
        self.request("POST", token, path, idempotency_key, &body.to_string())
    }

    fn request(&self, method: &str, token: &str, path: &str, idempotency_key: &str, body: &str) -> io::Result<(u16, Value)> {
        let address = match &self.endpoint {
            Endpoint::Local(address) => address,
            Endpoint::Remote(_) => return self.request_remote(method, token, path, idempotency_key, body),
        };
        let mut stream = TcpStream::connect_timeout(address, CONNECT_TIMEOUT)?;
        stream.set_read_timeout(Some(IO_TIMEOUT))?;
        stream.set_write_timeout(Some(IO_TIMEOUT))?;
        // HTTP/1.0: the answer is never chunked and ends with the connection.
        write!(
            stream,
            "{method} {path} HTTP/1.0\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\
             Idempotency-Key: {idempotency_key}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\n\r\n{body}",
            address,
            body.len(),
        )?;
        let mut response = Vec::new();
        stream.take(MAX_RESPONSE_BYTES).read_to_end(&mut response)?;
        let response = String::from_utf8_lossy(&response);
        let (head, body) = response.split_once("\r\n\r\n").ok_or(io::ErrorKind::UnexpectedEof)?;
        let status = head.split_whitespace().nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
    }

    fn request_remote(&self, method: &str, token: &str, path: &str, idempotency_key: &str, body: &str) -> io::Result<(u16, Value)> {
        let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(io::Error::other)?;
        let response = remote_client()?
            .request(method, format!("{}{path}", self.endpoint))
            .bearer_auth(token)
            .header("Idempotency-Key", idempotency_key)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_owned())
            .send()
            .map_err(io::Error::other)?;
        let status = response.status().as_u16();
        let mut body = Vec::new();
        response.take(MAX_RESPONSE_BYTES).read_to_end(&mut body)?;
        Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Origin {
    conversation_id: String,
    provider_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    thread_title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    role_note_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_conversation_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenItem {
    id: String,
    question: String,
}

/// What the plugin knows about a thread and a tool script cannot be trusted with.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Context {
    #[serde(skip_serializing_if = "Option::is_none")]
    vault_name: Option<String>,
    /// That vault on its computer: the same name may be used on another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vault_id: Option<String>,
    /// Where the plugin's own tool server answers while Obsidian runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    plugin_server_url: Option<String>,
    tools: Vec<String>,
    origin: Origin,
    open_items: Vec<OpenItem>,
    open_in_vault: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ask {
    operation_id: String,
    request: Map<String, Value>,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS grimoire_tool_threads (
            thread_id TEXT PRIMARY KEY NOT NULL,
            key TEXT NOT NULL UNIQUE,
            context TEXT NOT NULL,
            registered_at INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS grimoire_tool_settings (
            name TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS grimoire_tool_items (
            id TEXT PRIMARY KEY NOT NULL,
            thread_id TEXT NOT NULL,
            operation_id TEXT,
            source_key TEXT,
            request TEXT,
            server_id TEXT,
            state TEXT NOT NULL CHECK (state IN ('queued', 'sent', 'withdraw_queued', 'withdrawn')),
            created_at INTEGER NOT NULL,
            UNIQUE (thread_id, operation_id)
        );",
    )
}

struct Item {
    id: String,
    server_id: Option<String>,
    request: Option<String>,
    state: String,
}

fn item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item { id: row.get(0)?, server_id: row.get(1)?, request: row.get(2)?, state: row.get(3)? })
}

/// A thread key stops working this long after the thread was last described or woken.
pub(crate) const KEY_LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;

const ITEM: &str = "SELECT id, server_id, request, state FROM grimoire_tool_items";

impl Runs {
    #[track_caller]
    fn db(&self) -> crate::slow::TimedGuard<'_, rusqlite::Connection> {
        self.connection.lock().unwrap()
    }

    /// Stores what a thread's tools may say, keeping the key it already has.
    fn put_tool_context(&self, thread: &str, context: &str, key: &str) -> rusqlite::Result<String> {
        self.db().query_row(
            "INSERT INTO grimoire_tool_threads (thread_id, key, context, registered_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (thread_id) DO UPDATE SET context = ?3, registered_at = ?4
             RETURNING key",
            params![thread, key, context, now()],
            |row| row.get(0),
        )
    }

    /// Forgets the thread's key, so that the next description mints another.
    pub(crate) fn revoke_tool_key(&self, thread: &str) -> rusqlite::Result<bool> {
        Ok(self.db().execute("DELETE FROM grimoire_tool_threads WHERE thread_id = ?1", [thread])? > 0)
    }

    /// The key of a thread that may use any tool.
    fn tool_key(&self, thread: &str) -> rusqlite::Result<Option<String>> {
        self.db().query_row(
            "SELECT key FROM grimoire_tool_threads
             WHERE thread_id = ?1 AND json_array_length(context, '$.tools') > 0",
            [thread],
            |row| row.get(0),
        ).optional()
    }

    fn tool_thread(&self, key: &str) -> rusqlite::Result<Option<(String, String, i64)>> {
        self.db().query_row(
            "SELECT thread_id, context, registered_at FROM grimoire_tool_threads
             WHERE key = ?1 AND registered_at > ?2",
            params![key, now() - KEY_LIFETIME_MS],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()
    }

    /// Items added since the plugin last described the thread.
    fn added_items(&self, thread: &str, since: i64) -> rusqlite::Result<Vec<Value>> {
        let db = self.db();
        let mut statement = db.prepare(
            "SELECT COALESCE(server_id, id), source_key, state FROM grimoire_tool_items
             WHERE thread_id = ?1 AND created_at >= ?2 AND state IN ('queued', 'sent')
             ORDER BY created_at",
        )?;
        statement.query_map(params![thread, since], |row| Ok(json!({
            "id": row.get::<_, String>(0)?,
            "sourceKey": row.get::<_, Option<String>>(1)?,
            "state": row.get::<_, String>(2)?,
        })))?.collect()
    }

    /// Whether this Core registered the server's item `server_id`.
    pub(crate) fn registered_item(&self, server_id: &str) -> rusqlite::Result<bool> {
        self.db().query_row(
            "SELECT EXISTS (SELECT 1 FROM grimoire_tool_items WHERE server_id = ?1)",
            [server_id],
            |row| row.get(0),
        )
    }

    /// The item an earlier call with this operation made, or one still waiting
    /// to be sent that asks the same question.
    fn known_item(&self, thread: &str, operation: &str, source_key: &str) -> rusqlite::Result<Option<Item>> {
        self.db().query_row(
            &format!("{ITEM} WHERE thread_id = ?1 AND (operation_id = ?2 OR (source_key = ?3 AND state = 'queued'))"),
            params![thread, operation, source_key],
            item,
        ).optional()
    }

    fn owned_item(&self, thread: &str, id: &str) -> rusqlite::Result<Option<Item>> {
        self.db().query_row(
            &format!("{ITEM} WHERE thread_id = ?1 AND (id = ?2 OR server_id = ?2) AND state != 'withdrawn'"),
            params![thread, id],
            item,
        ).optional()
    }

    fn waiting_items(&self) -> rusqlite::Result<Vec<Item>> {
        let db = self.db();
        let mut statement = db.prepare(
            &format!("{ITEM} WHERE state IN ('queued', 'withdraw_queued') ORDER BY created_at"),
        )?;
        statement.query_map([], item)?.collect()
    }

    fn queue_item(
        &self, id: &str, thread: &str, operation: Option<&str>, source_key: Option<&str>,
        request: Option<&str>, server_id: Option<&str>, state: &str,
    ) -> rusqlite::Result<()> {
        self.db().execute(
            "INSERT INTO grimoire_tool_items
             (id, thread_id, operation_id, source_key, request, server_id, state, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![id, thread, operation, source_key, request, server_id, state, now()],
        ).map(drop)
    }

    /// Records where an item got to. Its question is not kept once it left.
    fn settle_item(&self, id: &str, state: &str, server_id: Option<&str>) -> rusqlite::Result<()> {
        self.db().execute(
            "UPDATE grimoire_tool_items
             SET state = ?2, server_id = COALESCE(?3, server_id), request = NULL WHERE id = ?1",
            params![id, state, server_id],
        ).map(drop)
    }

    fn only_task_tools(&self, thread: &str) -> rusqlite::Result<bool> {
        let context: Option<String> = self
            .db()
            .query_row("SELECT context FROM grimoire_tool_threads WHERE thread_id = ?1", [thread], |row| row.get(0))
            .optional()?;
        Ok(context
            .and_then(|text| serde_json::from_str::<Context>(&text).ok())
            .is_some_and(|context| !context.tools.is_empty() && context.tools.iter().all(|tool| TASK_TOOLS.contains(&tool.as_str()))))
    }

    pub(crate) fn setting(&self, name: &str) -> rusqlite::Result<Option<String>> {
        self.db().query_row("SELECT value FROM grimoire_tool_settings WHERE name = ?1", [name], |row| row.get(0))
            .optional()
    }

    pub(crate) fn keep_setting(&self, name: &str, value: &str) -> rusqlite::Result<()> {
        self.db().execute(
            "INSERT INTO grimoire_tool_settings (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = ?2",
            params![name, value],
        ).map(drop)
    }

    /// This Core, told apart from every other one on the same inbox server.
    pub(crate) fn core_id(&self) -> rusqlite::Result<String> {
        let made = random_hex(16).map_err(rusqlite_io)?;
        let db = self.db();
        db.execute(
            "INSERT INTO grimoire_tool_settings (name, value) VALUES ('core-id', ?1) ON CONFLICT (name) DO NOTHING",
            [made],
        )?;
        db.query_row("SELECT value FROM grimoire_tool_settings WHERE name = 'core-id'", [], |row| row.get(0))
    }

    /// How many items wait to reach the server, and since when the oldest has.
    fn waiting_summary(&self) -> rusqlite::Result<(i64, i64, Option<i64>)> {
        self.db().query_row(
            // A queued item without its request was refused: it is only looked for, not waiting to be sent.
            "SELECT COUNT(*) FILTER (WHERE state = 'queued'),
                    COUNT(*) FILTER (WHERE state = 'withdraw_queued'),
                    MIN(created_at)
             FROM grimoire_tool_items
             WHERE (state = 'queued' AND request IS NOT NULL) OR state = 'withdraw_queued'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
    }

    fn forget_item(&self, id: &str) -> rusqlite::Result<()> {
        self.db().execute("DELETE FROM grimoire_tool_items WHERE id = ?1", [id]).map(drop)
    }
}

pub(crate) fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

pub(crate) fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buffer = vec![0u8; bytes];
    #[cfg(windows)]
    {
        use windows_sys::Win32::Security::Cryptography::{
            BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
        };
        // The buffer outlives the call and its length is what is passed.
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(), buffer.as_mut_ptr(), buffer.len() as u32,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status != 0 {
            return Err(io::ErrorKind::Other.into());
        }
    }
    #[cfg(not(windows))]
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A server id goes into a request line.
pub(crate) fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(crate) fn internal<E>(_: E) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(crate) async fn blocking<T: Send + 'static>(
    call: impl FnOnce() -> Result<T, StatusCode> + Send + 'static,
) -> Result<T, StatusCode> {
    tokio::task::spawn_blocking(call).await.map_err(internal)?
}

/// The thread whose key the request carries. Every route that takes a thread's key comes through here.
fn keyed_thread(state: &AppState, headers: &HeaderMap) -> Result<(String, Context, i64), StatusCode> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let key = values.next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|_| values.next().is_none())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let (thread, context, since) = state.runs.tool_thread(key).map_err(internal)?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    // A key is no better than the grant the thread's work was done under.
    let standing = state.runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((secretary::standing(tx, &thread)?, Vec::new())))
        .map_err(internal)?;
    if standing == secretary::Standing::Gone {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok((thread, serde_json::from_str(&context).map_err(internal)?, since))
}

/// The thread a key stands for, for routes that need nothing else about it.
pub(crate) fn thread_of_key(state: &AppState, headers: &HeaderMap) -> Result<String, StatusCode> {
    keyed_thread(state, headers).map(|(thread, _, _)| thread)
}

/// The thread and project a key stands for. A thread with no project has none to own services.
///
/// The third value says whom to tell about the thread's services: the conversation that
/// started them and its parent, which is who answers for the thread.
pub(crate) fn project_of(state: &AppState, headers: &HeaderMap) -> Result<(String, Option<String>, Value), StatusCode> {
    let (thread, context, _) = keyed_thread(state, headers)?;
    let origin = &context.origin;
    let notify = json!({
        "conversationId": origin.conversation_id,
        "parentConversationId": origin.parent_conversation_id,
        "providerId": origin.provider_id,
        "threadTitle": origin.thread_title,
        "vaultName": context.vault_name,
        "vaultId": context.vault_id,
    });
    Ok((thread, origin.project_id.clone(), notify))
}

pub(crate) const TASK_SERVER: &str = "grimoire_tasks";

/// Whether an MCP server is one of Grimoire's own, whose tools run without asking.
pub(crate) fn is_grimoire_server(name: &str) -> bool {
    name == "grimoire" || name == TASK_SERVER
}

pub(crate) const TASK_TOOLS: [&str; 8] = [
    "delegate_task", "delegate_tasks", "seal_group", "report_task", "get_task", "list_tasks", "message_task",
    "cancel_task",
];

fn add_task_tools(tools: &mut Vec<String>) {
    for tool in TASK_TOOLS {
        if !tools.iter().any(|t| t == tool) {
            tools.push(tool.to_owned());
        }
    }
}

/// Gives a thread that serves an agent the task tools, keeping whatever a surface described.
pub(crate) fn describe_a2a_thread(runs: &Runs, thread: &str, title: &str) -> rusqlite::Result<()> {
    runs.db().execute(
        "DELETE FROM grimoire_tool_threads WHERE thread_id = ?1 AND registered_at <= ?2",
        params![thread, now() - KEY_LIFETIME_MS],
    )?;
    runs.db().execute(
        "UPDATE grimoire_tool_threads SET registered_at = ?3 WHERE thread_id = ?1 AND registered_at <= ?2",
        params![thread, now() - KEY_LIFETIME_MS + 24 * 60 * 60 * 1000, now()],
    )?;
    let existing: Option<String> = runs
        .db()
        .query_row("SELECT context FROM grimoire_tool_threads WHERE thread_id = ?1", [thread], |row| row.get(0))
        .optional()?;
    let context = match existing.and_then(|text| serde_json::from_str::<Context>(&text).ok()) {
        Some(mut context) => {
            let before = context.tools.len();
            add_task_tools(&mut context.tools);
            if context.tools.len() == before {
                return Ok(());
            }
            serde_json::to_string(&context).map_err(|_| rusqlite::Error::InvalidQuery)?
        }
        None => json!({
            "tools": TASK_TOOLS,
            "origin": { "conversationId": thread, "providerId": "core", "threadTitle": title },
            "openItems": [],
            "openInVault": 0,
        })
        .to_string(),
    };
    let key = random_hex(32).map_err(rusqlite_io)?;
    runs.put_tool_context(thread, &context, &key)?;
    Ok(())
}

/// A vault by its name and, from a plugin that says it, its id.
type Vault = (String, Option<String>);

/// The vault `thread` was described with. A thread only Core described has none.
fn described_vault(db: &rusqlite::Connection, thread: &str) -> rusqlite::Result<Option<Vault>> {
    let found = db.query_row(
        "SELECT json_extract(context, '$.vaultName'), json_extract(context, '$.vaultId')
           FROM grimoire_tool_threads WHERE thread_id = ?1",
        [thread],
        |row| Ok((row.get::<_, Option<String>>(0)?, row.get(1)?)),
    ).optional()?;
    Ok(found.and_then(|(name, id)| Some((name?, id))))
}

/// The vault something is for: that of `thread`, or else of the nearest thread that asked for
/// `task` or for a task above it, or else the only one Core was ever told of. Which of several is
/// not guessed, and a name with an id and the same name without one may be two computers' vaults.
fn vault_of(db: &rusqlite::Connection, thread: &str, task: Option<&str>) -> rusqlite::Result<Option<Vault>> {
    if let Some(vault) = described_vault(db, thread)? {
        return Ok(Some(vault));
    }
    let mut above = task.map(str::to_owned);
    // Tasks nest far less deep; the bound is for a damaged record.
    for _ in 0..64 {
        let Some(id) = above.take() else { break };
        let Some((requester, serving, parent)) = db.query_row(
            "SELECT requester_thread, serving_thread, parent_task_id FROM tasks WHERE task_id = ?1",
            [&id],
            |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?, row.get(2)?)),
        ).optional()? else { break };
        for thread in [requester, serving].into_iter().flatten() {
            if let Some(vault) = described_vault(db, &thread)? {
                return Ok(Some(vault));
            }
        }
        above = parent;
    }
    // A thread a surface described without saying its vault is of one that is not known.
    let mut statement = db.prepare(
        "SELECT DISTINCT json_extract(context, '$.vaultName'), json_extract(context, '$.vaultId')
           FROM grimoire_tool_threads
          WHERE json_extract(context, '$.vaultName') IS NOT NULL OR json_extract(context, '$.vaultId') IS NOT NULL
             OR json_extract(context, '$.origin.providerId') IS NOT 'core'
          LIMIT 2",
    )?;
    let mut known = statement
        .query_map([], |row| Ok((row.get::<_, Option<String>>(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(match (known.pop(), known.is_empty()) {
        (Some((Some(name), id)), true) => Some((name, id)),
        _ => None,
    })
}

/// Says in an item Core itself raises which vault it is for, so that the inbox of every other
/// vault and computer on the same wordstation leaves it out.
pub(crate) fn name_vault(
    db: &rusqlite::Connection, thread: &str, task: Option<&str>, request: &mut Value,
) -> rusqlite::Result<()> {
    let Some((name, id)) = vault_of(db, thread, task)? else { return Ok(()) };
    for part in ["/source/ref", "/deliverTo/target"] {
        let Some(place) = request.pointer_mut(part).and_then(Value::as_object_mut) else { continue };
        let other = |key: &str, ours: Option<&str>| place.get(key).is_some_and(|named| named.as_str() != ours);
        if other("vaultName", Some(&name)) || other("vaultId", id.as_deref()) {
            continue;
        }
        place.insert("vaultName".to_owned(), json!(name));
        if let Some(id) = &id {
            place.insert("vaultId".to_owned(), json!(id));
        }
    }
    Ok(())
}

/// Puts an item Core itself raises into the inbox, once for `operation`: a thread asked for
/// nothing, so the item is addressed by `target` and the thread only keeps it from repeating.
/// `task` is the task it is about.
pub(crate) enum Noticed {
    /// Registered, or waiting to be.
    Kept,
    /// The server will not take it.
    Refused(String),
    /// There is no inbox to put it in.
    NoInbox,
}

pub(crate) fn register_notice(
    state: &AppState, thread: &str, task: Option<&str>, operation: &str, source_key: &str, request: &Value,
) -> rusqlite::Result<Noticed> {
    if !state.inbox_tools.configured() {
        return Ok(Noticed::NoInbox);
    }
    let _sending = state.inbox_tools.lock();
    if state.runs.known_item(thread, operation, source_key)?.is_some() {
        return Ok(Noticed::Kept);
    }
    let mut request = request.clone();
    name_vault(&state.runs.db(), thread, task, &mut request)?;
    let id = random_hex(16).map_err(rusqlite_io)?;
    state.runs.queue_item(&id, thread, Some(operation), Some(source_key), Some(&request.to_string()), None, "queued")?;
    match state.inbox_tools.register(&id, &request) {
        Sent::Done(body) => {
            if let Some(server_id) = body["item"]["id"].as_str().filter(|id| safe_id(id)) {
                state.runs.settle_item(&id, "sent", Some(server_id))?;
            }
        }
        Sent::Later => {}
        Sent::Refused(why, _) => {
            state.runs.forget_item(&id)?;
            return Ok(Noticed::Refused(why));
        }
    }
    Ok(Noticed::Kept)
}

/// A permission notice still waiting to be sent: its wait, escalation and source key.
struct ApprovalNotice {
    period: String,
    escalation: String,
    source_key: String,
}

fn approval_notice(runs: &Runs, id: &str) -> rusqlite::Result<Option<ApprovalNotice>> {
    let found: Option<(String, Option<String>, Option<String>)> = runs
        .db()
        .query_row(
            "SELECT thread_id, operation_id, source_key FROM grimoire_tool_items WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(found.and_then(|(thread, escalation, source_key)| {
        let period = thread.strip_prefix(crate::a2a::approval::NOTICE_THREAD)?.to_owned();
        Some(ApprovalNotice { period, escalation: escalation?, source_key: source_key? })
    }))
}

/// How far one lookup of the open items goes, since it is made with the sending lock held.
const LOOKUP_PAGES: usize = 20;
const LOOKUP_ITEMS: usize = 4000;

/// The server's id of the open item registered under `source_key`, if it has one. `None` when the
/// list could not be read to its end, which says nothing either way.
fn registered_under(state: &AppState, source_key: &str) -> Option<Option<String>> {
    find_open(source_key, |cursor| {
        core_get(state, &format!("/api/v1/items?sourceSystem=grimoire&status=open&limit=200{cursor}"))
    })
}

fn find_open(source_key: &str, mut get: impl FnMut(&str) -> Option<Value>) -> Option<Option<String>> {
    let again = format!("{source_key}:");
    let (mut cursor, mut items) = (String::new(), 0);
    let mut followed = HashSet::new();
    for _ in 0..LOOKUP_PAGES {
        let page = get(&cursor)?;
        let entries = page["items"].as_array()?;
        let found = entries.iter().map(|entry| &entry["item"]).find(|item| {
            item["source"]["key"].as_str().is_some_and(|key| key == source_key || key.starts_with(&again))
        });
        if let Some(item) = found {
            return Some(Some(item["id"].as_str().filter(|id| safe_id(id))?.to_owned()));
        }
        items += entries.len();
        let next = match &page["nextCursor"] {
            Value::Null => return Some(None),
            next => next.as_str()?,
        };
        cursor = format!("&cursor={}", crate::a2a_inbox::encoded(next));
        // A cursor already followed leads round the same pages again.
        if items >= LOOKUP_ITEMS || !followed.insert(cursor.clone()) {
            return None;
        }
    }
    None
}

/// The inbox server as the waits for a person ask of it.
pub(crate) struct CoreInbox<'a>(pub(crate) &'a AppState);

impl crate::a2a::human::HumanInbox for CoreInbox<'_> {
    fn item(&self, server_id: &str) -> crate::a2a::human::ItemState {
        use crate::a2a::human::ItemState;
        let Some(body) = core_get(self.0, &format!("/api/v1/items/{server_id}")) else {
            return ItemState::Unreachable;
        };
        match body["item"]["status"].as_str() {
            Some("answered") => ItemState::Answered,
            Some("open") => ItemState::Open,
            Some(_) => ItemState::Gone,
            None => ItemState::Unreachable,
        }
    }

    fn withdraw(&self, server_id: &str) -> crate::a2a::human::Withdrawal {
        use crate::a2a::human::Withdrawal;
        let _sending = self.0.inbox_tools.lock();
        match self.0.inbox_tools.withdraw(server_id) {
            Sent::Done(_) => Withdrawal::Done,
            Sent::Refused(..) => Withdrawal::Refused,
            Sent::Later => Withdrawal::Later,
        }
    }
}

/// A read of the inbox with Core's own token; `None` when it cannot be had now.
pub(crate) fn core_get(state: &AppState, path: &str) -> Option<Value> {
    let server = state.inbox_tools.current()?;
    let token = server.token().ok()?;
    match server.request("GET", &token, path, "grimoire-core-read", "") {
        Ok((200..=299, body)) => Some(body),
        _ => None,
    }
}

pub(crate) fn core_post(state: &AppState, path: &str, idempotency_key: &str, body: &Value) -> Option<Value> {
    match state.inbox_tools.post(path, idempotency_key, body) {
        Sent::Done(body) => Some(body),
        _ => None,
    }
}

/// The routes the plugin calls, behind Core's token.
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/threads/{thread}/grimoire-tools", put(describe_thread))
        .route("/inbox-tools/wordstation", get(wordstation_status).put(set_wordstation))
        .route("/inbox-tools/wordstation/token", put(set_wordstation_token))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WordstationToken {
    token: String,
    /// The server the token is for. Core may have been pointed elsewhere since the caller looked.
    url: String,
}

/// Replaces the file Core reads its wordstation token from. Every request reads
/// the file afresh, so the next one uses the new token. The value is neither
/// logged nor answered.
async fn set_wordstation_token(
    State(state): State<Arc<AppState>>,
    Json(input): Json<WordstationToken>,
) -> Result<StatusCode, StatusCode> {
    let token = input.token;
    let meant = Endpoint::parse(&input.url).ok_or(StatusCode::BAD_REQUEST)?;
    if !valid_token(&token) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state.inbox_tools.configured() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    blocking(move || {
        let _sending = state.inbox_tools.lock();
        let server = state.inbox_tools.current().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        if server.endpoint != meant {
            return Err(StatusCode::CONFLICT);
        }
        store_token(&server.token_file, &StoredToken { endpoint: meant.to_string(), token })
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok(StatusCode::NO_CONTENT)
    }).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WordstationAddress {
    url: String,
}

/// Where Core sends questions, what waits, and why it waits.
async fn wordstation_status(State(state): State<Arc<AppState>>) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (queued, withdrawals, since) = state.runs.waiting_summary().map_err(internal)?;
        let last = *state.inbox_tools.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(Json(json!({
            "configured": state.inbox_tools.configured(),
            "url": state.inbox_tools.current().map(|server| server.endpoint.to_string()),
            "waiting": { "queued": queued, "withdrawals": withdrawals, "since": since },
            "lastAttempt": last.map(|attempt| json!({ "outcome": attempt.outcome, "at": attempt.at })),
            "access": state.inbox_tools.current().map(|server| server.access()),
        })))
    }).await
}

/// The plugin's wordstation address becomes Core's, and is kept for when Obsidian is closed.
async fn set_wordstation(
    State(state): State<Arc<AppState>>,
    Json(input): Json<WordstationAddress>,
) -> Result<Json<Value>, StatusCode> {
    let endpoint = Endpoint::parse(&input.url).ok_or(StatusCode::BAD_REQUEST)?;
    if !state.inbox_tools.configured() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    blocking(move || {
        let _sending = state.inbox_tools.lock();
        let url = endpoint.to_string();
        state.runs.keep_setting(WORDSTATION_ADDRESS, &url).map_err(internal)?;
        state.inbox_tools.set_endpoint(endpoint);
        Ok(Json(json!({ "url": url })))
    }).await
}

/// The routes the tool script calls, behind a thread's key instead.
pub(crate) fn tool_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tools/inbox/context", get(read_context))
        .route("/tools/inbox/items", post(ask))
        .route("/tools/inbox/items/{id}/withdraw", post(withdraw))
}

async fn describe_thread(
    State(state): State<Arc<AppState>>,
    Path(thread): Path<String>,
    Json(context): Json<Context>,
) -> Result<Json<Value>, StatusCode> {
    // The script sends a thread's tool calls there, so it stays on this machine.
    let elsewhere = context.plugin_server_url.as_deref()
        .is_some_and(|url| !url.starts_with("http://127.0.0.1:"));
    if !safe_id(&thread) || context.origin.conversation_id.is_empty() || elsewhere {
        return Err(StatusCode::BAD_REQUEST);
    }
    if !state.inbox_tools.configured() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    blocking(move || {
        let mut context = context;
        if state.runs.thread_agent(&thread).map_err(internal)?.is_some() {
            add_task_tools(&mut context.tools);
        }
        let context = serde_json::to_string(&context).map_err(internal)?;
        let key = random_hex(32).map_err(internal)?;
        let key = state.runs.put_tool_context(&thread, &context, &key).map_err(internal)?;
        Ok(Json(json!({ "key": key, "servesTools": state.inbox_tools.script.is_some() })))
    }).await
}

async fn read_context(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (thread, context, since) = keyed_thread(&state, &headers)?;
        let mut body = serde_json::to_value(context).map_err(internal)?;
        body["added"] = json!(state.runs.added_items(&thread, since).map_err(internal)?);
        Ok(Json(body))
    }).await
}

/// The item as wordstation takes it. The script chooses what is asked; who asks
/// and where the answer goes come from what the plugin stored.
fn item_request(mut asked: Map<String, Value>, context: &Context) -> Result<(String, Value), StatusCode> {
    let origin = &context.origin;
    let key = asked.get("source")
        .and_then(|source| source["key"].as_str())
        .filter(|key| {
            key.strip_prefix("grimoire:")
                .and_then(|rest| rest.strip_prefix(&origin.conversation_id))
                .is_some_and(|rest| rest.starts_with(':'))
        })
        .ok_or(StatusCode::BAD_REQUEST)?
        .to_owned();
    if !matches!(asked.get("type").and_then(Value::as_str), Some("decision" | "task"))
        || asked.get("question").and_then(Value::as_str).is_none_or(|question| question.trim().is_empty())
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let mut target = Map::new();
    target.insert("conversationId".to_owned(), json!(origin.conversation_id));
    target.insert("providerId".to_owned(), json!(origin.provider_id));
    for (name, value) in [
        ("projectId", &origin.project_id),
        ("roleNotePath", &origin.role_note_path),
        ("vaultName", &context.vault_name),
        ("vaultId", &context.vault_id),
    ] {
        if let Some(value) = value {
            target.insert(name.to_owned(), json!(value));
        }
    }
    let mut source = json!({
        "system": "grimoire",
        "key": key,
        "displayName": origin.thread_title.chars().take(200).collect::<String>(),
        "ref": target,
    });
    if let Some(parent) = &origin.parent_conversation_id {
        source["parentRef"] = json!(parent);
    }
    let mut request = json!({
        "source": source,
        "deliverTo": {
            "mode": "adapter",
            "adapter": "grimoire",
            "target": target,
            "idempotencyGuarantee": "guaranteed",
        },
        "dangerLevel": "normal",
    });
    for name in ["type", "title", "question", "detail", "options", "allowFreeform", "links", "dueAt"] {
        if let Some(value) = asked.remove(name) {
            request[name] = value;
        }
    }
    Ok((key, request))
}

async fn ask(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(input): Json<Ask>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (thread, context, _) = keyed_thread(&state, &headers)?;
        if !safe_id(&input.operation_id) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let (source_key, request) = item_request(input.request, &context)?;
        let _sending = state.inbox_tools.lock();
        if let Some(known) = state.runs.known_item(&thread, &input.operation_id, &source_key).map_err(internal)? {
            let status = if known.state == "queued" { "queued" } else { "registered" };
            return Ok(Json(json!({ "status": status, "id": known.server_id.unwrap_or(known.id) })));
        }
        let id = random_hex(16).map_err(internal)?;
        let asked = now();
        let agent = state.runs.thread_agent(&thread).map_err(internal)?;
        let times = crate::a2a_service::human_wait_times(&state.runs).map_err(internal)?;
        // The question and the task's wait for it are kept together, before anything is sent.
        state.runs.with_transaction(|tx| {
            tx.execute(
                "INSERT INTO grimoire_tool_items
                 (id, thread_id, operation_id, source_key, request, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6)",
                params![id, thread, input.operation_id, source_key, request.to_string(), asked],
            )?;
            if let Some(agent) = &agent {
                crate::a2a::human::open(tx, agent, &thread, &id, times, asked)?;
            }
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        }).map_err(internal)?;
        Ok(Json(match state.inbox_tools.register(&id, &request) {
            Sent::Done(body) => {
                let server_id = body["item"]["id"].as_str().filter(|id| safe_id(id))
                    .ok_or(StatusCode::BAD_GATEWAY)?;
                state.runs.settle_item(&id, "sent", Some(server_id)).map_err(internal)?;
                json!({ "status": "registered", "id": server_id, "deduplicated": body["deduplicated"] == true })
            }
            Sent::Later => json!({ "status": "queued", "id": id }),
            Sent::Refused(message, _) => {
                state.runs.forget_item(&id).map_err(internal)?;
                json!({ "status": "refused", "message": message })
            }
        }))
    }).await
}

async fn withdraw(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        let (thread, context, _) = keyed_thread(&state, &headers)?;
        if !safe_id(&id) {
            return Err(StatusCode::NOT_FOUND);
        }
        let _sending = state.inbox_tools.lock();
        let owned = state.runs.owned_item(&thread, &id).map_err(internal)?;
        // An item the plugin listed as this conversation's own is the thread's too.
        if owned.is_none() && !context.open_items.iter().any(|item| item.id == id) {
            return Err(StatusCode::NOT_FOUND);
        }
        let (record, server_id) = match owned {
            Some(item) if item.server_id.is_none() => {
                state.runs.settle_item(&item.id, "withdrawn", None).map_err(internal)?;
                return Ok(Json(json!({ "status": "withdrawn" })));
            }
            Some(item) => (Some(item.id), item.server_id.unwrap_or_default()),
            None => (None, id),
        };
        let (next, answer) = match state.inbox_tools.withdraw(&server_id) {
            Sent::Done(_) => ("withdrawn", json!({ "status": "withdrawn" })),
            Sent::Later => ("withdraw_queued", json!({ "status": "queued" })),
            Sent::Refused(message, _) => {
                return Ok(Json(json!({ "status": "refused", "message": message })));
            }
        };
        match record {
            Some(record) => state.runs.settle_item(&record, next, None),
            None => random_hex(16).map_err(rusqlite_io).and_then(|record| {
                state.runs.queue_item(&record, &thread, None, None, None, Some(&server_id), next)
            }),
        }.map_err(internal)?;
        Ok(Json(answer))
    }).await
}

fn rusqlite_io(error: io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

/// Sends what waits, oldest first, and stops at the first the server cannot take now.
pub(crate) fn retry_waiting(state: &AppState) -> rusqlite::Result<()> {
    let _sending = state.inbox_tools.lock();
    for item in state.runs.waiting_items()? {
        let notice = if item.state == "queued" { approval_notice(&state.runs, &item.id)? } else { None };
        // A wait that is over is not shown any more. An earlier try may have arrived all the same:
        // what the server has is withdrawn, and nothing is registered anew.
        let open = match &notice {
            Some(notice) => Some(state.runs.with_transaction(|tx| {
                Ok::<_, rusqlite::Error>((crate::a2a::approval::period_open(tx, &notice.period)?, Vec::<DurableEvent>::new()))
            })?),
            None => None,
        };
        // Refused on a later try: kept, without its request, only to be looked for once its wait ends.
        if open == Some(true) && item.request.is_none() {
            continue;
        }
        if let Some(notice) = &notice
            && open == Some(false)
        {
            match registered_under(state, &notice.source_key) {
                Some(Some(server_id)) => state.runs.settle_item(&item.id, "withdraw_queued", Some(&server_id))?,
                Some(None) => state.runs.forget_item(&item.id)?,
                None => {}
            }
            continue;
        }
        let (sent, done) = match (item.state.as_str(), &item.server_id, &item.request) {
            ("withdraw_queued", Some(server_id), _) => (state.inbox_tools.withdraw(server_id), "withdrawn"),
            ("queued", _, Some(request)) => match serde_json::from_str(request) {
                Ok(request) => (state.inbox_tools.register(&item.id, &request), "sent"),
                Err(_) => (Sent::Refused(String::new(), String::new()), "sent"),
            },
            _ => (Sent::Refused(String::new(), String::new()), "sent"),
        };
        match sent {
            Sent::Done(body) => {
                let server_id = body["item"]["id"].as_str().filter(|id| safe_id(id));
                state.runs.settle_item(&item.id, done, server_id)?;
            }
            Sent::Later => break,
            Sent::Refused(why, _) => {
                eprintln!("Wordstation refused a waiting inbox request; it is not sent again.");
                if let Some(notice) = &notice {
                    // An earlier try may have arrived: what it takes to find it later is kept.
                    state.runs.settle_item(&item.id, "queued", None)?;
                    state.runs.db().execute(
                        "UPDATE escalations SET status = 'undeliverable', last_error = ?2, finished_ms = ?3
                          WHERE escalation_id = ?1",
                        params![notice.escalation, format!("the inbox refused it: {why}"), now()],
                    )?;
                } else {
                    state.runs.forget_item(&item.id)?;
                }
            }
        }
    }
    Ok(())
}

/// Retries until Core stops.
pub(crate) async fn keep_retrying(state: Arc<AppState>) {
    let mut stopping = state.shutdown.subscribe();
    loop {
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => return,
            () = tokio::time::sleep(RETRY_INTERVAL) => {}
        }
        let worker = state.clone();
        if !matches!(tokio::task::spawn_blocking(move || retry_waiting(&worker)).await, Ok(Ok(()))) {
            eprintln!("Could not retry waiting inbox requests.");
        }
    }
}

#[cfg(test)]
mod tests {
    /// Looks up `k` in a list whose `n`th page is `page(n)`, and says how many pages were read.
    fn looked_up(page: impl Fn(usize) -> Option<serde_json::Value>) -> (Option<Option<String>>, usize) {
        let mut read = 0;
        let found = super::find_open("k", |_| {
            read += 1;
            // Stops a lookup with no bound of its own.
            if read > 1000 { None } else { page(read) }
        });
        (found, read)
    }

    #[test]
    fn a_lookup_of_the_open_items_is_bounded_and_says_nothing_unless_it_read_them_all() {
        let other = |count: usize| vec![serde_json::json!({ "item": { "id": "itm_0", "source": { "key": "other" } } }); count];
        let more = |count: usize, next: serde_json::Value| Some(serde_json::json!({ "items": other(count), "nextCursor": next }));
        // Pages without end.
        assert_eq!(looked_up(|n| more(1, format!("c{n}").into())), (None, super::LOOKUP_PAGES));
        assert_eq!(looked_up(|n| more(1000, format!("c{n}").into())), (None, 4));
        // A cursor that does not move on, or comes round again.
        assert_eq!(looked_up(|_| more(1, "same".into())), (None, 2));
        assert_eq!(looked_up(|n| more(1, format!("c{}", n % 2).into())), (None, 3));
        // An error part way, and a cursor that cannot be followed.
        assert_eq!(looked_up(|n| if n < 3 { more(1, format!("c{n}").into()) } else { None }), (None, 3));
        assert_eq!(looked_up(|_| more(1, 7.into())), (None, 1));
        // Read to the end, and found on a later page.
        assert_eq!(looked_up(|n| more(1, if n < 3 { format!("c{n}").into() } else { serde_json::Value::Null })), (Some(None), 3));
        let found = serde_json::json!({ "items": [{ "item": { "id": "itm_7", "source": { "key": "k:2" } } }] });
        assert_eq!(looked_up(|n| if n < 2 { more(1, "a+b/=".into()) } else { Some(found.clone()) }),
            (Some(Some("itm_7".to_owned())), 2));
    }

    use super::*;

    #[test]
    fn an_item_core_raises_names_the_vault_it_is_for() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        initialize(&tx).unwrap();
        tx.commit().unwrap();
        let describe = |thread: &str, context: Value| {
            db.execute(
                "INSERT INTO grimoire_tool_threads VALUES (?1, ?1, ?2, 0)",
                params![thread, context.to_string()],
            ).unwrap();
        };
        let named = |thread: &str, target: Value| {
            let mut request = json!({ "source": { "ref": target }, "deliverTo": { "target": target } });
            name_vault(&db, thread, None, &mut request).unwrap();
            assert_eq!(request["source"]["ref"], request["deliverTo"]["target"]);
            request["deliverTo"]["target"].clone()
        };
        let plain = json!({ "conversationId": "c" });
        assert_eq!(named("task", plain.clone()), plain, "Core was told of no vault");

        // A task's thread is described by Core alone, which knows of one vault.
        describe("task", json!({ "tools": [], "origin": { "providerId": "core" } }));
        describe("chat", json!({ "vaultName": "notebooks", "vaultId": "pc-1" }));
        let ours = json!({ "conversationId": "c", "vaultName": "notebooks", "vaultId": "pc-1" });
        assert_eq!(named("task", plain.clone()), ours);
        assert_eq!(named("chat", json!({ "conversationId": "c", "vaultName": "notebooks" })), ours);

        // With another that may be a second vault, only a thread's own description says which. The
        // same name without an id may be the same vault before an update, or another computer's.
        for (name, other) in [
            ("old", json!({ "vaultName": "notebooks" })),
            ("unnamed", json!({ "origin": { "providerId": "claude" } })),
            ("same name", json!({ "vaultName": "notebooks", "vaultId": "pc-2" })),
            ("elsewhere", json!({ "vaultName": "other", "vaultId": "pc-2" })),
        ] {
            describe(name, other);
            assert_eq!(named("task", plain.clone()), plain, "{name}");
            assert_eq!(named("chat", plain.clone()), ours, "{name}");
            db.execute("DELETE FROM grimoire_tool_threads WHERE thread_id = ?1", [name]).unwrap();
        }
        // What an item says already is kept.
        let theirs = json!({ "conversationId": "c", "vaultName": "notebooks", "vaultId": "pc-2" });
        assert_eq!(named("chat", theirs.clone()), theirs);
    }

    #[test]
    fn a_token_is_read_only_for_the_server_it_was_stored_with() {
        let directory = env::temp_dir().join(format!("grimoire-token-{}", random_hex(8).unwrap()));
        std::fs::create_dir(&directory).unwrap();
        let file = directory.join("wordstation.token");
        let read = |url: &str| {
            Server { endpoint: Endpoint::parse(url).unwrap(), token_file: file.clone() }.token().ok()
        };
        let stored = |url: &str, token: &str| StoredToken { endpoint: url.to_owned(), token: token.to_owned() };
        let (a, b, local) = ("https://a.example.com", "https://b.example.com", "http://127.0.0.1:3841");

        // A bare token is from when only this machine was served.
        std::fs::write(&file, "bare\n").unwrap();
        assert_eq!((read(local).as_deref(), read(a)), (Some("bare"), None));

        store_token(&file, &stored(a, "token-a")).unwrap();
        assert_eq!((read(a).as_deref(), read(b), read(local)), (Some("token-a"), None, None));

        // Stopped before the rename: B's token lies beside the file and A's is untouched.
        std::fs::write(file.with_extension("dead.tmp"), serde_json::to_string_pretty(&stored(b, "token-b")).unwrap()).unwrap();
        assert_eq!((read(a).as_deref(), read(b)), (Some("token-a"), None));
        // Stopped after it: B's token is B's, and going back to A does not send it there.
        std::fs::rename(file.with_extension("dead.tmp"), &file).unwrap();
        assert_eq!((read(a), read(b).as_deref(), read(local)), (None, Some("token-b"), None));

        // Damaged, or written for no server that can be read.
        for damaged in ["{", "{\"endpoint\": \"https://b.exam", "{ \"token\": \"token-b\" }", ""] {
            std::fs::write(&file, damaged).unwrap();
            assert_eq!((read(a), read(b), read(local)), (None, None, None), "{damaged}");
        }

        // A write that cannot finish reports it and leaves no token lying about.
        let blocked = directory.join("blocked");
        std::fs::create_dir_all(blocked.join("in-use")).unwrap();
        assert!(store_token(&blocked, &stored(a, "token-a")).is_err());
        assert!(std::fs::read_dir(&directory).unwrap().all(|entry| !entry.unwrap().file_name().to_string_lossy().ends_with(".tmp")));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn plain_http_stays_on_this_machine_and_https_goes_anywhere() {
        let taken = |url: &str| Endpoint::parse(url).map(|endpoint| endpoint.to_string());
        for (url, expected) in [
            ("http://127.0.0.1:3841/", "http://127.0.0.1:3841"),
            ("https://ws.example.ts.net/", "https://ws.example.ts.net"),
            ("https://WS.example.com:443", "https://ws.example.com"),
            ("https://ws.example.com:8443/inbox/", "https://ws.example.com:8443/inbox"),
        ] {
            assert_eq!(taken(url).as_deref(), Some(expected));
        }
        for url in [
            "http://ws.example.com:3841", "http://100.64.0.1:3841", "ftp://ws.example.com", "ws.example.com",
            "https://user:pass@ws.example.com", "https://ws.example.com/?a=b", "https://ws.example.com/#a", "https://",
        ] {
            assert_eq!(taken(url), None, "{url}");
        }
    }

    #[test]
    fn a_run_starts_the_tool_script_with_its_threads_key() {
        let script = Script {
            node: "node".to_owned(), script: "tools.cjs".to_owned(), connection_file: "c.json".to_owned(),
        };

        let server = script.server("key".to_owned());

        assert_eq!(server.name, "grimoire");
        assert_eq!(server.command, "node");
        assert_eq!(server.args, ["tools.cjs", "c.json", "key"]);
    }
}
