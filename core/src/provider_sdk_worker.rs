use std::sync::Arc;
use crate::unattended;
use crate::provider_session::{LiveSession, ProviderSession};
use crate::project_launch::ProjectLaunch;
use crate::process_ownership::{self, TERMINATE_TIMEOUT};
use crate::provider::{
    Decision, DecisionOption, FailureKind, PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities,
    ProviderEvent, ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

pub(crate) const SYNTHETIC_SDK_WORKER_ARG: &str = "--synthetic-sdk-worker";

pub(crate) struct SdkWorkerAdapter {
    id: String,
    executable: Option<PathBuf>,
    args: Vec<String>,
    working_dir: Option<PathBuf>,
    capabilities: ProviderCapabilities,
}

impl SdkWorkerAdapter {
    pub(crate) fn synthetic() -> Self {
        Self {
            id: "sdk-worker-synthetic".to_owned(),
            executable: None,
            args: vec![SYNTHETIC_SDK_WORKER_ARG.to_owned()],
            working_dir: None,
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::SdkStream,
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

    pub(crate) fn claude(node: PathBuf, worker: PathBuf, cli: PathBuf, working_dir: PathBuf) -> Self {
        Self {
            id: "claude".to_owned(),
            executable: Some(node),
            args: vec![worker.to_string_lossy().into_owned(), cli.to_string_lossy().into_owned()],
            working_dir: Some(working_dir),
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::SdkStream,
                auth_verified: true,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                supports_background_tasks: true,
                allowed_permission_modes: vec![
                    PermissionMode::Plan,
                    PermissionMode::ReadOnly,
                    PermissionMode::WorkspaceWrite,
                    PermissionMode::ApprovalRequired,
                    PermissionMode::FullAccess,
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

impl ProviderAdapter for SdkWorkerAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    fn runs_in_places(&self) -> bool {
        self.id == "claude"
    }

    /// Claude's worker keeps its session; the synthetic one runs once per run.
    fn open_session(&self, project: Option<&ProjectLaunch>) -> Option<io::Result<Arc<dyn LiveSession>>> {
        let node = self.executable.as_ref()?;
        let spawned = process_ownership::spawn_owned_stdio_process(
            node,
            &self.args,
            project.map(|project| project.working_dir.as_path()).or(self.working_dir.as_deref()),
        );
        Some(spawned.map(|process| Arc::new(ProviderSession::new(process.control, process.stdin, process.stdout)) as Arc<dyn LiveSession>))
    }

    fn execute(&self, request: ProviderRunRequest, sink: &dyn ProviderSink) {
        let exe = match self.resolve_executable() {
            Ok(exe) => exe,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not resolve SDK Worker executable: {err}"),
                });
                return;
            }
        };

        let spawned = match process_ownership::spawn_owned_stdio_process(
            &exe, &self.args, request.working_dir(self.working_dir.as_deref()),
        ) {
            Ok(proc) => proc,
            Err(err) => {
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::SpawnFailed,
                    message: format!("Could not spawn SDK Worker process: {err}"),
                });
                return;
            }
        };

        let control = spawned.control;
        sink.on_process_started(control.clone());

        let mut writer = spawned.stdin;
        let mut reader = BufReader::new(spawned.stdout);

        let result = run_sdk_worker_session(&request, &mut writer, &mut reader, sink);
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
                            message: format!("SDK Worker exited with non-zero status {code}."),
                        });
                    }
                }
            }
            Err(WorkerError::Cancelled) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
            Err(WorkerError::PermissionDenied(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::PermissionDenied,
                    message,
                });
            }
            Err(WorkerError::WorkerCrashed(explicit_message)) => {
                let exit_code = control.wait_for_exit(Duration::from_secs(2)).ok().flatten();
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                let message = match (explicit_message, exit_code) {
                    (Some(msg), _) => msg,
                    (None, Some(code)) => format!("SDK Worker crashed with exit code {code}."),
                    (None, None) => "SDK Worker terminated unexpectedly.".to_owned(),
                };
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProcessCrashed,
                    message,
                });
            }
            Err(WorkerError::Protocol(message)) => {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message,
                });
            }
        }
    }
}

pub(crate) enum WorkerError {
    Cancelled,
    PermissionDenied(String),
    WorkerCrashed(Option<String>),
    Protocol(String),
}

fn send_worker_frame(
    writer: &mut impl Write,
    payload: &Value,
    sink: &dyn ProviderSink,
) -> Result<(), WorkerError> {
    if sink.is_cancelled() {
        return Err(WorkerError::Cancelled);
    }
    if writeln!(writer, "{payload}").is_err() || writer.flush().is_err() {
        if sink.is_cancelled() {
            return Err(WorkerError::Cancelled);
        }
        return Err(WorkerError::WorkerCrashed(None));
    }
    Ok(())
}

fn read_worker_frame(
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<Value, WorkerError> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            if sink.is_cancelled() {
                Err(WorkerError::Cancelled)
            } else {
                Err(WorkerError::WorkerCrashed(None))
            }
        }
        Ok(_) => serde_json::from_str::<Value>(line.trim_end())
            .map_err(|err| WorkerError::Protocol(format!("Invalid SDK Worker JSON frame: {err}"))),
        Err(_) => {
            if sink.is_cancelled() {
                Err(WorkerError::Cancelled)
            } else {
                Err(WorkerError::WorkerCrashed(None))
            }
        }
    }
}

/// Puts a worker's question or tool request to the person and returns the decision.
pub(crate) fn answer_tool_frame(
    frame: &Value,
    permission_mode: PermissionMode,
    place: Option<&std::path::Path>,
    writer: &mut impl Write,
    sink: &dyn ProviderSink,
) -> Result<(), WorkerError> {
    let asks = matches!(frame["type"].as_str(), Some("ask_user" | "ask_plan" | "can_use_tool"));
    if asks && frame["requestId"].is_string()
        && let Some(commands) = sink.unattended()
    {
        let allow = frame["type"] == "can_use_tool"
            && permission_mode == PermissionMode::WorkspaceWrite
            && unattended::tool_allowed(&commands, frame["toolName"].as_str().unwrap_or(""), &frame["input"]);
        let mut reply = json!({ "type": "tool_decision", "requestId": frame["requestId"], "allow": allow });
        if !allow {
            reply["message"] = json!(unattended::refusal(&commands));
            // A plan sent back with words keeps the turn going.
            reply["feedback"] = reply["message"].clone();
        }
        return send_worker_frame(writer, &reply, sink);
    }
    match frame["type"].as_str() {
            Some("ask_user") => {
                let request_id = frame["requestId"].clone();
                let mut answers = serde_json::Map::new();
                let mut delivered = Vec::new();
                for item in frame["questions"].as_array().into_iter().flatten() {
                    let Some(question) = item["question"].as_str() else { continue };
                    let options = item["options"].as_array().into_iter().flatten()
                        .filter_map(Value::as_str)
                        .map(|label| DecisionOption { id: label.to_owned(), label: label.to_owned(), refuses: false, scope: None, ambiguous: false })
                        .collect();
                    let answer = sink.request_decision(Decision {
                        kind: "question",
                        subject: None,
                        operation: None,
                        question: question.to_owned(),
                        options,
                    }).ok_or(WorkerError::Cancelled)?;
                    answers.insert(question.to_owned(), json!(answer.value));
                    delivered.push(answer);
                }
                let sent = send_worker_frame(writer, &json!({
                    "type": "tool_decision", "requestId": request_id,
                    "allow": true, "answers": answers,
                }), sink);
                for answer in &delivered {
                    sink.answer_delivered(answer, sent.is_ok());
                }
                sent?;
            }
            Some("ask_plan") if frame["requestId"].is_string() => {
                let plan = frame["plan"].as_str().unwrap_or_default();
                let answer = sink.request_decision(Decision {
                    kind: "plan",
                    subject: None,
                    operation: None,
                    question: plan.to_owned(),
                    options: Vec::new(),
                }).ok_or(WorkerError::Cancelled)?;
                // `approved:<mode>` carries on in that mode; `feedback:<words>` sends the plan back;
                // anything else leaves the plan unanswered and ends the turn.
                let reply = if let Some(mode) = answer.value.strip_prefix("approved:") {
                    let mode = match PermissionMode::parse(mode) {
                        Ok(PermissionMode::Plan) | Err(_) => PermissionMode::ApprovalRequired,
                        Ok(mode) => mode,
                    };
                    json!({ "allow": true, "mode": mode.as_str() })
                } else if let Some(words) = answer.value.strip_prefix("feedback:") {
                    json!({ "allow": false, "feedback": words })
                } else {
                    json!({ "allow": false })
                };
                let mut reply = reply;
                reply["type"] = json!("tool_decision");
                reply["requestId"] = frame["requestId"].clone();
                let sent = send_worker_frame(writer, &reply, sink);
                sink.answer_delivered(&answer, sent.is_ok());
                sent?;
            }
            Some("can_use_tool")
                if frame["requestId"].is_string()
                    && !matches!(permission_mode, PermissionMode::ReadOnly | PermissionMode::Plan) =>
            {
                let tool = frame["toolName"].as_str().unwrap_or("unknown");
                let detail = frame.get("input").filter(|input| !input.is_null())
                    .map(|input| format!("\n{input}"))
                    .unwrap_or_default();
                let mut decision = Decision::approval(format!("Allow {tool}?{detail}"))
                    .about("tool", crate::provider::tool_name(tool));
                // Known again only by the tool and by something of what it is to do, words about it aside.
                let tool_name = frame["toolName"].as_str().filter(|tool| !tool.is_empty());
                if let (Some(tool), Some(input)) = (tool_name, frame["input"].as_object()) {
                    let shell = matches!(tool, "Bash" | "PowerShell");
                    let mut rest = input.clone();
                    rest.remove("description");
                    let told = match shell {
                        true => rest.get("command").is_some_and(Decision::says_something),
                        false => rest.values().any(Decision::says_something),
                    };
                    // The agent's own words about a command differ each time it asks.
                    let input = if shell { rest } else { input.clone() };
                    if told {
                        decision = decision.of("claude", tool, place, &Value::Object(input));
                    }
                }
                let answer = sink.request_decision(decision).ok_or(WorkerError::Cancelled)?;
                let sent = send_worker_frame(writer, &json!({
                    "type": "tool_decision", "requestId": frame["requestId"],
                    "allow": answer.value == "allow",
                }), sink);
                sink.answer_delivered(&answer, sent.is_ok());
                sent?;
            }
            Some("can_use_tool") => {
                let tool = frame["toolName"].as_str().unwrap_or("unknown");
                let action = frame["action"].as_str().unwrap_or("write");
                match permission_mode {
                    PermissionMode::ReadOnly | PermissionMode::Plan if action != "read" => {
                        return Err(WorkerError::PermissionDenied(format!(
                            "Tool '{tool}' ({action}) denied under read_only permission mode."
                        )));
                    }
                    PermissionMode::ApprovalRequired => {
                        return Err(WorkerError::PermissionDenied(format!(
                            "Tool '{tool}' ({action}) sent no request ID, so it cannot be approved."
                        )));
                    }
                    _ => {}
                }
            }
            _ => {}
    }
    Ok(())
}

fn run_sdk_worker_session(
    request: &ProviderRunRequest,
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    sink: &dyn ProviderSink,
) -> Result<(String, String), WorkerError> {
    // 1. Initialize isolated SDK worker session
    send_worker_frame(
        writer,
        &json!({
            "type": "init",
            "runId": request.run_id,
            "threadId": request.thread_id,
            "permissionMode": request.permission_mode.as_str(),
            "resumeSessionId": request.resume_session_id,
        }),
        sink,
    )?;
    let ready = read_worker_frame(reader, sink)?;
    if ready["type"].as_str() != Some("ready") {
        let message = ready["message"]
            .as_str()
            .unwrap_or("SDK Worker failed during init.")
            .to_owned();
        return Err(WorkerError::Protocol(message));
    }
    let session_id = ready["sessionId"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let id = session_id.clone()
        .ok_or_else(|| WorkerError::Protocol("SDK Worker ready frame missing sessionId".to_owned()))?;
    sink.on_event(ProviderEvent::SessionBound { session_id: id });

    // 2. Dispatch query to worker
    send_worker_frame(
        writer,
        &json!({
            "type": "query",
            "sessionId": session_id,
            "prompt": request.prompt,
            "images": crate::turn_images::ProviderImage::frame(&request.images),
            "model": request.model,
            "reasoning": request.reasoning,
            "mcpServers": request.mcp_servers.iter()
                .map(|server| (server.name.clone(), server.sdk_config()))
                .collect::<serde_json::Map<String, Value>>(),
            "permissionMode": request.permission_mode.as_str(),
        }),
        sink,
    )?;

    let mut output = String::new();
    loop {
        let frame = read_worker_frame(reader, sink)?;
        match frame["type"].as_str() {
            Some("stream_delta") => {
                if let Some(text) = frame["text"].as_str() {
                    output.push_str(text);
                    sink.on_event(ProviderEvent::Delta {
                        text: text.to_owned(),
                    });
                }
            }
            Some("ask_user" | "ask_plan" | "can_use_tool") => {
                let place = request.project.as_ref().map(|project| project.working_dir.as_path());
                answer_tool_frame(&frame, request.permission_mode, place, writer, sink)?;
            }
            Some("worker_error") => {
                let code = frame["code"].as_str().unwrap_or("");
                let message = frame["message"]
                    .as_str()
                    .unwrap_or("SDK Worker reported an error.")
                    .to_owned();
                match code {
                    "permission_denied" => return Err(WorkerError::PermissionDenied(message)),
                    "worker_crashed" => return Err(WorkerError::WorkerCrashed(Some(message))),
                    _ => return Err(WorkerError::Protocol(message)),
                }
            }
            Some("query_complete") => {
                let final_session = frame["sessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or(session_id)
                    .ok_or_else(|| WorkerError::Protocol("SDK Worker completed without a session ID.".into()))?;
                return Ok((final_session, output));
            }
            _ => {
                return Err(WorkerError::Protocol(
                    "Unexpected SDK Worker frame type.".to_owned(),
                ));
            }
        }
    }
}

pub(crate) fn maybe_run_synthetic_sdk_worker() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?.into_string().ok()?;
    if args.next().is_some() || first != SYNTHETIC_SDK_WORKER_ARG {
        return None;
    }
    Some(run_synthetic_sdk_worker())
}

fn run_synthetic_sdk_worker() -> ExitCode {
    if process_ownership::has_sensitive_core_env() {
        eprintln!("Synthetic SDK Worker refused to run with Core secret environment variables.");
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
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            let _ = write_frame(
                &mut stdout,
                &json!({
                    "type": "worker_error",
                    "code": "parse_error",
                    "message": "Invalid SDK Worker frame"
                }),
            );
            return ExitCode::FAILURE;
        };

        match frame["type"].as_str() {
            Some("init") => {
                let run_id = frame["runId"].as_str().unwrap_or("unknown");
                let resume = frame["resumeSessionId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                match resume {
                    Some(existing) => {
                        session_id = existing;
                        resumed = true;
                    }
                    None => {
                        session_id = format!("sdk-sess-{run_id}");
                        resumed = false;
                    }
                }
                if write_frame(
                    &mut stdout,
                    &json!({ "type": "ready", "sessionId": session_id, "resumed": resumed }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
            }
            Some("query") => {
                let prompt = frame["prompt"].as_str().unwrap_or("");
                let permission_mode = frame["permissionMode"]
                    .as_str()
                    .unwrap_or("workspace_write");

                if prompt.contains("[request-tool]")
                    || (permission_mode == "approval_required" && prompt.contains("[write-action]"))
                {
                    if write_frame(
                        &mut stdout,
                        &json!({
                            "type": "can_use_tool",
                            "toolName": "Write",
                            "action": "write"
                        }),
                    )
                    .is_err()
                    {
                        return ExitCode::FAILURE;
                    }
                }

                if permission_mode == "approval_required" && prompt.contains("[await-decision]") {
                    let _ = write_frame(
                        &mut stdout,
                        &json!({
                            "type": "can_use_tool", "requestId": "synthetic-1",
                            "toolName": "Write", "input": { "file_path": "synthetic.md" }
                        }),
                    );
                    let reply = lines
                        .next()
                        .and_then(Result::ok)
                        .and_then(|line| serde_json::from_str::<Value>(&line).ok())
                        .unwrap_or_default();
                    let chosen = if reply["allow"] == true { "allow" } else { "deny" };
                    let _ = write_frame(
                        &mut stdout,
                        &json!({ "type": "stream_delta", "text": format!("decision:{chosen};") }),
                    );
                }

                if prompt.contains("[deny-permission]")
                    || (permission_mode == "read_only" && prompt.contains("[write-action]"))
                {
                    let _ = write_frame(
                        &mut stdout,
                        &json!({
                            "type": "worker_error",
                            "code": "permission_denied",
                            "message": "SDK Worker permission constraint violated"
                        }),
                    );
                    return ExitCode::SUCCESS;
                }

                if prompt.contains("[crash-midstream]") {
                    let _ = write_frame(
                        &mut stdout,
                        &json!({ "type": "stream_delta", "text": "sdk-partial-before-crash" }),
                    );
                    std::process::exit(45);
                }

                if prompt.contains("[slow-cancel]") {
                    let grandchild_pid =
                        process_ownership::spawn_synthetic_leaf_grandchild().unwrap_or(0);
                    let _ = write_frame(
                        &mut stdout,
                        &json!({
                            "type": "stream_delta",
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
                    "sdk-worker-echo: ".to_owned()
                };
                if write_frame(&mut stdout, &json!({ "type": "stream_delta", "text": prefix }))
                    .is_err()
                {
                    return ExitCode::FAILURE;
                }
                if prompt.contains("[slow-stream]") {
                    std::thread::sleep(Duration::from_millis(80));
                }
                if write_frame(&mut stdout, &json!({ "type": "stream_delta", "text": prompt }))
                    .is_err()
                {
                    return ExitCode::FAILURE;
                }
                if write_frame(
                    &mut stdout,
                    &json!({
                        "type": "query_complete",
                        "sessionId": session_id,
                        "stopReason": "end_turn"
                    }),
                )
                .is_err()
                {
                    return ExitCode::FAILURE;
                }
                return ExitCode::SUCCESS;
            }
            _ => {
                let _ = write_frame(
                    &mut stdout,
                    &json!({
                        "type": "worker_error",
                        "code": "unknown_frame",
                        "message": "Unknown SDK Worker frame"
                    }),
                );
                return ExitCode::FAILURE;
            }
        }
    }
    ExitCode::SUCCESS
}

fn write_frame(stdout: &mut impl Write, payload: &Value) -> io::Result<()> {
    writeln!(stdout, "{payload}")?;
    stdout.flush()
}

#[cfg(test)]
mod plan_tests {
    use super::*;
    use crate::process_ownership::OwnedProcessControl;
    use crate::provider::Answer;
    use std::sync::Mutex;

    /// A person who answers every decision with the same words, and remembers what was asked.
    struct Person {
        says: &'static str,
        asked: Mutex<Vec<Decision>>,
    }

    impl ProviderSink for Person {
        fn on_process_started(&self, _control: Arc<OwnedProcessControl>) {}
        fn on_event(&self, _event: ProviderEvent) {}
        fn is_cancelled(&self) -> bool { false }
        fn request_decision(&self, decision: Decision) -> Option<Answer> {
            self.asked.lock().unwrap().push(decision);
            Some(Answer { inbox_id: "local-1".into(), value: self.says.into() })
        }
        fn answer_delivered(&self, _answer: &Answer, _delivered: bool) {}
    }

    fn ask(says: &'static str) -> (Value, Vec<Decision>) {
        let person = Person { says, asked: Mutex::new(Vec::new()) };
        let mut written = Vec::new();
        let frame = json!({ "type": "ask_plan", "requestId": "claude-1", "plan": "# Plan\n1. Do it" });
        assert!(answer_tool_frame(&frame, PermissionMode::Plan, None, &mut written, &person).is_ok());
        let reply = serde_json::from_slice(&written).unwrap();
        (reply, person.asked.into_inner().unwrap())
    }

    #[test]
    fn puts_the_plan_to_the_person_whole_and_not_as_an_approval_of_a_tool() {
        let (_, asked) = ask("approved:workspace_write");
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].kind, "plan");
        assert_eq!(asked[0].question, "# Plan\n1. Do it");
    }

    #[test]
    fn carries_on_in_the_mode_the_person_chose() {
        let (reply, _) = ask("approved:workspace_write");
        assert_eq!(reply, json!({
            "type": "tool_decision", "requestId": "claude-1", "allow": true, "mode": "workspace_write",
        }));
    }

    #[test]
    fn never_leaves_planning_into_planning_again() {
        let (reply, _) = ask("approved:plan");
        assert_eq!(reply["allow"], true);
        assert_eq!(reply["mode"], "approval_required");
    }

    #[test]
    fn sends_the_plan_back_with_the_words_it_was_refused_with() {
        let (reply, _) = ask("feedback:Also cover the tests");
        assert_eq!(reply["allow"], false);
        assert_eq!(reply["feedback"], "Also cover the tests");
    }

    #[test]
    fn treats_any_other_answer_as_no_approval() {
        let (reply, _) = ask("approve");
        assert_eq!(reply["allow"], false);
        assert!(reply.get("feedback").is_none());
    }
}
