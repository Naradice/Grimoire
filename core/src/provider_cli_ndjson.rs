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

pub(crate) const SYNTHETIC_CLI_NDJSON_PROVIDER_ARG: &str = "--synthetic-cli-ndjson-provider";

pub(crate) struct CliNdjsonAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    capabilities: ProviderCapabilities,
}

impl CliNdjsonAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "cli-ndjson-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_CLI_NDJSON_PROVIDER_ARG.to_owned()],
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::CliNdjson,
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

    fn resolve_executable(&self) -> io::Result<PathBuf> {
        match &self.executable {
            Some(path) => Ok(path.clone()),
            None => env::current_exe(),
        }
    }
}

impl ProviderAdapter for CliNdjsonAdapter {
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
                    message: format!("Could not resolve CLI/NDJSON executable: {err}"),
                });
                return;
            }
        };

        let spawned = match process_ownership::spawn_owned_stdio_process(&exe, &self.args, None) {
            Ok(proc) => proc,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not spawn CLI/NDJSON provider: {err}"),
                });
                return;
            }
        };

        let control = spawned.control;
        sink.on_process_started(control.clone());

        let mut writer = spawned.stdin;
        let mut reader = BufReader::new(spawned.stdout);

        let result = run_cli_ndjson_session(&request, &mut writer, &mut reader, sink);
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
                        sink.on_event(ProviderEvent::Completed { session_id, output });
                    }
                    Some(code) => {
                        sink.on_event(ProviderEvent::Failed {
                            kind: FailureKind::ProcessCrashed,
                            message: format!(
                                "CLI/NDJSON provider exited with non-zero status {code}."
                            ),
                        });
                    }
                }
            }
            Err(CliError::Cancelled) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
            Err(CliError::PermissionDenied(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::PermissionDenied,
                    message,
                });
            }
            Err(CliError::UnexpectedEof) => {
                let exit_code = control.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                let message = match exit_code {
                    Some(code) => format!("CLI/NDJSON provider crashed with exit code {code}."),
                    None => "CLI/NDJSON provider terminated unexpectedly.".to_owned(),
                };
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProcessCrashed,
                    message,
                });
            }
            Err(CliError::Protocol(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message,
                });
            }
        }
    }
}

enum CliError {
    Cancelled,
    PermissionDenied(String),
    UnexpectedEof,
    Protocol(String),
}

fn send_ndjson_line(
    writer: &mut impl Write,
    payload: &Value,
    sink: &dyn ProviderSink,
) -> Result<(), CliError> {
    if sink.is_cancelled() {
        return Err(CliError::Cancelled);
    }
    if writeln!(writer, "{payload}").is_err() || writer.flush().is_err() {
        if sink.is_cancelled() {
            return Err(CliError::Cancelled);
        }
        return Err(CliError::UnexpectedEof);
    }
    Ok(())
}

fn read_ndjson_line(reader: &mut impl BufRead, sink: &dyn ProviderSink) -> Result<Value, CliError> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            if sink.is_cancelled() {
                Err(CliError::Cancelled)
            } else {
                Err(CliError::UnexpectedEof)
            }
        }
        Ok(_) => serde_json::from_str::<Value>(line.trim_end())
            .map_err(|err| CliError::Protocol(format!("Invalid CLI/NDJSON frame: {err}"))),
        Err(_) => {
            if sink.is_cancelled() {
                Err(CliError::Cancelled)
            } else {
                Err(CliError::UnexpectedEof)
            }
        }
    }
}

fn run_cli_ndjson_session(
    request: &ProviderRunRequest,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(Option<String>, String), CliError> {
    send_ndjson_line(
        writer,
        &json!({
            "type": "run",
            "runId": request.run_id,
            "threadId": request.thread_id,
            "prompt": request.prompt,
            "permissionMode": request.permission_mode.as_str(),
            "resumeSessionId": request.resume_session_id,
        }),
        sink,
    )?;

    let mut session_id: Option<String> = None;
    let mut output = String::new();

    loop {
        let frame = read_ndjson_line(reader, sink)?;
        match frame["type"].as_str() {
            Some("session") => {
                if let Some(id) = frame["sessionId"].as_str().filter(|s| !s.is_empty()) {
                    session_id = Some(id.to_owned());
                    sink.on_event(ProviderEvent::SessionBound {
                        session_id: id.to_owned(),
                    });
                }
            }
            Some("delta") => {
                if let Some(text) = frame["text"].as_str() {
                    output.push_str(text);
                    sink.on_event(ProviderEvent::Delta {
                        text: text.to_owned(),
                    });
                }
            }
            Some("permission_request") => {
                let action = frame["action"].as_str().unwrap_or("unknown");
                match request.permission_mode {
                    PermissionMode::ReadOnly if action != "read" => {
                        return Err(CliError::PermissionDenied(format!(
                            "Action '{action}' denied under read_only permission mode."
                        )));
                    }
                    PermissionMode::ApprovalRequired => {
                        return Err(CliError::PermissionDenied(format!(
                            "Action '{action}' denied fail-closed under approval_required permission mode."
                        )));
                    }
                    _ => {}
                }
            }
            Some("error") => {
                let code = frame["code"].as_str().unwrap_or("");
                let message = frame["message"]
                    .as_str()
                    .unwrap_or("CLI/NDJSON provider reported an error.")
                    .to_owned();
                if code == "permission_denied" {
                    return Err(CliError::PermissionDenied(message));
                }
                return Err(CliError::Protocol(message));
            }
            Some("result") => {
                let final_session = frame["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or(session_id);
                return Ok((final_session, output));
            }
            _ => {
                return Err(CliError::Protocol(
                    "Unexpected CLI/NDJSON frame type.".to_owned(),
                ));
            }
        }
    }
}

pub(crate) fn maybe_run_synthetic_cli_ndjson_provider() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?.into_string().ok()?;
    if args.next().is_some() || first != SYNTHETIC_CLI_NDJSON_PROVIDER_ARG {
        return None;
    }
    Some(run_synthetic_cli_ndjson_provider())
}

fn run_synthetic_cli_ndjson_provider() -> ExitCode {
    if process_ownership::has_sensitive_core_env() {
        eprintln!(
            "Synthetic CLI/NDJSON provider refused to run with Core secret environment variables."
        );
        return ExitCode::FAILURE;
    }

    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    let mut first_line = String::new();
    if stdin.lock().read_line(&mut first_line).unwrap_or(0) == 0 {
        return ExitCode::FAILURE;
    }
    let Ok(req) = serde_json::from_str::<Value>(first_line.trim_end()) else {
        let _ = write_ndjson(
            &mut stdout,
            &json!({ "type": "error", "code": "parse_error", "message": "Invalid NDJSON request" }),
        );
        return ExitCode::FAILURE;
    };

    let run_id = req["runId"].as_str().unwrap_or("unknown");
    let prompt = req["prompt"].as_str().unwrap_or("");
    let permission_mode = req["permissionMode"].as_str().unwrap_or("workspace_write");
    let resume_session = req["resumeSessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let (session_id, resumed) = match resume_session {
        Some(existing) => (existing, true),
        None => (format!("cli-sess-{run_id}"), false),
    };

    if write_ndjson(
        &mut stdout,
        &json!({ "type": "session", "sessionId": session_id }),
    )
    .is_err()
    {
        return ExitCode::FAILURE;
    }

    if prompt.contains("[request-permission]")
        || (permission_mode == "approval_required" && prompt.contains("[write-action]"))
    {
        let _ = write_ndjson(
            &mut stdout,
            &json!({ "type": "permission_request", "action": "write" }),
        );
    }

    if prompt.contains("[deny-permission]")
        || (permission_mode == "read_only" && prompt.contains("[write-action]"))
    {
        let _ = write_ndjson(
            &mut stdout,
            &json!({
                "type": "error",
                "code": "permission_denied",
                "message": "CLI/NDJSON permission constraint violated"
            }),
        );
        return ExitCode::SUCCESS;
    }

    if prompt.contains("[crash-midstream]") {
        let _ = write_ndjson(
            &mut stdout,
            &json!({ "type": "delta", "text": "cli-partial-before-crash" }),
        );
        std::process::exit(43);
    }

    if prompt.contains("[slow-cancel]") {
        let grandchild_pid = process_ownership::spawn_synthetic_leaf_grandchild().unwrap_or(0);
        let _ = write_ndjson(
            &mut stdout,
            &json!({
                "type": "delta",
                "text": format!("pids:{}:{}", std::process::id(), grandchild_pid)
            }),
        );
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    let prefix = if resumed {
        format!("resumed({session_id}): ")
    } else {
        "cli-ndjson-echo: ".to_owned()
    };
    if write_ndjson(&mut stdout, &json!({ "type": "delta", "text": prefix })).is_err() {
        return ExitCode::FAILURE;
    }
    if prompt.contains("[slow-stream]") {
        std::thread::sleep(Duration::from_millis(80));
    }
    if write_ndjson(&mut stdout, &json!({ "type": "delta", "text": prompt })).is_err() {
        return ExitCode::FAILURE;
    }
    if write_ndjson(
        &mut stdout,
        &json!({
            "type": "result",
            "sessionId": session_id,
            "stopReason": "end_turn"
        }),
    )
    .is_err()
    {
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn write_ndjson(stdout: &mut impl Write, payload: &Value) -> io::Result<()> {
    writeln!(stdout, "{payload}")?;
    stdout.flush()
}
