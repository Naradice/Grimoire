use crate::process_ownership::{self, TERMINATE_TIMEOUT};
use crate::provider::{
    FailureKind, PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities,
    ProviderEvent, ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

pub(crate) const SYNTHETIC_APP_SERVER_PROVIDER_ARG: &str = "--synthetic-app-server-provider";

pub(crate) struct AppServerAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    capabilities: ProviderCapabilities,
}

impl AppServerAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "app-server-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_APP_SERVER_PROVIDER_ARG.to_owned()],
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::AppServer,
                auth_verified: true,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                allowed_permission_modes: vec![
                    PermissionMode::ReadOnly,
                    PermissionMode::WorkspaceWrite,
                    PermissionMode::ApprovalRequired,
                ],
            },
        }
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
        let spawned = match process_ownership::spawn_owned_stdio_process(&exe, &self.args, None) {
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

        let result = run_app_server_session(&request, &mut writer, &mut reader, sink);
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

enum AppServerError {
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
    send_rpc_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "turn/start",
            "params": {
                "threadId": session_id,
                "prompt": request.prompt,
                "permissionMode": request.permission_mode.as_str()
            }
        }),
        sink,
    )?;

    let mut output = String::new();
    loop {
        let msg = read_rpc_line(reader, sink)?;
        if let Some(method) = msg["method"].as_str() {
            match method {
                "item/agentMessage/delta" => {
                    if let Some(delta) = msg["params"]["delta"].as_str() {
                        output.push_str(delta);
                        sink.on_event(ProviderEvent::Delta {
                            text: delta.to_owned(),
                        });
                    }
                }
                "item/commandExecution/requestApproval" => {
                    let action = msg["params"]["action"].as_str().unwrap_or("execute");
                    match request.permission_mode {
                        PermissionMode::ReadOnly if action != "read" => {
                            return Err(AppServerError::PermissionDenied(format!(
                                "Action '{action}' denied under read_only permission mode."
                            )));
                        }
                        PermissionMode::ApprovalRequired => {
                            return Err(AppServerError::PermissionDenied(format!(
                                "Action '{action}' denied fail-closed under approval_required permission mode."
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

    for line in stdin.lock().lines() {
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
                        "params": { "threadId": session_id, "delta": prompt }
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
