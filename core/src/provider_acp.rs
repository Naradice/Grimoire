use crate::process_ownership::{self, TERMINATE_TIMEOUT};
use crate::provider::{
    FailureKind, PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities,
    ProviderEvent, ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

pub(crate) const SYNTHETIC_ACP_PROVIDER_ARG: &str = "--synthetic-acp-provider";

pub(crate) struct AcpAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    capabilities: ProviderCapabilities,
}

impl AcpAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "acp-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_ACP_PROVIDER_ARG.to_owned()],
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::Acp,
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

impl ProviderAdapter for AcpAdapter {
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
                    message: format!("Could not resolve ACP executable: {err}"),
                });
                return;
            }
        };

        let spawned = match process_ownership::spawn_owned_stdio_process(&exe, &self.args) {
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

        let result = run_acp_session(&request, &mut writer, &mut reader, sink);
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

enum AcpError {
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
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            if sink.is_cancelled() {
                Err(AcpError::Cancelled)
            } else {
                Err(AcpError::UnexpectedEof)
            }
        }
        Ok(_) => serde_json::from_str::<Value>(line.trim_end())
            .map_err(|err| AcpError::Protocol(format!("Invalid ACP JSON frame: {err}"))),
        Err(_) => {
            if sink.is_cancelled() {
                Err(AcpError::Cancelled)
            } else {
                Err(AcpError::UnexpectedEof)
            }
        }
    }
}

fn run_acp_session(
    request: &ProviderRunRequest,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(String, String), AcpError> {
    // 1. initialize
    send_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": 1,
                "clientInfo": { "name": "grimoire-core", "version": "0.1.0" }
            }
        }),
        sink,
    )?;
    let init_resp = read_json_line(reader, sink)?;
    if init_resp["id"].as_i64() != Some(1) || init_resp.get("result").is_none() {
        return Err(check_rpc_error(&init_resp, "ACP initialize failed"));
    }

    // 2. session/new or session/resume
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
    let session_resp = read_json_line(reader, sink)?;
    if session_resp["id"].as_i64() != Some(2) {
        return Err(check_rpc_error(&session_resp, "ACP session setup failed"));
    }
    let session_id = session_resp["result"]["sessionId"]
        .as_str()
        .ok_or_else(|| check_rpc_error(&session_resp, "ACP session response missing sessionId"))?
        .to_owned();
    sink.on_event(ProviderEvent::SessionBound {
        session_id: session_id.clone(),
    });

    // 3. session/prompt
    send_json_line(
        writer,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": request.prompt,
                "permissionMode": request.permission_mode.as_str()
            }
        }),
        sink,
    )?;

    let mut output = String::new();
    loop {
        let msg = read_json_line(reader, sink)?;
        if let Some(method) = msg["method"].as_str() {
            match method {
                "session/update" => {
                    if let Some(delta) = msg["params"]["delta"].as_str() {
                        output.push_str(delta);
                        sink.on_event(ProviderEvent::Delta {
                            text: delta.to_owned(),
                        });
                    }
                }
                "session/request_permission" => {
                    let action = msg["params"]["action"].as_str().unwrap_or("unknown");
                    if request.permission_mode == PermissionMode::ReadOnly && action != "read" {
                        return Err(AcpError::PermissionDenied(format!(
                            "Action '{action}' denied under read_only permission mode."
                        )));
                    }
                }
                _ => {}
            }
            continue;
        }
        if msg["id"].as_i64() == Some(3) {
            if msg.get("error").is_some() {
                return Err(check_rpc_error(&msg, "ACP prompt failed"));
            }
            let final_session_id = msg["result"]["sessionId"]
                .as_str()
                .map(ToOwned::to_owned)
                .unwrap_or(session_id);
            return Ok((final_session_id, output));
        }
    }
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
                    let grandchild_pid = spawn_synthetic_leaf_grandchild().unwrap_or(0);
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
                if write_rpc(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "sessionId": session_id, "stopReason": "end_turn" }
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

fn spawn_synthetic_leaf_grandchild() -> Option<u32> {
    let exe = env::current_exe().ok()?;
    let mut command = Command::new(exe);
    command
        .arg("--synthetic-leaf")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command.spawn().ok()?;
    let pid = child.id();
    // Intentionally leak Child handle; parent's per-run Job Object owns and reaps both parent and grandchild.
    std::mem::forget(child);
    Some(pid)
}
