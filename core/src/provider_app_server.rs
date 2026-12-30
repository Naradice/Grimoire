use crate::provider_codex_session::{CodexSession, SYNTHETIC_CODEX_SESSION_ARG};
use crate::provider_session::LiveSession;
use crate::project_launch::ProjectLaunch;
use crate::process_ownership::{self, TERMINATE_TIMEOUT};
use crate::provider::{
    Decision, DecisionOption, FailureKind, PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities,
    ProviderEvent, ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

pub(crate) const SYNTHETIC_APP_SERVER_PROVIDER_ARG: &str = "--synthetic-app-server-provider";

pub(crate) struct AppServerAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    working_dir: Option<PathBuf>,
    capabilities: ProviderCapabilities,
}

impl AppServerAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "app-server-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_APP_SERVER_PROVIDER_ARG.to_owned()],
            working_dir: None,
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::AppServer,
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

    pub(crate) fn codex(executable: PathBuf, working_dir: PathBuf) -> Self {
        Self {
            id: "codex".to_owned(),
            executable: Some(executable),
            args: vec!["app-server".to_owned(), "--listen".to_owned(), "stdio://".to_owned()],
            working_dir: Some(working_dir),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::AppServer,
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

    /// A synthetic Codex that keeps its session while a command runs.
    pub(crate) fn synthetic_session() -> Self {
        let mut adapter = Self::synthetic();
        adapter.id = "codex-session-synthetic".to_owned();
        adapter.args = vec![SYNTHETIC_CODEX_SESSION_ARG.to_owned()];
        adapter.capabilities.supports_background_tasks = true;
        adapter
    }

    fn resolve_executable(&self) -> io::Result<PathBuf> {
        match &self.executable {
            Some(path) => Ok(path.clone()),
            None => env::current_exe(),
        }
    }
}

impl ProviderAdapter for AppServerAdapter {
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
        let opened = self.resolve_executable().and_then(|exe| {
            CodexSession::open(
                &exe,
                &self.args,
                project.map(|project| project.working_dir.clone()).or_else(|| self.working_dir.clone()),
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
                    message: format!("Could not resolve App Server executable: {err}"),
                });
                return;
            }
        };

        // Per-run Job Object owns only this child App Server process tree, never non-owned shared daemons.
        let spawned = match process_ownership::spawn_owned_stdio_process(
            &exe, &self.args, request.working_dir(self.working_dir.as_deref()),
        ) {
            Ok(proc) => proc,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not spawn App Server provider: {err}"),
                });
                return;
            }
        };

        let control = spawned.control;
        sink.on_process_started(control.clone());

        let mut writer = spawned.stdin;
        let mut reader = BufReader::new(spawned.stdout);

        let result = match request.working_dir(self.working_dir.as_deref()) {
            Some(cwd) => run_codex_session(&request, cwd, &mut writer, &mut reader, sink),
            None => run_app_server_session(&request, &mut writer, &mut reader, sink),
        };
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
                            message: format!(
                                "App Server provider exited with non-zero status {code}."
                            ),
                        });
                    }
                }
            }
            Err(AppServerError::Cancelled) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
            Err(AppServerError::PermissionDenied(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::PermissionDenied,
                    message,
                });
            }
            Err(AppServerError::UnexpectedEof) => {
                let exit_code = control.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                let message = match exit_code {
                    Some(code) => format!("App Server provider crashed with exit code {code}."),
                    None => "App Server provider terminated unexpectedly.".to_owned(),
                };
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProcessCrashed,
                    message,
                });
            }
            Err(AppServerError::Protocol(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message,
                });
            }
        }
    }
}

pub(crate) enum AppServerError {
    Cancelled,
    PermissionDenied(String),
    UnexpectedEof,
    Protocol(String),
}

fn send_rpc_line(
    writer: &mut impl Write,
    payload: &Value,
    sink: &dyn ProviderSink,
) -> Result<(), AppServerError> {
    if sink.is_cancelled() {
        return Err(AppServerError::Cancelled);
    }
    if writeln!(writer, "{payload}").is_err() || writer.flush().is_err() {
        if sink.is_cancelled() {
            return Err(AppServerError::Cancelled);
        }
        return Err(AppServerError::UnexpectedEof);
    }
    Ok(())
}

fn read_rpc_line(
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<Value, AppServerError> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            if sink.is_cancelled() {
                Err(AppServerError::Cancelled)
            } else {
                Err(AppServerError::UnexpectedEof)
            }
        }
        Ok(_) => serde_json::from_str::<Value>(line.trim_end())
            .map_err(|err| AppServerError::Protocol(format!("Invalid App Server JSON frame: {err}"))),
        Err(_) => {
            if sink.is_cancelled() {
                Err(AppServerError::Cancelled)
            } else {
                Err(AppServerError::UnexpectedEof)
            }
        }
    }
}

fn check_rpc_error(msg: &Value, fallback: &str) -> AppServerError {
    if let Some(err) = msg.get("error") {
        let code = err["code"].as_i64();
        let data_code = err["data"]["code"].as_str();
        let message = err["message"].as_str().unwrap_or(fallback).to_owned();
        if code == Some(-32001) || data_code == Some("permission_denied") {
            return AppServerError::PermissionDenied(message);
        }
        return AppServerError::Protocol(message);
    }
    AppServerError::Protocol(fallback.to_owned())
}

fn codex_response(
    id: i64,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<Value, AppServerError> {
    loop {
        let msg = read_rpc_line(reader, sink)?;
        if msg.get("method").is_some() && msg.get("id").is_some() {
            return Err(AppServerError::PermissionDenied("Unexpected Codex server request.".into()));
        }
        if msg["id"].as_i64() == Some(id) {
            return msg.get("result").cloned()
                .ok_or_else(|| check_rpc_error(&msg, "Codex request failed"));
        }
    }
}

/// The request that opens or resumes the Codex thread a run belongs to.
pub(crate) fn codex_thread_request(
    request: &ProviderRunRequest,
    cwd: Option<&Path>,
) -> (&'static str, Value) {
    let (sandbox, approval_policy) = match request.permission_mode {
        PermissionMode::Plan | PermissionMode::ReadOnly => ("read-only", "never"),
        PermissionMode::WorkspaceWrite => ("workspace-write", "on-request"),
        PermissionMode::ApprovalRequired => ("workspace-write", "untrusted"),
        PermissionMode::FullAccess => ("danger-full-access", "never"),
    };
    let cwd = request.working_dir(cwd);
    let mut params = json!({ "cwd": cwd, "sandbox": sandbox, "approvalPolicy": approval_policy });
    if let Some(model) = &request.model {
        params["model"] = json!(model);
    }
    // Codex speaks streamable HTTP only, so an `sse` server is not offered to it.
    let codex_servers = || request.mcp_servers.iter()
        .filter(|server| !server.is_remote() || server.transport.as_deref() == Some("http"));
    if codex_servers().next().is_some() {
        let servers: serde_json::Map<String, Value> = codex_servers()
            .map(|server| {
                let mut entry = match &server.url {
                    Some(url) => {
                        let mut entry = json!({ "url": url });
                        if !server.headers.is_empty() {
                            entry["http_headers"] = json!(server.headers);
                        }
                        entry
                    }
                    None => json!({
                        "command": server.command, "args": server.args, "env": server.env,
                    }),
                };
                // Without approvals Codex refuses a tool call outright, so it would
                // never reach the elicitation that trusts Grimoire's own tools.
                if crate::inbox_tools::is_grimoire_server(&server.name) {
                    entry["default_tools_approval_mode"] = json!("approve");
                    // A Task service tool may take longer than Codex's own minute.
                    entry["tool_timeout_sec"] = json!(120);
                }
                (server.name.clone(), entry)
            })
            .collect();
        params["config"] = json!({ "mcp_servers": servers });
    }
    if let Some(tokens) = request.auto_compact_tokens {
        params["config"]["model_auto_compact_token_limit"] = json!(tokens);
    }
    // The root's own instructions are still found from a folder below it.
    if let Some(marker) = request.project.as_ref().and_then(|project| project.root_marker.as_deref()) {
        params["config"]["project_root_markers"] = json!([marker]);
    }
    let method = if let Some(session) = &request.resume_session_id {
        params["threadId"] = json!(session);
        "thread/resume"
    } else {
        "thread/start"
    };
    (method, params)
}

fn run_codex_session(
    request: &ProviderRunRequest,
    cwd: &Path,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(String, String), AppServerError> {
    send_rpc_line(writer, &json!({
        "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "grimoire-core", "version": "0.1.0" } }
    }), sink)?;
    codex_response(1, reader, sink)?;
    send_rpc_line(writer, &json!({"method": "initialized"}), sink)?;
    let (method, params) = codex_thread_request(request, Some(cwd));
    send_rpc_line(writer, &json!({"id": 2, "method": method, "params": params}), sink)?;
    let result = codex_response(2, reader, sink)?;
    let session = result["thread"]["id"].as_str()
        .ok_or_else(|| AppServerError::Protocol("Codex response missing thread ID.".into()))?
        .to_owned();
    sink.on_event(ProviderEvent::SessionBound { session_id: session.clone() });
    let mut turn = json!({
        "threadId": session, "input": crate::turn_images::codex_input(&request.prompt, &request.images)
    });
    if let Some(model) = &request.model {
        turn["model"] = json!(model);
    }
    if let Some(reasoning) = &request.reasoning {
        turn["effort"] = json!(reasoning);
    }
    send_rpc_line(writer, &json!({ "id": 3, "method": "turn/start", "params": turn }), sink)?;
    let mut output = String::new();
    let mut last_item = None;
    // File change approvals name only an item, so keep what each item would change.
    let mut file_changes: BTreeMap<String, String> = BTreeMap::new();
    loop {
        let msg = read_rpc_line(reader, sink)?;
        let params = &msg["params"];
        if msg.get("method").is_some() && msg.get("id").is_some() {
            answer_codex_request(request, &msg, &file_changes, writer, sink)?;
            continue;
        }
        if msg["id"].as_i64() == Some(3) && msg.get("error").is_some() {
            return Err(check_rpc_error(&msg, "Codex turn failed"));
        }
        if params["threadId"].as_str() != Some(session.as_str()) {
            continue;
        }
        match msg["method"].as_str() {
            Some("item/started") if params["item"]["type"] == "fileChange" => {
                if let (Some(id), Some(changes)) =
                    (params["item"]["id"].as_str(), params["item"]["changes"].as_array())
                {
                    let paths: Vec<&str> =
                        changes.iter().filter_map(|change| change["path"].as_str()).collect();
                    file_changes.insert(id.to_owned(), paths.join(", "));
                }
            }
            Some("item/agentMessage/delta") => {
                if let Some(delta) = params["delta"].as_str() {
                    let text = crate::provider::append_message_delta(
                        &mut output, &mut last_item, params["itemId"].as_str(), delta,
                    );
                    sink.on_event(ProviderEvent::Delta { text });
                }
            }
            Some("turn/completed") => {
                if params["turn"]["status"].as_str() != Some("completed") {
                    return Err(AppServerError::Protocol(
                        params["turn"]["error"]["message"].as_str()
                            .unwrap_or("Codex turn ended without completion.").to_owned()
                    ));
                }
                return Ok((session, output));
            }
            _ => {}
        }
    }
}

/// Relays a Codex server request to the Human Inbox and answers it on the same session.
pub(crate) fn answer_codex_request(
    request: &ProviderRunRequest,
    msg: &Value,
    file_changes: &BTreeMap<String, String>,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
) -> Result<(), AppServerError> {
    let params = &msg["params"];
    let method = msg["method"].as_str().unwrap_or("");
    let question = match method {
        "item/commandExecution/requestApproval" => format!(
            "Allow this command? {}{}",
            params["command"].as_str().unwrap_or("(network or unnamed command)"),
            params["reason"].as_str().map(|r| format!("\n{r}")).unwrap_or_default(),
        ),
        "item/fileChange/requestApproval" => format!(
            "Allow these file changes? {}{}",
            params["itemId"].as_str().and_then(|id| file_changes.get(id)).map(String::as_str)
                .unwrap_or("(files not reported)"),
            params["reason"].as_str().map(|r| format!("\n{r}")).unwrap_or_default(),
        ),
        "item/tool/requestUserInput" => {
            let mut answers = serde_json::Map::new();
            let mut delivered = Vec::new();
            // Nobody answers in an attempt.
            let asked = params["questions"].as_array().filter(|_| sink.unattended().is_none());
            for item in asked.into_iter().flatten() {
                let Some(id) = item["id"].as_str() else { continue };
                let options = item["options"].as_array().into_iter().flatten()
                    .filter_map(|option| option["label"].as_str())
                    .map(|label| DecisionOption { id: label.to_owned(), label: label.to_owned(), refuses: false, scope: None, ambiguous: false })
                    .collect();
                let answer = sink.request_decision(Decision {
                    kind: "question",
                    subject: None,
                    operation: None,
                    question: item["question"].as_str().unwrap_or("Codex needs input.").to_owned(),
                    options,
                }).ok_or(AppServerError::Cancelled)?;
                answers.insert(id.to_owned(), json!({ "answers": [answer.value] }));
                delivered.push(answer);
            }
            let sent = send_rpc_line(
                writer, &json!({ "id": msg["id"], "result": { "answers": answers } }), sink,
            );
            for answer in &delivered {
                sink.answer_delivered(answer, sent.is_ok());
            }
            return sent;
        }
        // Codex asks before an MCP tool call through an elicitation with an empty form.
        "mcpServer/elicitation/request" => {
            let server = params["serverName"].as_str().unwrap_or("");
            let empty_form = params["mode"] == "form"
                && params["requestedSchema"]["properties"].as_object().is_none_or(|fields| fields.is_empty());
            let mut answer = None;
            let accept = if !empty_form {
                false
            } else if crate::inbox_tools::is_grimoire_server(&server) || request.permission_mode == PermissionMode::FullAccess {
                // Grimoire's own tools reach the person through the inbox already.
                true
            } else if request.permission_mode == PermissionMode::ReadOnly || sink.unattended().is_some() {
                false
            } else {
                let question = format!("Allow this MCP tool? {server}\n{}", params["message"].as_str().unwrap_or(""));
                let decided = sink.request_decision(Decision::approval(question).about("MCP tool", None))
                    .ok_or(AppServerError::Cancelled)?;
                let allowed = decided.value == "allow";
                answer = Some(decided);
                allowed
            };
            let result = if accept {
                json!({ "action": "accept", "content": {} })
            } else {
                json!({ "action": "decline" })
            };
            let sent = send_rpc_line(writer, &json!({ "id": msg["id"], "result": result }), sink);
            if let Some(answer) = &answer {
                sink.answer_delivered(answer, sent.is_ok());
            }
            return sent;
        }
        _ => {
            return send_rpc_line(writer, &json!({
                "id": msg["id"],
                "error": { "code": -32601, "message": format!("Unsupported client method '{method}'") }
            }), sink);
        }
    };
    if request.permission_mode == PermissionMode::FullAccess {
        return send_rpc_line(
            writer, &json!({ "id": msg["id"], "result": { "decision": "accept" } }), sink,
        );
    }
    if request.permission_mode == PermissionMode::ReadOnly {
        return Err(AppServerError::PermissionDenied(format!(
            "Codex asked for '{method}' under read_only permission mode."
        )));
    }
    if sink.unattended().is_some() {
        return send_rpc_line(
            writer, &json!({ "id": msg["id"], "result": { "decision": "decline" } }), sink,
        );
    }
    let decision = match method {
        "item/commandExecution/requestApproval" => {
            let decision = Decision::approval(question)
                .about("command", params["command"].as_str().and_then(crate::provider::program_name));
            // Without the command and its folder, two requests cannot be told to be the same.
            let cwd = params["cwd"].as_str().filter(|cwd| !cwd.trim().is_empty());
            match (params.as_object(), Decision::says_something(&params["command"]), cwd) {
                (Some(asked), true, Some(cwd)) => {
                    let mut asked = asked.clone();
                    // What names this one request, or says why it is made.
                    for name in ["itemId", "threadId", "turnId", "approvalId", "reason", "startedAtMs"] {
                        asked.remove(name);
                    }
                    decision.of("codex", "command", Some(std::path::Path::new(cwd)), &Value::Object(asked))
                }
                _ => decision,
            }
        }
        "item/fileChange/requestApproval" => Decision::approval(question).about("file changes", None),
        _ => Decision::approval(question),
    };
    let answer = sink.request_decision(decision)
        .ok_or(AppServerError::Cancelled)?;
    let decision = if answer.value == "allow" { "accept" } else { "decline" };
    let sent = send_rpc_line(
        writer, &json!({ "id": msg["id"], "result": { "decision": decision } }), sink,
    );
    sink.answer_delivered(&answer, sent.is_ok());
    sent
}

fn run_app_server_session(
    request: &ProviderRunRequest,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(String, String), AppServerError> {
    // 1. initialize
    send_rpc_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": { "name": "grimoire-core", "version": "0.1.0" }
            }
        }),
        sink,
    )?;
    let init_resp = read_rpc_line(reader, sink)?;
    if init_resp["id"].as_i64() != Some(1) || init_resp.get("result").is_none() {
        return Err(check_rpc_error(&init_resp, "App Server initialize failed"));
    }

    // 2. thread/start or thread/resume
    let thread_req = match &request.resume_session_id {
        Some(session_id) => json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "thread/resume",
            "params": {
                "threadId": session_id,
                "coreThreadId": request.thread_id,
                "runId": request.run_id,
                "permissionMode": request.permission_mode.as_str()
            }
        }),
        None => json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "thread/start",
            "params": {
                "coreThreadId": request.thread_id,
                "runId": request.run_id,
                "permissionMode": request.permission_mode.as_str()
            }
        }),
    };
    send_rpc_line(writer, &thread_req, sink)?;
    let thread_resp = read_rpc_line(reader, sink)?;
    if thread_resp["id"].as_i64() != Some(2) {
        return Err(check_rpc_error(&thread_resp, "App Server thread setup failed"));
    }
    let session_id = thread_resp["result"]["threadId"]
        .as_str()
        .ok_or_else(|| check_rpc_error(&thread_resp, "App Server response missing threadId"))?
        .to_owned();
    sink.on_event(ProviderEvent::SessionBound {
        session_id: session_id.clone(),
    });

    // 3. turn/start
    let mut turn = json!({
        "threadId": session_id,
        "prompt": request.prompt,
        "permissionMode": request.permission_mode.as_str()
    });
    if let Some(model) = &request.model {
        turn["model"] = json!(model);
    }
    if let Some(reasoning) = &request.reasoning {
        turn["effort"] = json!(reasoning);
    }
    send_rpc_line(writer, &json!({ "jsonrpc": "2.0", "id": 3, "method": "turn/start", "params": turn }), sink)?;

    let mut output = String::new();
    let mut last_item = None;
    loop {
        let msg = read_rpc_line(reader, sink)?;
        if let Some(method) = msg["method"].as_str() {
            match method {
                "item/agentMessage/delta" => {
                    if let Some(delta) = msg["params"]["delta"].as_str() {
                        let text = crate::provider::append_message_delta(
                            &mut output, &mut last_item, msg["params"]["itemId"].as_str(), delta,
                        );
                        sink.on_event(ProviderEvent::Delta { text });
                    }
                }
                "item/commandExecution/requestApproval"
                    if request.permission_mode == PermissionMode::ApprovalRequired
                        && msg.get("id").is_some() =>
                {
                    answer_codex_request(request, &msg, &BTreeMap::new(), writer, sink)?;
                }
                "item/commandExecution/requestApproval" => {
                    let action = msg["params"]["action"].as_str().unwrap_or("execute");
                    match request.permission_mode {
                        PermissionMode::ReadOnly if action != "read" => {
                            return Err(AppServerError::PermissionDenied(format!(
                                "Action '{action}' denied under read_only permission mode."
                            )));
                        }
                        _ => {}
                    }
                }
                "turn/completed" => {
                    let final_session = msg["params"]["threadId"]
                        .as_str()
                        .map(ToOwned::to_owned)
                        .unwrap_or(session_id);
                    return Ok((final_session, output));
                }
                _ => {}
            }
            continue;
        }
        if msg["id"].as_i64() == Some(3) {
            if msg.get("error").is_some() {
                return Err(check_rpc_error(&msg, "App Server turn failed"));
            }
            if msg["result"]["status"].as_str() == Some("completed") {
                let final_session = msg["result"]["threadId"]
                    .as_str()
                    .map(ToOwned::to_owned)
                    .unwrap_or(session_id);
                return Ok((final_session, output));
            }
        }
    }
}

pub(crate) fn maybe_run_synthetic_app_server_provider() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?.into_string().ok()?;
    if args.next().is_some() || first != SYNTHETIC_APP_SERVER_PROVIDER_ARG {
        return None;
    }
    Some(run_synthetic_app_server_provider())
}

fn run_synthetic_app_server_provider() -> ExitCode {
    if process_ownership::has_sensitive_core_env() {
        eprintln!(
            "Synthetic App Server provider refused to run with Core secret environment variables."
        );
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
                            "serverInfo": { "name": "synthetic-app-server", "version": "0.1.0" },
                            "capabilities": { "threadResume": true, "cancel": true }
                        }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "thread/start" => {
                let run_id = msg["params"]["runId"].as_str().unwrap_or("unknown");
                session_id = format!("app-sess-{run_id}");
                resumed = false;
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "threadId": session_id }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "thread/resume" => {
                let requested = msg["params"]["threadId"].as_str().unwrap_or("");
                if requested.is_empty() {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32602, "message": "Missing threadId" }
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
                        "id": id,
                        "result": { "threadId": session_id, "resumed": true }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            "turn/start" => {
                let prompt = msg["params"]["prompt"].as_str().unwrap_or("");
                let permission_mode = msg["params"]["permissionMode"]
                    .as_str()
                    .unwrap_or("workspace_write");

                if prompt.contains("[request-approval]")
                    || (permission_mode == "approval_required" && prompt.contains("[write-action]"))
                {
                    if write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "item/commandExecution/requestApproval",
                            "params": { "threadId": session_id, "action": "write" }
                        }),
                    )
                    .is_err()
                    {
                        return ExitCode::FAILURE;
                    }
                }

                if permission_mode == "approval_required" && prompt.contains("[await-decision]") {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": 900,
                            "method": "item/commandExecution/requestApproval",
                            "params": { "threadId": session_id, "command": "synthetic command" }
                        }),
                    );
                    let reply = lines
                        .next()
                        .and_then(Result::ok)
                        .and_then(|line| serde_json::from_str::<Value>(&line).ok())
                        .unwrap_or_default();
                    let chosen = reply["result"]["decision"].as_str().unwrap_or("none");
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "item/agentMessage/delta",
                            "params": { "threadId": session_id, "delta": format!("decision:{chosen};") }
                        }),
                    );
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
                                "message": "App Server permission constraint violated",
                                "data": { "code": "permission_denied" }
                            }
                        }),
                    );
                    return ExitCode::SUCCESS;
                }

                if prompt.contains("[crash-midstream]") {
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "item/agentMessage/delta",
                            "params": { "threadId": session_id, "delta": "app-partial-before-crash" }
                        }),
                    );
                    std::process::exit(44);
                }

                if prompt.contains("[slow-cancel]") {
                    let grandchild_pid =
                        process_ownership::spawn_synthetic_leaf_grandchild().unwrap_or(0);
                    let _ = write_rpc(
                        &mut stdout,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "item/agentMessage/delta",
                            "params": {
                                "threadId": session_id,
                                "delta": format!("pids:{}:{}", std::process::id(), grandchild_pid)
                            }
                        }),
                    );
                    loop {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                }

                let prefix = if resumed {
                    format!("resumed({session_id}): ")
                } else {
                    "app-server-echo: ".to_owned()
                };
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "item/agentMessage/delta",
                        "params": { "threadId": session_id, "delta": prefix }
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
                        "method": "item/agentMessage/delta",
                        "params": { "threadId": session_id, "delta": if prompt.contains("[settings]") {
                            // What this turn was told to run with, for tests to read back.
                            format!(
                                "settings model={} effort={} permission={permission_mode};",
                                msg["params"]["model"].as_str().unwrap_or("-"),
                                msg["params"]["effort"].as_str().unwrap_or("-"),
                            )
                        } else {
                            prompt.to_owned()
                        } }
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "turn/completed",
                        "params": { "threadId": session_id, "status": "completed" }
                    }),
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
    use crate::provider::McpServer;

    #[test]
    fn a_project_run_works_in_its_folder_and_still_finds_the_root() {
        let folder = PathBuf::from("vault").join("Development");
        let request = ProviderRunRequest {
            project: Some(ProjectLaunch {
                root: PathBuf::from("vault"),
                working_dir: folder.clone(),
                additional_dirs: Vec::new(),
                deny: Vec::new(),
                ask: Vec::new(),
                root_marker: Some(".obsidian".to_owned()),
                place: None,
            }),
            ..ProviderRunRequest::full_access()
        };
        let (_, params) = codex_thread_request(&request, Some(Path::new("vault")));
        assert_eq!(params["cwd"], json!(folder));
        assert_eq!(params["config"]["project_root_markers"], json!([".obsidian"]));
    }

    #[test]
    fn codex_compacts_a_thread_at_the_size_a_person_chose() {
        let chosen = ProviderRunRequest {
            auto_compact_tokens: Some(400_000), ..ProviderRunRequest::full_access()
        };
        let (_, params) = codex_thread_request(&chosen, None);
        assert_eq!(params["config"]["model_auto_compact_token_limit"], json!(400_000));

        // Left alone, the CLI keeps its own limit.
        let (_, params) = codex_thread_request(&ProviderRunRequest::full_access(), None);
        assert!(params["config"].get("model_auto_compact_token_limit").is_none());
    }

    #[test]
    fn codex_is_offered_remote_servers_that_speak_streamable_http() {
        let server = |value: Value| serde_json::from_value::<McpServer>(value).unwrap();
        let request = ProviderRunRequest {
            mcp_servers: vec![
                server(json!({ "name": "docs", "type": "http", "url": "https://h.test/mcp", "headers": { "Authorization": "Bearer t" } })),
                server(json!({ "name": "open", "type": "http", "url": "http://127.0.0.1:9/mcp" })),
                server(json!({ "name": "feed", "type": "sse", "url": "https://h.test/sse" })),
                server(json!({ "name": "local", "command": "node", "args": ["a.js"] })),
            ],
            ..ProviderRunRequest::full_access()
        };

        let (_, params) = codex_thread_request(&request, None);

        let servers = params["config"]["mcp_servers"].as_object().unwrap();
        assert_eq!(servers["docs"], json!({ "url": "https://h.test/mcp", "http_headers": { "Authorization": "Bearer t" } }));
        assert_eq!(servers["open"], json!({ "url": "http://127.0.0.1:9/mcp" }));
        assert!(!servers.contains_key("feed"), "Codex has no SSE transport");
        assert_eq!(servers["local"]["command"], "node");

        let only_sse = ProviderRunRequest {
            mcp_servers: vec![server(json!({ "name": "feed", "type": "sse", "url": "https://h.test/sse" }))],
            ..ProviderRunRequest::full_access()
        };
        let (_, params) = codex_thread_request(&only_sse, None);
        assert!(params["config"].is_null() || params["config"].get("mcp_servers").is_none());
    }

    #[test]
    fn codex_is_told_to_run_grimoires_own_tools_without_approval() {
        let server = |name: &str| McpServer {
            name: name.to_owned(), command: "node".to_owned(), args: Vec::new(), env: Default::default(),
            transport: None, url: None, headers: Default::default(),
        };
        let request = ProviderRunRequest {
            permission_mode: PermissionMode::ReadOnly,
            mcp_servers: vec![server("grimoire"), server("other")],
            ..ProviderRunRequest::full_access()
        };

        let (_, params) = codex_thread_request(&request, None);

        let servers = &params["config"]["mcp_servers"];
        assert_eq!(servers["grimoire"]["default_tools_approval_mode"], "approve");
        assert_eq!(servers["grimoire"]["tool_timeout_sec"], 120);
        assert!(servers["other"].get("default_tools_approval_mode").is_none());
    }

    #[test]
    fn full_access_accepts_codex_requests_without_asking() {
        let request = ProviderRunRequest::full_access();
        for (method, params, expected) in [
            ("item/commandExecution/requestApproval", json!({ "command": "rm x" }), json!({ "decision": "accept" })),
            ("item/fileChange/requestApproval", json!({ "itemId": "1" }), json!({ "decision": "accept" })),
            (
                "mcpServer/elicitation/request",
                json!({ "serverName": "other", "mode": "form", "requestedSchema": { "properties": {} } }),
                json!({ "action": "accept", "content": {} }),
            ),
        ] {
            let msg = json!({ "id": 3, "method": method, "params": params });
            let mut written = Vec::new();

            let answered = answer_codex_request(&request, &msg, &BTreeMap::new(), &mut written, &NeverAsked);

            assert!(answered.is_ok(), "{method}");
            let reply: Value = serde_json::from_slice(&written).unwrap();
            assert_eq!(reply, json!({ "id": 3, "result": expected }), "{method}");
        }
    }

    #[test]
    fn full_access_starts_codex_unsandboxed_and_never_asking() {
        let responses = "{\"id\":1,\"result\":{}}\n{\"id\":2,\"result\":{}}\n";
        let mut written = Vec::new();

        // The replies stop after the thread starts, so the session itself ends in an error.
        let _ = run_codex_session(
            &ProviderRunRequest::full_access(),
            Path::new("."),
            &mut written,
            &mut responses.as_bytes(),
            &NeverAsked,
        );

        let start = String::from_utf8(written).unwrap().lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|line| line["method"] == "thread/start")
            .expect("thread/start was sent");
        assert_eq!(start["params"]["sandbox"], "danger-full-access");
        assert_eq!(start["params"]["approvalPolicy"], "never");
    }
}
