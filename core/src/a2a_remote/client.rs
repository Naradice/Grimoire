//! The A2A 1.0 HTTP+JSON client. Blocking: it is called from worker threads only.
//!
//! What a failure means decides what may be done next, so the errors say it: whether the request
//! certainly did not take effect (`NotSent`, `Refused`) or may have (`Unknown`).

use super::{Auth, RemoteAgent};
use reqwest::Url;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use std::time::Duration;

pub(crate) const PROTOCOL_VERSION: &str = "1.0";
const VERSION_HEADER: &str = "A2A-Version";
const BINDING: &str = "HTTP+JSON";
const CARD_PATH: &str = "/.well-known/agent-card.json";
const MAX_CARD_BYTES: u64 = 256 * 1024;
const MAX_BODY_BYTES: u64 = 8 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(10);
const REQUEST: Duration = Duration::from_secs(60);
/// How long one subscription is held before it is taken up again.
const STREAM: Duration = Duration::from_secs(600);
/// Secrets may only be named from variables that Core removes from every provider process.
const ENV_PREFIX: &str = "GRIMOIRE_CORE_A2A_";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CallError {
    /// The request never reached the agent.
    NotSent(String),
    /// The agent answered that it did not do it. `reason` is the A2A reason where one was given.
    Refused { status: u16, reason: String },
    /// It may or may not have happened.
    Unknown(String),
}

impl CallError {
    pub(crate) fn not_found(&self) -> bool {
        matches!(self, Self::Refused { reason, .. } if reason == "TASK_NOT_FOUND")
    }

    pub(crate) fn text(&self) -> String {
        match self {
            Self::NotSent(why) => format!("not reached: {why}"),
            Self::Refused { status, reason } => format!("refused: HTTP {status} {reason}"),
            Self::Unknown(why) => format!("unknown outcome: {why}"),
        }
    }
}

/// What Core asks of a remote agent. A trait so the rules above it can be tested without sockets.
pub(crate) trait Remote {
    /// The answer is A2A's `SendMessageResponse`: `{"task": ...}` or `{"message": ...}`.
    fn send(&self, agent: &RemoteAgent, message: &Value) -> Result<Value, CallError>;
    fn get(&self, agent: &RemoteAgent, task: &str) -> Result<Value, CallError>;
    /// The tasks of a context, for finding a task whose creation was never answered.
    fn list(&self, agent: &RemoteAgent, context: &str) -> Result<Value, CallError>;
    fn cancel(&self, agent: &RemoteAgent, task: &str) -> Result<Value, CallError>;
}

/// A URL Core is willing to call: `https`, or `http` to this machine, or `http` where a person said
/// so. No credentials in the URL.
pub(crate) fn checked_url(text: &str, allow_http: bool) -> Result<Url, &'static str> {
    let url = Url::parse(text).map_err(|_| "invalid_url")?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url_with_credentials");
    }
    let host = url.host_str().ok_or("invalid_url")?;
    let local = matches!(host, "127.0.0.1" | "[::1]" | "localhost");
    match url.scheme() {
        "https" => Ok(url),
        "http" if local || allow_http => Ok(url),
        "http" => Err("http_not_allowed"),
        _ => Err("invalid_url"),
    }
}

pub(crate) fn card_location(given: &str, allow_http: bool) -> Result<Url, &'static str> {
    let mut url = checked_url(given, allow_http)?;
    if !url.path().ends_with(".json") {
        let path = format!("{}{CARD_PATH}", url.path().trim_end_matches('/'));
        url.set_path(&path);
    }
    Ok(url)
}

/// What Core takes from an Agent Card.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Card {
    pub endpoint: String,
    pub tenant: Option<String>,
    pub streaming: bool,
}

pub(crate) fn read_card(card: &Value, allow_http: bool) -> Result<Card, &'static str> {
    let interface = card["supportedInterfaces"]
        .as_array()
        .ok_or("card_without_interfaces")?
        .iter()
        .find(|i| {
            i["protocolBinding"].as_str() == Some(BINDING)
                && i["protocolVersion"].as_str().is_some_and(|v| v == "1" || v.starts_with("1."))
        })
        .ok_or("card_without_http_json_1")?;
    let endpoint = interface["url"].as_str().ok_or("card_without_interfaces")?;
    checked_url(endpoint, allow_http)?;
    Ok(Card {
        endpoint: endpoint.trim_end_matches('/').to_owned(),
        tenant: interface["tenant"].as_str().filter(|t| !t.is_empty()).map(str::to_owned),
        streaming: card["capabilities"]["streaming"].as_bool() == Some(true),
    })
}

/// The secret a reference names. Read at each call, so it can be rotated, and never kept.
pub(crate) fn secret(reference: &str) -> Result<String, &'static str> {
    let value = if let Some(name) = reference.strip_prefix("env:") {
        if !name.to_ascii_uppercase().starts_with(ENV_PREFIX) {
            return Err("secret_variable_not_allowed");
        }
        std::env::var(name).map_err(|_| "secret_unavailable")?
    } else if let Some(path) = reference.strip_prefix("file:") {
        let path = std::path::Path::new(path);
        if !path.is_absolute() {
            return Err("secret_path_not_absolute");
        }
        let mut text = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(16 * 1024).read_to_string(&mut text))
            .map_err(|_| "secret_unavailable")?;
        text
    } else {
        return Err("secret_reference");
    };
    let value = value.trim();
    if value.is_empty() {
        return Err("secret_unavailable");
    }
    Ok(value.to_owned())
}

pub(crate) struct HttpRemote {
    client: Client,
}

impl HttpRemote {
    pub(crate) fn new() -> Result<Self, &'static str> {
        let client = Client::builder()
            .connect_timeout(CONNECT)
            .timeout(REQUEST)
            // A redirect would take the credential somewhere the person did not register.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("grimoire-core-a2a")
            .build()
            .map_err(|_| "http_client")?;
        Ok(Self { client })
    }

    fn authorized(&self, request: RequestBuilder, auth: Option<&Auth>) -> Result<RequestBuilder, CallError> {
        let unsent = |why: &str| CallError::NotSent(why.to_owned());
        let request = request.header(VERSION_HEADER, PROTOCOL_VERSION);
        let (name, value) = match auth {
            None => return Ok(request),
            Some(Auth::Bearer { secret: reference }) => {
                (AUTHORIZATION, format!("Bearer {}", secret(reference).map_err(unsent)?))
            }
            Some(Auth::Header { header, secret: reference }) => (
                HeaderName::from_bytes(header.as_bytes()).map_err(|_| unsent("auth_header"))?,
                secret(reference).map_err(unsent)?,
            ),
        };
        let mut value = HeaderValue::from_str(&value).map_err(|_| unsent("secret_value"))?;
        value.set_sensitive(true);
        Ok(request.header(name, value))
    }

    /// The card at `url`, with the credential if there is one.
    pub(crate) fn card(&self, url: Url, auth: Option<&Auth>) -> Result<Value, CallError> {
        let request = self.authorized(self.client.get(url).header(ACCEPT, "application/json"), auth)?;
        answer(request.send(), MAX_CARD_BYTES)
    }

    /// Follows a task's event stream, calling `event` for each event until the stream ends. What an
    /// event says is not used: it is a reason to read the task.
    pub(crate) fn subscribe(&self, agent: &RemoteAgent, task: &str, event: &mut dyn FnMut()) -> Result<(), CallError> {
        let url = self.url(agent, &["tasks", &format!("{task}:subscribe")])?;
        let request = self
            .client
            .post(url)
            .header(ACCEPT, "text/event-stream")
            .timeout(STREAM);
        let response = self
            .authorized(request, agent.auth.as_ref())?
            .send()
            .map_err(failed)?;
        if !response.status().is_success() {
            return Err(refused(response));
        }
        let mut reader = BufReader::new(response);
        let mut line = String::new();
        loop {
            line.clear();
            let read = (&mut reader)
                .take(MAX_BODY_BYTES)
                .read_line(&mut line)
                .map_err(|e| CallError::Unknown(e.kind().to_string()))?;
            if read == 0 {
                return Ok(());
            }
            if line.starts_with("data:") {
                event();
            }
        }
    }

    /// The endpoint with more path segments, each encoded as one segment.
    fn url(&self, agent: &RemoteAgent, segments: &[&str]) -> Result<Url, CallError> {
        let unsent = |why: &str| CallError::NotSent(why.to_owned());
        let mut url = checked_url(&agent.endpoint_url, agent.allow_http).map_err(unsent)?;
        {
            let mut path = url.path_segments_mut().map_err(|()| unsent("invalid_url"))?;
            path.pop_if_empty();
            if let Some(tenant) = &agent.tenant {
                path.push(tenant);
            }
            for segment in segments {
                if matches!(*segment, "" | "." | "..") {
                    return Err(unsent("invalid_path"));
                }
                path.push(segment);
            }
        }
        Ok(url)
    }

    fn post(&self, agent: &RemoteAgent, url: Url, body: &Value) -> Result<Value, CallError> {
        let request = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string());
        answer(self.authorized(request, agent.auth.as_ref())?.send(), MAX_BODY_BYTES)
    }

    fn read(&self, agent: &RemoteAgent, url: Url) -> Result<Value, CallError> {
        answer(self.authorized(self.client.get(url), agent.auth.as_ref())?.send(), MAX_BODY_BYTES)
    }
}

impl Remote for HttpRemote {
    fn send(&self, agent: &RemoteAgent, message: &Value) -> Result<Value, CallError> {
        let url = self.url(agent, &["message:send"])?;
        self.post(agent, url, &json!({ "message": message, "configuration": { "returnImmediately": true } }))
    }

    fn get(&self, agent: &RemoteAgent, task: &str) -> Result<Value, CallError> {
        let mut url = self.url(agent, &["tasks", task])?;
        url.query_pairs_mut().append_pair("historyLength", "50");
        self.read(agent, url)
    }

    fn list(&self, agent: &RemoteAgent, context: &str) -> Result<Value, CallError> {
        let mut url = self.url(agent, &["tasks"])?;
        url.query_pairs_mut().append_pair("contextId", context).append_pair("historyLength", "50").append_pair("pageSize", "100");
        self.read(agent, url)
    }

    fn cancel(&self, agent: &RemoteAgent, task: &str) -> Result<Value, CallError> {
        let url = self.url(agent, &["tasks", &format!("{task}:cancel")])?;
        self.post(agent, url, &json!({}))
    }
}

fn failed(error: reqwest::Error) -> CallError {
    // The URL is left out: it can name things nobody needs in a log.
    let text = error.without_url().to_string();
    if text.is_empty() { CallError::Unknown("request failed".to_owned()) } else { CallError::Unknown(text) }
}

fn refused(response: Response) -> CallError {
    let status = response.status().as_u16();
    let mut text = String::new();
    let _ = response.take(64 * 1024).read_to_string(&mut text);
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    // The A2A reason (an `ErrorInfo` detail), else the status.
    let reason = body["error"]["details"]
        .as_array()
        .and_then(|details| details.iter().find_map(|d| d["reason"].as_str()))
        .or_else(|| body["error"]["status"].as_str())
        .unwrap_or_default();
    // Bounded and plain: it is another system's text and ends up in a task.
    let reason: String = reason.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').take(64).collect();
    of_status(status, reason)
}

/// What an error status says about the request. A time-out, too early or too many requests may come
/// from anything on the way and do not prove the request was not taken.
pub(crate) fn of_status(status: u16, reason: String) -> CallError {
    match status {
        408 | 425 | 429 => CallError::Unknown(format!("HTTP {status}")),
        // A server, or a proxy before it, that failed says nothing about what was done.
        500.. => CallError::Unknown(format!("HTTP {status}")),
        _ => CallError::Refused { status, reason },
    }
}

fn answer(sent: Result<Response, reqwest::Error>, limit: u64) -> Result<Value, CallError> {
    let response = match sent {
        Ok(response) => response,
        // Nothing left this machine.
        Err(error) if error.is_connect() || error.is_builder() => {
            return Err(CallError::NotSent(error.without_url().to_string()));
        }
        Err(error) => return Err(failed(error)),
    };
    if !response.status().is_success() {
        return Err(refused(response));
    }
    let mut body = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|e| CallError::Unknown(e.kind().to_string()))?;
    if body.len() as u64 > limit {
        return Err(CallError::Unknown("answer_too_large".to_owned()));
    }
    serde_json::from_slice(&body).map_err(|_| CallError::Unknown("answer_not_json".to_owned()))
}
