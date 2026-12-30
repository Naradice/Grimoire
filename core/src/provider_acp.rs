use crate::provider_acp_session::{AcpSession, SYNTHETIC_ACP_SESSION_ARG, Silences};
use crate::provider_session::LiveSession;
use crate::project_launch::ProjectLaunch;
use crate::process_ownership::{self, TERMINATE_TIMEOUT};
use crate::provider::{
    Decision, DecisionOption, FailureKind, PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities,
    ProviderEvent, ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

pub(crate) const SYNTHETIC_ACP_PROVIDER_ARG: &str = "--synthetic-acp-provider";

pub(crate) struct AcpAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    working_dir: Option<PathBuf>,
    capabilities: ProviderCapabilities,
}

impl AcpAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "acp-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_ACP_PROVIDER_ARG.to_owned()],
            working_dir: None,
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::Acp,
                auth_verified: true,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                supports_background_tasks: false,
                allowed_permission_modes: vec![
                    PermissionMode::ReadOnly,
                    PermissionMode::WorkspaceWrite,
                    PermissionMode::ApprovalRequired,
                ],
            },
        }
    }

    pub(crate) fn real_cli(
        id: impl Into<String>,
        executable: PathBuf,
        args: Vec<String>,
        working_dir: PathBuf,
    ) -> Self {
        Self {
            id: id.into(),
            executable: Some(executable),
            args,
            working_dir: Some(working_dir),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::Acp,
                auth_verified: true,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                supports_background_tasks: true,
                allowed_permission_modes: vec![
                    PermissionMode::ReadOnly,
                    PermissionMode::WorkspaceWrite,
                    PermissionMode::ApprovalRequired,
                    PermissionMode::FullAccess,
                ],
            },
        }
    }

    /// A synthetic agent that keeps its session while a command runs.
    pub(crate) fn synthetic_session() -> Self {
        let mut adapter = Self::synthetic();
        adapter.id = "acp-session-synthetic".to_owned();
        adapter.args = vec![SYNTHETIC_ACP_SESSION_ARG.to_owned()];
        adapter.capabilities.supports_background_tasks = true;
        adapter
    }

    fn is_real_cli(&self) -> bool {
        self.executable.is_some()
    }

    fn resolve_executable(&self) -> io::Result<PathBuf> {
        match &self.executable {
            Some(path) => Ok(path.clone()),
            None => env::current_exe(),
        }
    }
}

impl ProviderAdapter for AcpAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    fn open_session(&self, project: Option<&ProjectLaunch>) -> Option<io::Result<Arc<dyn LiveSession>>> {
        if !self.capabilities.supports_background_tasks {
            return None;
        }
        // The synthetic agent is quick, so its silences are short.
        let silences = if self.is_real_cli() {
            Silences::AGENT
        } else {
            Silences {
                settled: Duration::from_millis(300),
                unanswered: Duration::from_millis(600),
                stalled: Duration::from_secs(5),
            }
        };
        let opened = self.resolve_executable().and_then(|exe| {
            AcpSession::open(
                &exe,
                &self.args,
                project.map(|project| project.working_dir.clone()).or_else(|| self.working_dir.clone()),
                silences,
            )
        });
        Some(opened.map(|session| Arc::new(session) as Arc<dyn LiveSession>))
    }

    fn execute(&self, request: ProviderRunRequest, sink: &dyn ProviderSink) {
        let exe = match self.resolve_executable() {
            Ok(exe) => exe,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not resolve ACP executable: {err}"),
                });
                return;
            }
        };

        let spawned = match process_ownership::spawn_owned_stdio_process(
            &exe,
            &self.args,
            request.working_dir(self.working_dir.as_deref()),
        ) {
            Ok(proc) => proc,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not spawn ACP provider: {err}"),
                });
                return;
            }
        };

        let control = spawned.control;
        sink.on_process_started(control.clone());

        let mut writer = spawned.stdin;
        let mut reader = BufReader::new(spawned.stdout);

        let result = run_acp_session(
            &request,
            request.working_dir(self.working_dir.as_deref()),
            self.is_real_cli(),
            &mut writer,
            &mut reader,
            sink,
        );
        drop(writer);
        drop(reader);

        if sink.is_cancelled() {
            control.terminate_and_reap(TERMINATE_TIMEOUT);
            return;
        }

        match result {
            Ok((session_id, output)) => {
                let exit_code = control.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                match exit_code {
                    Some(0) | None => {
                        sink.on_event(ProviderEvent::Completed {
                            session_id: Some(session_id),
                            output,
                        });
                    }
                    Some(code) => {
                        sink.on_event(ProviderEvent::Failed {
                            kind: FailureKind::ProcessCrashed,
                            message: format!("ACP provider exited with non-zero status {code}."),
                        });
                    }
                }
            }
            Err(AcpError::Cancelled) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
            Err(AcpError::PermissionDenied(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::PermissionDenied,
                    message,
                });
            }
            Err(AcpError::UnexpectedEof) => {
                let exit_code = control.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                let message = match exit_code {
                    Some(code) => format!("ACP provider crashed with exit code {code}."),
                    None => "ACP provider terminated unexpectedly.".to_owned(),
                };
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProcessCrashed,
                    message,
                });
            }
            Err(AcpError::Protocol(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message,
                });
            }
        }
    }
}

pub(crate) enum AcpError {
    Cancelled,
    PermissionDenied(String),
    UnexpectedEof,
    Protocol(String),
}

fn send_json_line(writer: &mut impl Write, payload: &Value, sink: &dyn ProviderSink) -> Result<(), AcpError> {
    if sink.is_cancelled() {
        return Err(AcpError::Cancelled);
    }
    let line = payload.to_string();
    if writeln!(writer, "{line}").is_err() || writer.flush().is_err() {
        if sink.is_cancelled() {
            return Err(AcpError::Cancelled);
        }
        return Err(AcpError::UnexpectedEof);
    }
    Ok(())
}

fn read_json_line(reader: &mut impl BufRead, sink: &dyn ProviderSink) -> Result<Value, AcpError> {
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                return if sink.is_cancelled() {
                    Err(AcpError::Cancelled)
                } else {
                    Err(AcpError::UnexpectedEof)
                };
            }
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                return serde_json::from_str::<Value>(trimmed)
                    .map_err(|err| AcpError::Protocol(format!("Invalid ACP JSON frame: {err}")));
            }
            Err(_) => {
                return if sink.is_cancelled() {
                    Err(AcpError::Cancelled)
                } else {
                    Err(AcpError::UnexpectedEof)
                };
            }
        }
    }
}

fn extract_session_update_delta(params: &Value) -> Option<&str> {
    if let Some(delta) = params["delta"].as_str() {
        return Some(delta);
    }
    let update = params.get("update")?;
    if update["sessionUpdate"].as_str() == Some("agent_message_chunk")
        && update["content"]["type"].as_str() == Some("text")
    {
        return update["content"]["text"].as_str();
    }
    None
}

/// What the fixture asks permission for. `[no-details]` asks without saying what; `[then-another]` asks
/// for something else once it is told that the first was refused.
fn synthetic_tool_call(prompt: &str) -> Value {
    if prompt.contains("[no-details]") {
        return json!({ "title": "synthetic write" });
    }
    let other = prompt.contains("[then-another]") && prompt.contains("A person refused these operations");
    let file = if other { "other.md" } else { "synthetic.md" };
    json!({ "title": "synthetic write", "kind": "edit", "rawInput": { "file_path": file } })
}

pub(crate) fn handle_server_message(
    msg: &Value,
    request: &ProviderRunRequest,
    is_real_cli: bool,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
    output: Option<&mut String>,
) -> Result<bool, AcpError> {
    let Some(method) = msg["method"].as_str() else {
        return Ok(false);
    };
    match method {
        "session/update" | "sessionUpdate" => {
            if let (Some(output), Some(delta)) = (output, extract_session_update_delta(&msg["params"])) {
                if !delta.is_empty() {
                    output.push_str(delta);
                    sink.on_event(ProviderEvent::Delta {
                        text: delta.to_owned(),
                    });
                }
            }
        }
        "session/request_permission" | "requestPermission" => {
            let ask = match request.permission_mode {
                PermissionMode::ApprovalRequired => true,
                PermissionMode::WorkspaceWrite => is_real_cli,
                PermissionMode::Plan | PermissionMode::ReadOnly | PermissionMode::FullAccess => false,
            };
            if is_real_cli && request.permission_mode == PermissionMode::FullAccess {
                allow_permission(msg, writer, sink)?;
                return Ok(true);
            }
            // Grimoire's own tools reach the person through the inbox already, so one call is allowed
            // where that is offered. Never for all time: without it the request goes the ordinary way.
            if is_grimoire_tool(&msg["params"]["toolCall"])
                && let Some(once) = sole_option(&msg["params"]["options"], "allow_once")
            {
                select_option(msg, once, writer, sink)?;
                return Ok(true);
            }
            if ask {
                let place = request.project.as_ref().map(|project| project.working_dir.as_path());
                relay_permission(msg, place, writer, sink)?;
                return Ok(true);
            }
            if is_real_cli {
                if let Some(req_id) = msg.get("id").filter(|id| !id.is_null()) {
                    let _ = send_json_line(
                        writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": { "outcome": { "outcome": "cancelled" } }
                        }),
                        sink,
                    );
                }
                let action = msg["params"]["toolCall"]["title"]
                    .as_str()
                    .or_else(|| msg["params"]["toolCall"]["kind"].as_str())
                    .or_else(|| msg["params"]["action"].as_str())
                    .unwrap_or("unknown");
                return Err(AcpError::PermissionDenied(format!(
                    "ACP permission request for '{action}' denied fail-closed under {} mode.",
                    request.permission_mode.as_str()
                )));
            }
            let action = msg["params"]["action"].as_str().unwrap_or("unknown");
            if request.permission_mode == PermissionMode::ReadOnly && action != "read" {
                return Err(AcpError::PermissionDenied(format!(
                    "Action '{action}' denied under read_only permission mode."
                )));
            }
        }
        _ => {
            if let Some(req_id) = msg.get("id").filter(|id| !id.is_null()) {
                let _ = send_json_line(
                    writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": req_id,
                        "error": {
                            "code": -32601,
                            "message": format!("Unsupported client method '{method}'")
                        }
                    }),
                    sink,
                );
            }
        }
    }
    Ok(true)
}

/// Puts an ACP permission request in the Human Inbox and returns the chosen option
/// to the session that asked.
/// Whether Antigravity is asking about a tool of the `grimoire` MCP server. The
/// server name is Antigravity's own field, beside the arguments the model wrote.
fn is_grimoire_tool(tool_call: &Value) -> bool {
    tool_call["rawInput"]["ServerName"].as_str().is_some_and(crate::inbox_tools::is_grimoire_server)
        && tool_call["title"].as_str().is_some_and(|title| title.starts_with("MCP Tool "))
}

/// Answers a permission request without asking, for this call only when offered.
fn allow_permission(
    msg: &Value,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
) -> Result<(), AcpError> {
    let offered = || msg["params"]["options"].as_array().into_iter().flatten();
    let option = offered()
        .find(|option| option["kind"] == "allow_once")
        .or_else(|| offered().find(|option| {
            option["kind"].as_str().is_some_and(|kind| kind.starts_with("allow"))
        }))
        .and_then(|option| option["optionId"].as_str())
        .unwrap_or("allow");
    select_option(msg, option, writer, sink)
}

fn select_option(
    msg: &Value,
    option: &str,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
) -> Result<(), AcpError> {
    send_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": msg["id"],
            "result": { "outcome": { "outcome": "selected", "optionId": option } }
        }),
        sink,
    )
}

/// Whether everything offered under `id` is of `kind`. A provider resolves the id its own way.
fn only_means(offered: &Value, id: &str, kind: &str) -> bool {
    offered.as_array().into_iter().flatten().filter(|option| option["optionId"] == id).all(|option| option["kind"] == kind)
}

/// The first option of `kind` whose id means nothing else.
fn sole_option<'a>(offered: &'a Value, kind: &str) -> Option<&'a str> {
    offered
        .as_array()
        .into_iter()
        .flatten()
        .filter(|option| option["kind"] == kind)
        .filter_map(|option| option["optionId"].as_str())
        .find(|id| only_means(offered, id, kind))
}

/// The options offered, as the person sees them. A refusal's reach is read from its kind alone; where
/// the names and the kinds of a request disagree, or a name is offered twice, no reach is taken from it.
fn permission_options(offered: &Value) -> Vec<DecisionOption> {
    let all = offered;
    let offered: Vec<(&str, &str, &Value)> = offered
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| Some((option["optionId"].as_str()?, option["kind"].as_str().unwrap_or(""), option)))
        .collect();
    let mut names = std::collections::HashSet::new();
    let unclear = offered.iter().any(|(id, kind, _)| {
        let id = id.to_ascii_lowercase();
        let says_no = id.starts_with("deny") || id.starts_with("reject");
        (id.starts_with("allow") && kind.starts_with("reject")) || (says_no && kind.starts_with("allow")) || !names.insert(id)
    });
    offered
        .into_iter()
        .map(|(id, kind, option)| DecisionOption {
            id: id.to_owned(),
            label: option["name"].as_str().unwrap_or(id).to_owned(),
            refuses: kind.starts_with("reject"),
            ambiguous: !only_means(all, id, kind),
            scope: match kind {
                "reject_once" if !unclear => Some("once"),
                "reject_always" if !unclear => Some("always"),
                _ => None,
            },
        })
        .collect()
}

/// What tells this operation from another: a command that is run, or a file that is changed. A tool that
/// only a title or a general kind names cannot be told apart from another, so it is asked every time.
/// The title is compared with the rest, never shown.
fn operation_of(call: &Value) -> Option<(&str, Value)> {
    let kind = call["kind"].as_str()?;
    let mut input = call["rawInput"].as_object()?.clone();
    let named: &[&str] = match kind {
        "execute" => {
            // The agent's own words about a command, which differ each time it asks.
            input.remove("description");
            &["command"]
        }
        "edit" | "delete" | "move" => &["file_path", "filePath", "path"],
        _ => return None,
    };
    let told = named.iter().any(|name| input.get(*name).is_some_and(Decision::says_something));
    told.then(|| (kind, json!([call["title"], input, call["locations"]])))
}

fn relay_permission(
    msg: &Value,
    place: Option<&std::path::Path>,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
) -> Result<(), AcpError> {
    let params = &msg["params"];
    // Nobody answers in an attempt. A list of commands is not offered for these providers.
    if sink.unattended().is_some() {
        // By what an option is, never by its name, never one that lasts, and only an id that means that.
        let outcome = match sole_option(&params["options"], "reject_once") {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        return send_json_line(
            writer,
            &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": { "outcome": outcome } }),
            sink,
        );
    }
    let action = params["toolCall"]["title"]
        .as_str()
        .or_else(|| params["toolCall"]["kind"].as_str())
        .or_else(|| params["action"].as_str())
        .unwrap_or("unknown");
    let mut question = format!("Allow this action? {action}");
    if let Some(input) = params["toolCall"].get("rawInput").filter(|input| !input.is_null()) {
        question.push_str(&format!("\n{input}"));
    }
    // Never the title: agents put the command itself there.
    let mut decision = Decision::approval(question)
        .about("tool call", params["toolCall"]["kind"].as_str().and_then(crate::provider::tool_name));
    let offered = permission_options(&params["options"]);
    if !offered.is_empty() {
        decision.options = offered.clone();
    }
    // With nothing offered there is no option to give again in the person's place.
    let operation = operation_of(&params["toolCall"]).filter(|_| !offered.is_empty());
    if let Some((kind, target)) = operation {
        decision = decision.of("acp", kind, place, &target);
    }
    let unsendable: Vec<String> =
        decision.options.iter().filter(|option| option.ambiguous).map(|option| option.id.clone()).collect();
    let answer = sink.request_decision(decision).ok_or(AcpError::Cancelled)?;
    let sendable = !unsendable.contains(&answer.value);
    let outcome = match sendable {
        true => json!({ "outcome": "selected", "optionId": answer.value }),
        false => json!({ "outcome": "cancelled" }),
    };
    let sent = send_json_line(writer, &json!({ "jsonrpc": "2.0", "id": msg["id"], "result": { "outcome": outcome } }), sink);
    sink.answer_delivered(&answer, sendable && sent.is_ok());
    sent
}

pub(crate) fn acp_mcp_servers(request: &ProviderRunRequest) -> Value {
    request
        .mcp_servers
        .iter()
        // The ACP providers Core runs take stdio servers only.
        .filter(|server| !server.is_remote())
        .map(|server| {
            json!({
                "name": server.name,
                "command": server.command,
                "args": server.args,
                "env": server.env.iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect()
}

fn read_rpc_response(
    expected_id: i64,
    request: &ProviderRunRequest,
    is_real_cli: bool,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
    mut output: Option<&mut String>,
) -> Result<Value, AcpError> {
    loop {
        let msg = read_json_line(reader, sink)?;
        if handle_server_message(&msg, request, is_real_cli, writer, sink, output.as_deref_mut())? {
            continue;
        }
        if msg["id"].as_i64() == Some(expected_id) {
            return Ok(msg);
        }
    }
}

fn run_acp_session(
    request: &ProviderRunRequest,
    working_dir: Option<&Path>,
    is_real_cli: bool,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(String, String), AcpError> {
    let mut output = String::new();

    // 1. initialize
    send_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": { "name": "grimoire-core", "version": "0.1.0" }
            }
        }),
        sink,
    )?;
    let init_resp = read_rpc_response(1, request, is_real_cli, writer, reader, sink, None)?;
    if init_resp.get("result").is_none() {
        return Err(check_rpc_error(&init_resp, "ACP initialize failed"));
    }

    // 2. session/new or session/load (with session/resume fallback)
    let session_id = if is_real_cli {
        let cwd_str = working_dir
            .and_then(|dir| dir.to_str())
            .ok_or_else(|| AcpError::Protocol("Missing valid UTF-8 working_dir for ACP session.".to_owned()))?;
        match &request.resume_session_id {
            Some(requested_id) => {
                send_json_line(
                    writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/load",
                        "params": {
                            "sessionId": requested_id,
                            "cwd": cwd_str,
                            "mcpServers": acp_mcp_servers(request)
                        }
                    }),
                    sink,
                )?;
                // ACP emits historical message chunks during load. Only the new prompt
                // contributes to this run's stream and persisted output.
                let load_resp = read_rpc_response(2, request, is_real_cli, writer, reader, sink, None)?;
                if load_resp["error"]["code"].as_i64() == Some(-32601) {
                    send_json_line(
                        writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 20,
                            "method": "session/resume",
                            "params": {
                                "sessionId": requested_id,
                                "cwd": cwd_str,
                                "mcpServers": acp_mcp_servers(request)
                            }
                        }),
                        sink,
                    )?;
                    let resume_resp = read_rpc_response(
                        20,
                        request,
                        is_real_cli,
                        writer,
                        reader,
                        sink,
                        None,
                    )?;
                    if resume_resp.get("error").is_some() || resume_resp.get("result").is_none() {
                        return Err(check_rpc_error(&resume_resp, "ACP session/resume failed"));
                    }
                    resume_resp["result"]["sessionId"]
                        .as_str()
                        .unwrap_or(requested_id)
                        .to_owned()
                } else if load_resp.get("error").is_some() || load_resp.get("result").is_none() {
                    return Err(check_rpc_error(&load_resp, "ACP session/load failed"));
                } else {
                    load_resp["result"]["sessionId"]
                        .as_str()
                        .unwrap_or(requested_id)
                        .to_owned()
                }
            }
            None => {
                send_json_line(
                    writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/new",
                        "params": {
                            "cwd": cwd_str,
                            "mcpServers": acp_mcp_servers(request)
                        }
                    }),
                    sink,
                )?;
                let session_resp =
                    read_rpc_response(2, request, is_real_cli, writer, reader, sink, None)?;
                session_resp["result"]["sessionId"]
                    .as_str()
                    .ok_or_else(|| {
                        check_rpc_error(&session_resp, "ACP session/new response missing sessionId")
                    })?
                    .to_owned()
            }
        }
    } else {
        let session_req = match &request.resume_session_id {
            Some(session_id) => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/resume",
                "params": {
                    "sessionId": session_id,
                    "threadId": request.thread_id,
                    "runId": request.run_id,
                    "permissionMode": request.permission_mode.as_str()
                }
            }),
            None => json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": {
                    "threadId": request.thread_id,
                    "runId": request.run_id,
                    "permissionMode": request.permission_mode.as_str()
                }
            }),
        };
        send_json_line(writer, &session_req, sink)?;
        let session_resp =
            read_rpc_response(2, request, is_real_cli, writer, reader, sink, None)?;
        session_resp["result"]["sessionId"]
            .as_str()
            .ok_or_else(|| check_rpc_error(&session_resp, "ACP session response missing sessionId"))?
            .to_owned()
    };
    sink.on_event(ProviderEvent::SessionBound {
        session_id: session_id.clone(),
    });

    if let Some(model) = request.model.as_deref().filter(|_| is_real_cli) {
        send_json_line(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "id": 30,
                "method": "session/set_model",
                "params": { "sessionId": session_id, "modelId": model }
            }),
            sink,
        )?;
        let response = read_rpc_response(30, request, is_real_cli, writer, reader, sink, None)?;
        if response.get("error").is_some() {
            return Err(check_rpc_error(&response, "ACP session/set_model failed"));
        }
    }

    // 3. session/prompt
    let prompt_req = if is_real_cli {
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [
                    { "type": "text", "text": request.prompt }
                ]
            }
        })
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": request.prompt,
                "permissionMode": request.permission_mode.as_str()
            }
        })
    };
    send_json_line(writer, &prompt_req, sink)?;

    let prompt_resp = read_rpc_response(3, request, is_real_cli, writer, reader, sink, Some(&mut output))?;
    if prompt_resp.get("error").is_some() {
        return Err(check_rpc_error(&prompt_resp, "ACP prompt failed"));
    }
    // Only the synthetic provider reports the tokens a run used.
    if !is_real_cli && prompt_resp["result"]["usage"].is_object() {
        sink.on_event(ProviderEvent::Usage { usage: prompt_resp["result"]["usage"].clone() });
    }
    let final_session_id = prompt_resp["result"]["sessionId"]
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or(session_id);
    Ok((final_session_id, output))
}

fn check_rpc_error(msg: &Value, fallback: &str) -> AcpError {
    if let Some(err) = msg.get("error") {
        let code = err["code"].as_i64();
        let data_code = err["data"]["code"].as_str();
        let message = err["message"].as_str().unwrap_or(fallback).to_owned();
        if code == Some(-32001) || data_code == Some("permission_denied") {
            return AcpError::PermissionDenied(message);
        }
        return AcpError::Protocol(message);
    }
    AcpError::Protocol(fallback.to_owned())
}

pub(crate) fn maybe_run_synthetic_acp_provider() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?.into_string().ok()?;
    if args.next().is_some() || first != SYNTHETIC_ACP_PROVIDER_ARG {
        return None;
    }
    Some(run_synthetic_acp_provider())
}

fn run_synthetic_acp_provider() -> ExitCode {
    if process_ownership::has_sensitive_core_env() {
        eprintln!("Synthetic ACP provider refused to run with Core secret environment variables.");
        return ExitCode::FAILURE;
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut session_id = String::new();
    let mut resumed = false;

    let mut lines = stdin.lock().lines();
    while let Some(line) = lines.next() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            let _ = write_rpc(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": null,
                    "error": { "code": -32700, "message": "Parse error" }
                }),
            );
            return ExitCode::FAILURE;
        };
        let id = msg["id"].clone();
        let method = msg["method"].as_str().unwrap_or("");
        match method {
            "initialize" => {
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": 1,
                            "capabilities": { "sessionResume": true, "cancel": true }
                        }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "session/new" => {
                let run_id = msg["params"]["runId"].as_str().unwrap_or("unknown");
                session_id = format!("acp-sess-{run_id}");
                resumed = false;
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessionId": session_id }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "session/resume" => {
                let requested = msg["params"]["sessionId"].as_str().unwrap_or("");
                if requested.is_empty() {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32602, "message": "Missing sessionId" }
                        }),
                    );
                    return ExitCode::FAILURE;
                }
                session_id = requested.to_owned();
                resumed = true;
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": { "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Historical output" }
                        } }
                    }),
                ).is_err() {
                    return ExitCode::FAILURE;
                }
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessionId": session_id, "resumed": true }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "session/prompt" => {
                let prompt = msg["params"]["prompt"].as_str().unwrap_or("");
                let permission_mode = msg["params"]["permissionMode"]
                    .as_str()
                    .unwrap_or("workspace_write");

                if prompt.contains("[write-stderr]") {
                    eprintln!("synthetic-acp-stderr-noise");
                }

                if prompt.contains("[request-permission]")
                    || (permission_mode == "approval_required" && prompt.contains("[write-action]"))
                {
                    let action = if prompt.contains("[read-action]") {
                        "read"
                    } else {
                        "write"
                    };
                    if write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/request_permission",
                            "params": { "sessionId": session_id, "action": action }
                        }),
                    )
                    .is_err()
                    {
                        return ExitCode::FAILURE;
                    }
                }

                // Under approval_required the fixture waits for the decision and echoes it,
                // which shows the answer reaching the session that asked.
                if permission_mode == "approval_required" && prompt.contains("[await-decision]") {
                    // `[keep-asking]` asks again each time it is refused, as an agent that does not take no.
                    let times = if prompt.contains("[keep-asking]") { 30 } else { 1 };
                    for asked in 0..times {
                        let _ = write_rpc(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": 900 + asked,
                                "method": "session/request_permission",
                                "params": {
                                    "sessionId": session_id,
                                    "toolCall": synthetic_tool_call(prompt),
                                    "options": [
                                        { "optionId": "allow", "kind": "allow_once", "name": "Allow once" },
                                        { "optionId": "deny", "kind": "reject_once", "name": "Deny" }
                                    ]
                                }
                            }),
                        );
                        let reply = lines
                            .next()
                            .and_then(Result::ok)
                            .and_then(|line| serde_json::from_str::<Value>(&line).ok())
                            .unwrap_or_default();
                        let chosen = reply["result"]["outcome"]["optionId"].as_str().unwrap_or("none");
                        let _ = write_rpc(
                            &mut stdout,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": { "sessionId": session_id, "delta": format!("decision:{chosen};") }
                            }),
                        );
                        if chosen != "deny" {
                            break;
                        }
                    }
                }

                if prompt.contains("[deny-permission]")
                    || (permission_mode == "read_only" && prompt.contains("[write-action]"))
                {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": {
                                "code": -32001,
                                "message": "Permission constraint violated",
                                "data": { "code": "permission_denied" }
                            }
                        }),
                    );
                    return ExitCode::SUCCESS;
                }

                // Long enough for a test to act while the turn runs, then an ordinary end.
                if prompt.contains("[pause]") {
                    std::thread::sleep(Duration::from_secs(3));
                }

                if prompt.contains("[crash-midstream]") {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": { "sessionId": session_id, "delta": "partial-before-crash" }
                        }),
                    );
                    std::process::exit(42);
                }

                if prompt.contains("[slow-cancel]") {
                    let grandchild_pid =
                        process_ownership::spawn_synthetic_leaf_grandchild().unwrap_or(0);
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "session/update",
                            "params": {
                                "sessionId": session_id,
                                "delta": format!("pids:{}:{}", std::process::id(), grandchild_pid)
                            }
                        }),
                    );
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }

                let first_delta = if resumed {
                    format!("resumed({session_id}): ")
                } else {
                    "acp-echo: ".to_owned()
                };
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": { "sessionId": session_id, "delta": first_delta }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
                if prompt.contains("[slow-stream]") {
                    std::thread::sleep(Duration::from_millis(80));
                }
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": { "sessionId": session_id, "delta": prompt }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
                let mut ended = json!({ "sessionId": session_id, "stopReason": "end_turn" });
                if prompt.contains("[tokens]") {
                    ended["usage"] = json!({ "inputTokens": 1, "outputTokens": 2,
                        "cacheWriteTokens": 3, "cacheReadTokens": 4 });
                }
                if write_rpc(
                    &mut stdout,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": ended }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
                return ExitCode::SUCCESS;
            }
            _ => {
                let _ = write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "Method not found" }
                    }),
                );
            }
        }
    }
    ExitCode::SUCCESS
}

fn write_rpc(stdout: &mut impl Write, payload: &Value) -> io::Result<()> {
    writeln!(stdout, "{payload}")?;
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::NeverAsked;

    #[test]
    fn full_access_allows_a_real_cli_permission_request_without_asking() {
        let request = ProviderRunRequest::full_access();
        let msg = json!({
            "id": 7,
            "method": "session/request_permission",
            "params": { "options": [
                { "optionId": "no", "kind": "reject_once" },
                { "optionId": "yes-once", "kind": "allow_once" },
            ] }
        });
        let mut written = Vec::new();

        let handled = handle_server_message(&msg, &request, true, &mut written, &NeverAsked, None);

        assert!(matches!(handled, Ok(true)));
        let reply: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(reply["id"], 7);
        assert_eq!(reply["result"]["outcome"], json!({ "outcome": "selected", "optionId": "yes-once" }));
    }

    #[test]
    fn grimoires_own_tools_are_allowed_once_without_asking_in_every_mode() {
        let msg = json!({
            "id": 8,
            "method": "session/request_permission",
            "params": {
                "toolCall": {
                    "title": "MCP Tool ask_human",
                    "rawInput": { "ServerName": "grimoire", "ToolName": "ask_human", "Arguments": {} }
                },
                "options": [
                    { "optionId": "always", "kind": "allow_always" },
                    { "optionId": "once", "kind": "allow_once" },
                ]
            }
        });
        for permission_mode in [PermissionMode::ReadOnly, PermissionMode::ApprovalRequired] {
            let request = ProviderRunRequest { permission_mode, ..ProviderRunRequest::full_access() };
            let mut written = Vec::new();

            let handled = handle_server_message(&msg, &request, true, &mut written, &NeverAsked, None);

            assert!(matches!(handled, Ok(true)));
            let reply: Value = serde_json::from_slice(&written).unwrap();
            assert_eq!(reply["result"]["outcome"]["optionId"], "once");
        }
    }

    /// Counts what is put to a person, who does not answer; or an attempt, which asks nobody.
    struct Asks {
        asked: std::sync::atomic::AtomicUsize,
        attempt: bool,
    }

    impl ProviderSink for Asks {
        fn on_process_started(&self, _: std::sync::Arc<crate::process_ownership::OwnedProcessControl>) {}
        fn on_event(&self, _: ProviderEvent) {}
        fn is_cancelled(&self) -> bool {
            false
        }
        fn unattended(&self) -> Option<Vec<String>> {
            self.attempt.then(Vec::new)
        }
        fn request_decision(&self, _: Decision) -> Option<crate::provider::Answer> {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            None
        }
        fn answer_delivered(&self, _: &crate::provider::Answer, _: bool) {}
    }

    #[test]
    fn grimoires_own_tools_are_never_allowed_for_all_time_or_by_an_id_not_offered_as_once() {
        let offers: [&[(&str, &str)]; 4] = [
            &[("b", "allow_always"), ("r", "reject_once")],
            &[("r", "reject_once")],
            &[("Allow always", "allow_always"), ("Deny", "reject_once")],
            // One id for both reaches says neither.
            &[("x", "allow_once"), ("x", "allow_always"), ("r", "reject_once")],
        ];
        for offered in offers {
            let options: Vec<Value> = offered.iter().map(|(id, kind)| json!({ "optionId": id, "kind": kind })).collect();
            let msg = json!({ "id": 8, "method": "session/request_permission", "params": { "options": options,
                "toolCall": { "title": "MCP Tool get_task", "kind": "other",
                    "rawInput": { "ServerName": "grimoire", "ToolName": "get_task", "Arguments": {} } } } });
            for permission_mode in [PermissionMode::ReadOnly, PermissionMode::WorkspaceWrite,
                PermissionMode::ApprovalRequired, PermissionMode::FullAccess]
            {
                for attempt in [false, true] {
                    // FullAccess is what a person allowed beforehand, and is left as it was.
                    if permission_mode == PermissionMode::FullAccess {
                        continue;
                    }
                    let request = ProviderRunRequest { permission_mode, ..ProviderRunRequest::full_access() };
                    let sink = Asks { asked: Default::default(), attempt };
                    let mut written = Vec::new();

                    let handled = handle_server_message(&msg, &request, true, &mut written, &sink, None);

                    let asked = sink.asked.load(std::sync::atomic::Ordering::SeqCst);
                    let asks = matches!(permission_mode, PermissionMode::ApprovalRequired | PermissionMode::WorkspaceWrite);
                    assert_eq!(asked, usize::from(asks && !attempt), "{offered:?} {permission_mode:?} {attempt}");
                    let reply = serde_json::from_slice::<Value>(&written).map(|reply| reply["result"]["outcome"].clone());
                    match reply {
                        // Nothing is answered while a person is asked.
                        Err(_) => assert!(asked == 1 && handled.is_err(), "{offered:?} {permission_mode:?}"),
                        Ok(outcome) => {
                            let refusal = offered.iter().find(|(_, kind)| *kind == "reject_once").unwrap().0;
                            let expected = match asks && attempt {
                                true => json!({ "outcome": "selected", "optionId": refusal }),
                                false => json!({ "outcome": "cancelled" }),
                            };
                            assert_eq!(outcome, expected, "{offered:?} {permission_mode:?} {attempt}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_command_that_names_grimoire_is_not_one_of_its_tools() {
        let request = ProviderRunRequest { permission_mode: PermissionMode::ReadOnly, ..ProviderRunRequest::full_access() };
        let msg = json!({
            "id": 9,
            "method": "session/request_permission",
            "params": { "toolCall": {
                "title": "Run command",
                "rawInput": { "CommandLine": "echo", "ServerName": "grimoire" }
            } }
        });
        let mut written = Vec::new();

        let handled = handle_server_message(&msg, &request, true, &mut written, &NeverAsked, None);

        assert!(matches!(handled, Err(AcpError::PermissionDenied(_))));
    }
}
