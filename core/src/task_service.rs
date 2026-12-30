//! The Task service as Core sees it (`core/docs/task-service.md`): its configuration file, and the
//! proxy that offers its tools on threads Core runs. The holds and wakes it asks for are in
//! `task_waits`.
//!
//! The configuration is read afresh each time: the service's `setup` may write it while Core runs.

use crate::inbox_tools::{self, blocking, internal};
use crate::AppState;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(crate) const FILE_NAME: &str = "task-service.json";

/// A refused loopback connection takes about two seconds on Windows; either way nothing was sent.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Long enough for a tool that reads GitHub several times, and under the tool script's own limit, so
/// that Core is the one that says the outcome is unknown.
const CALL_TIMEOUT: Duration = Duration::from_secs(90);
const LIST_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
const TOOLS_SETTING: &str = "task_service_tools";
const MAX_TOOLS: usize = 32;

pub(crate) struct Config {
    pub(crate) address: SocketAddr,
    pub(crate) tool_token: String,
    pub(crate) core_token: String,
}

/// Where the configuration would be. Without the file the feature is off.
pub(crate) struct TaskService {
    file: PathBuf,
}

impl TaskService {
    pub(crate) fn new(directory: &std::path::Path) -> Self {
        Self { file: directory.join(FILE_NAME) }
    }

    pub(crate) fn config(&self) -> Option<Config> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct File {
            url: String,
            tool_token: String,
            core_token: String,
        }
        let text = std::fs::read_to_string(&self.file).ok()?;
        let file: File = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let token = |text: &str| !text.is_empty() && text.len() <= 512 && text.bytes().all(|b| b.is_ascii_graphic());
        if !token(&file.tool_token) || !token(&file.core_token) {
            return None;
        }
        Some(Config {
            address: inbox_tools::parse_address(&file.url)?,
            tool_token: file.tool_token,
            core_token: file.core_token,
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Tool {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    input_schema: Value,
    /// A tool that does not say is one that changes something.
    #[serde(default)]
    read_only: bool,
    /// The report of an attempt: a narrow state update kept by the service, which an attempt that
    /// may change nothing can still make.
    #[serde(default)]
    attempt_report: bool,
}

/// Why no usable answer came back.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// Nothing was sent.
    NotSent,
    /// The request may have been acted on.
    Unknown,
}

/// One request, keeping apart what never left from what left and was not answered.
pub(crate) fn exchange(
    address: SocketAddr, method: &str, path: &str, token: &str, body: &str, limit: Duration,
) -> Result<(u16, Option<Value>), Failure> {
    exchange_with_wait(address, method, path, token, body, limit).map(|(status, body, _)| (status, body))
}

/// The status, the JSON body and the seconds of a `Retry-After`.
pub(crate) type Answered = (u16, Option<Value>, Option<u64>);

/// `exchange`, for a caller that waits as long as it is asked to.
pub(crate) fn exchange_with_wait(
    address: SocketAddr, method: &str, path: &str, token: &str, body: &str, limit: Duration,
) -> Result<Answered, Failure> {
    let deadline = Instant::now() + limit;
    let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).map_err(|_| Failure::NotSent)?;
    stream.set_write_timeout(Some(limit)).map_err(|_| Failure::NotSent)?;
    // In one write, so that a server that reads once has read all of it.
    let request = format!(
        "{method} {path} HTTP/1.0\r\nHost: {address}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    );
    stream.write_all(request.as_bytes()).map_err(|_| Failure::Unknown)?;
    let mut response = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if let Some(found) = complete(&response, false) {
            return Ok(found);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || response.len() > MAX_RESPONSE_BYTES {
            return Err(Failure::Unknown);
        }
        stream.set_read_timeout(Some(left)).map_err(|_| Failure::Unknown)?;
        match stream.read(&mut chunk) {
            Ok(0) => return complete(&response, true).ok_or(Failure::Unknown),
            Ok(read) => response.extend_from_slice(&chunk[..read]),
            Err(_) => return Err(Failure::Unknown),
        }
    }
}

/// The status and JSON body, once all of it is here. Without a length, the end of the connection
/// ends the body.
fn complete(response: &[u8], closed: bool) -> Option<Answered> {
    let split = response.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&response[..split]);
    let status: u16 = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = &response[split + 4..];
    let length: Option<usize> = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().ok())?
    });
    // Only the form in seconds; a date is not read.
    let wait = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("retry-after").then(|| value.trim().parse().ok())?
    });
    match length {
        Some(length) if body.len() >= length => Some((status, serde_json::from_slice(&body[..length]).ok(), wait)),
        None if closed => Some((status, serde_json::from_slice(body).ok(), wait)),
        _ => None,
    }
}

fn usable(tool: &Tool) -> bool {
    !tool.name.is_empty()
        && tool.name.len() <= 64
        && tool.name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The tools as the service lists them now, else as it last did.
fn tools(state: &AppState, config: &Config) -> rusqlite::Result<Vec<Tool>> {
    #[derive(Deserialize)]
    struct Listed {
        tools: Vec<Tool>,
    }
    if let Ok((200, Some(body))) =
        exchange(config.address, "GET", "/core/tools", &config.tool_token, "", LIST_TIMEOUT)
        && let Ok(listed) = serde_json::from_value::<Listed>(body)
    {
        let kept: Vec<Tool> = listed.tools.into_iter().filter(usable).take(MAX_TOOLS).collect();
        let text = serde_json::to_string(&kept).map_err(|_| rusqlite::Error::InvalidQuery)?;
        state.runs.keep_setting(TOOLS_SETTING, &text)?;
        return Ok(kept);
    }
    cached(state)
}

fn cached(state: &AppState) -> rusqlite::Result<Vec<Tool>> {
    Ok(state.runs.setting(TOOLS_SETTING)?.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())
}

/// The permission mode of the run now calling: the thread's live run, else its last one.
fn calling_mode(state: &AppState, thread: &str) -> rusqlite::Result<Option<String>> {
    state.runs.with_transaction(|tx| {
        let mode: Option<Option<String>> = tx
            .query_row(
                "SELECT permission_mode FROM runs WHERE thread_id = ?1
                  ORDER BY status IN ('queued', 'running') DESC, rowid DESC LIMIT 1",
                [thread],
                |r| r.get(0),
            )
            .optional()?;
        Ok::<_, rusqlite::Error>((mode.flatten(), Vec::new()))
    })
}

/// Core's own finding, whatever the service marked: the caller's task is an attempt.
fn calls_from_attempt(state: &AppState, thread: &str) -> rusqlite::Result<bool> {
    let Some(task) = crate::task_waits::task_of_thread(&state.runs, thread)? else { return Ok(false) };
    state.runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((crate::attempts::is_attempt(tx, &task)?, Vec::new())))
}

fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({ "error": { "code": code, "message": message } }))).into_response()
}

fn off() -> Response {
    refusal(StatusCode::NOT_FOUND, "task_service_off", "No Task service is set up.")
}

/// The routes the tool script calls, behind a thread's key.
pub(crate) fn tool_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/tools/service/tools", get(list_tools))
        .route("/tools/service/call/{name}", post(call_tool))
}

async fn list_tools(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    blocking(move || {
        inbox_tools::thread_of_key(&state, &headers)?;
        let found = match state.task_service.config() {
            Some(config) => tools(&state, &config).map_err(internal)?,
            None => Vec::new(),
        };
        Ok(Json(json!({ "tools": found })))
    })
    .await
}

#[derive(Deserialize)]
struct Call {
    #[serde(default)]
    arguments: Value,
}

async fn call_tool(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    Json(call): Json<Call>,
) -> Result<Response, StatusCode> {
    blocking(move || {
        let thread = inbox_tools::thread_of_key(&state, &headers)?;
        proxy(&state, &thread, &name, call.arguments).map_err(internal)
    })
    .await
}

/// Calls one tool of the service for `thread`. Who calls is Core's to say; the arguments are
/// nested apart from it, so nothing in them can.
fn proxy(state: &AppState, thread: &str, name: &str, arguments: Value) -> rusqlite::Result<Response> {
    let Some(config) = state.task_service.config() else { return Ok(off()) };
    let mut tool = cached(state)?.into_iter().find(|tool| tool.name == name);
    if tool.is_none() {
        tool = tools(state, &config)?.into_iter().find(|tool| tool.name == name);
    }
    let Some(tool) = tool else {
        return Ok(refusal(StatusCode::NOT_FOUND, "unknown_tool", "The Task service offers no such tool."));
    };
    // Unknown is refused as well: nothing is changed on a guess.
    let reports = tool.attempt_report && calls_from_attempt(state, thread)?;
    if !tool.read_only
        && !reports
        && calling_mode(state, thread)?.is_none_or(|mode| matches!(mode.as_str(), "plan" | "read_only"))
    {
        return Ok(refusal(
            StatusCode::FORBIDDEN,
            "permission_mode",
            "This tool changes something, which this thread's permission mode does not allow.",
        ));
    }
    let agent = state.runs.thread_agent(thread)?;
    let task = crate::task_waits::task_of_thread(&state.runs, thread)?;
    let body = json!({
        "arguments": if arguments.is_null() { json!({}) } else { arguments },
        "caller": { "threadId": thread, "agentId": agent, "a2aTaskId": task },
    });
    let answer = exchange(
        config.address, "POST", &format!("/core/tools/{name}"), &config.tool_token, &body.to_string(), CALL_TIMEOUT,
    );
    let unknown = || {
        refusal(
            StatusCode::BAD_GATEWAY,
            "task_service_unknown",
            "The outcome is unknown; call list_waits or repeat the same call, it is idempotent.",
        )
    };
    Ok(match answer {
        Err(Failure::NotSent) => refusal(
            StatusCode::BAD_GATEWAY,
            "task_service_unreachable",
            "The Task service could not be reached: nothing was registered; you are not waiting.",
        ),
        Err(Failure::Unknown) => unknown(),
        Ok((status, body)) => {
            let body = body.unwrap_or(Value::Null);
            if status == 200 {
                match body.get("result") {
                    Some(result) => Json(json!({ "result": result })).into_response(),
                    None => unknown(),
                }
            } else if let Some(code) = body["error"]["code"].as_str() {
                refusal(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    code,
                    body["error"]["message"].as_str().unwrap_or_default(),
                )
            } else if (400..500).contains(&status) {
                refusal(
                    StatusCode::BAD_GATEWAY,
                    "task_service_refused",
                    &format!("The Task service refused the request (HTTP {status}): nothing was registered."),
                )
            } else {
                unknown()
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn answering(response: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => request.extend_from_slice(&chunk[..read]),
                }
            }
            let _ = stream.write_all(response.as_bytes());
        });
        address
    }

    fn get(address: SocketAddr) -> Result<(u16, Option<Value>), Failure> {
        exchange(address, "GET", "/x", "t", "", Duration::from_secs(5))
    }

    #[test]
    fn a_refused_connection_was_never_sent_and_a_dropped_one_is_unknown() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        assert_eq!(get(closed), Err(Failure::NotSent));

        assert_eq!(get(answering("")), Err(Failure::Unknown));
        assert_eq!(get(answering("HTTP/1.1 200 OK\r\nContent-Length: 40\r\n\r\n{\"res")), Err(Failure::Unknown));
        assert_eq!(
            get(answering("HTTP/1.1 200 OK\r\nContent-Length: 12\r\n\r\n{\"result\":1}")),
            Ok((200, Some(json!({ "result": 1 })))),
        );
        assert_eq!(get(answering("HTTP/1.1 502 Bad Gateway\r\n\r\n")), Ok((502, None)));
    }
}
