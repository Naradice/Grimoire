//! A `codex app-server` kept while a command it started is still running in its
//! terminal. Codex does not speak when such a command ends, so Core starts the turn
//! that reports it.

use crate::process_ownership::{self, OwnedProcessControl, TERMINATE_TIMEOUT};
use crate::provider::{FailureKind, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::provider_app_server::{self, AppServerError};
use crate::provider_session::{
    FrameWriter, LiveSession, Pipe, SessionHost, TurnOutcome, ended_message, json_frames, lock,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

pub(crate) const SYNTHETIC_CODEX_SESSION_ARG: &str = "--synthetic-codex-session-provider";
/// How long an interrupted turn or a task stop may take before the process is ended.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// How much of a command's output the reporting turn is given.
const OUTPUT_TAIL: usize = 2000;
/// Core sees only Codex's own terminals, and Codex left to itself may detach a
/// command from them.
const BACKGROUND_INSTRUCTIONS: &str = "When the person asks you to run a command in the \
    background, run it with exec_command and a yield_time_ms of 1000, then leave its session \
    running and end your turn. Do not detach it with Start-Process, Start-Job, nohup or \"&\": \
    Grimoire cannot follow a detached process, so it could never report the result. Grimoire \
    starts a new turn for you when the command ends.";

/// A command that ended after the turn that left it running.
struct Finished {
    process: String,
    command: String,
    exit_code: Option<i64>,
    output: String,
}

/// A command still in Codex's terminal.
struct Terminal {
    /// Names the item whose completion ends it.
    item: String,
    command: String,
}

/// What only the thread reading the process's output touches.
struct Reader {
    frames: Receiver<Value>,
    thread: Option<String>,
    /// The first turn's request: the thread's permissions come from it.
    request: Option<ProviderRunRequest>,
    next_id: i64,
    /// Commands a turn ended without, by process id: the session's tasks.
    left: BTreeMap<String, Terminal>,
    finished: Vec<Finished>,
    file_changes: BTreeMap<String, String>,
}

impl Reader {
    fn receive(&self) -> io::Result<Value> {
        self.frames.recv().map_err(|_| io::ErrorKind::UnexpectedEof.into())
    }

    fn id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    /// Keeps track of commands, whichever exchange their events arrive in.
    fn note(&mut self, msg: &Value) {
        let item = &msg["params"]["item"];
        let started = msg["method"] == "item/started";
        if started && item["type"] == "fileChange" {
            if let (Some(id), Some(changes)) = (item["id"].as_str(), item["changes"].as_array()) {
                let paths: Vec<&str> = changes.iter().filter_map(|change| change["path"].as_str()).collect();
                self.file_changes.insert(id.to_owned(), paths.join(", "));
            }
        }
        if msg["method"] != "item/completed" || item["type"] != "commandExecution" {
            return;
        }
        let ended = self.left.iter()
            .find(|(_, terminal)| item["id"] == terminal.item.as_str())
            .map(|(process, _)| process.clone());
        if let Some((process, terminal)) = ended.and_then(|process| self.left.remove_entry(&process)) {
            let output = item["aggregatedOutput"].as_str().unwrap_or("");
            let skipped = output.chars().count().saturating_sub(OUTPUT_TAIL);
            self.finished.push(Finished {
                process,
                command: terminal.command,
                exit_code: item["exitCode"].as_i64(),
                output: output.chars().skip(skipped).collect(),
            });
        }
    }

    /// Takes on what Codex still lists. One already tracked stays until it completes.
    fn keep(&mut self, listed: &Value) {
        for terminal in listed["data"].as_array().into_iter().flatten() {
            let (Some(process), Some(item)) = (terminal["processId"].as_str(), terminal["itemId"].as_str())
            else {
                continue;
            };
            let command = terminal["command"].as_str().unwrap_or("(unnamed command)");
            self.left.entry(process.to_owned()).or_insert_with(|| Terminal {
                item: item.to_owned(),
                command: command.to_owned(),
            });
        }
    }

    fn tasks(&self) -> Vec<String> {
        let finished = self.finished.iter().map(|done| done.process.clone());
        self.left.keys().cloned().chain(finished).collect()
    }
}

/// Which run the process is working on, and what is needed to interrupt it: the
/// reader is held by the turn, so the turn leaves it here.
#[derive(Default)]
struct Turns {
    speaking: Option<String>,
    thread: Option<String>,
    codex_turn: Option<String>,
    interrupt_requested: bool,
}

pub(crate) struct CodexSession {
    control: Arc<OwnedProcessControl>,
    writer: Mutex<Pipe>,
    reader: Mutex<Reader>,
    turns: Mutex<Turns>,
    working_dir: Option<PathBuf>,
    /// Counts finished exchanges, so a watchdog can tell that its own one ended.
    answered: Arc<AtomicU64>,
}

fn protocol_error() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

impl CodexSession {
    pub(crate) fn open(executable: &Path, args: &[String], working_dir: Option<PathBuf>) -> io::Result<Self> {
        let process = process_ownership::spawn_owned_stdio_process(executable, args, working_dir.as_deref())?;
        Ok(Self {
            control: process.control,
            writer: Mutex::new(Pipe(Some(process.stdin))),
            reader: Mutex::new(Reader {
                frames: json_frames(process.stdout),
                thread: None,
                request: None,
                next_id: 0,
                left: BTreeMap::new(),
                finished: Vec::new(),
                file_changes: BTreeMap::new(),
            }),
            turns: Mutex::default(),
            working_dir,
            answered: Arc::default(),
        })
    }

    fn send(&self, message: &Value) -> io::Result<()> {
        let mut pipe = lock(&self.writer);
        writeln!(pipe, "{message}")?;
        pipe.flush()
    }

    fn refuse(&self, msg: &Value) -> io::Result<()> {
        self.send(&json!({ "id": msg["id"], "error": {
            "code": -32601, "message": "Grimoire Core has no turn to answer this in."
        } }))
    }

    /// Sends a request and reads until its response.
    fn call(&self, reader: &mut Reader, method: &str, params: Value) -> io::Result<Value> {
        let id = reader.id();
        self.send(&json!({ "id": id, "method": method, "params": params }))?;
        loop {
            let msg = reader.receive()?;
            if msg.get("method").is_some() {
                if msg.get("id").is_some() {
                    self.refuse(&msg)?;
                } else {
                    reader.note(&msg);
                }
            } else if msg["id"].as_i64() == Some(id) {
                return msg.get("result").cloned().ok_or_else(|| {
                    io::Error::other(msg["error"]["message"].as_str().unwrap_or("Codex request failed.").to_owned())
                });
            }
        }
    }

    /// Ends the process if the exchange now in progress does not finish in time.
    fn watch_answer(&self) {
        let answered = self.answered.clone();
        let before = answered.load(Ordering::Acquire);
        let control = self.control.clone();
        std::thread::spawn(move || {
            std::thread::sleep(ANSWER_TIMEOUT);
            if answered.load(Ordering::Acquire) == before {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
        });
    }

    fn start_thread(&self, reader: &mut Reader, request: &ProviderRunRequest) -> io::Result<()> {
        self.call(reader, "initialize", json!({
            "clientInfo": { "name": "grimoire-core", "version": "0.1.0" },
            // Needed to stop one background terminal.
            "capabilities": { "experimentalApi": true },
        }))?;
        self.send(&json!({ "method": "initialized" }))?;
        let (method, mut params) =
            provider_app_server::codex_thread_request(request, self.working_dir.as_deref());
        params["developerInstructions"] = json!(BACKGROUND_INSTRUCTIONS);
        let result = self.call(reader, method, params)?;
        reader.thread = Some(result["thread"]["id"].as_str().ok_or_else(protocol_error)?.to_owned());
        reader.request = Some(request.clone());
        Ok(())
    }

    fn begin_speaking(&self, reader: &Reader, run_id: &str) {
        *lock(&self.turns) = Turns {
            speaking: Some(run_id.to_owned()),
            thread: reader.thread.clone(),
            ..Turns::default()
        };
    }

    fn end_speaking(&self) {
        *lock(&self.turns) = Turns::default();
    }

    /// Runs one Codex turn to its end. The caller has marked the run as speaking.
    fn drive(
        &self,
        reader: &mut Reader,
        prompt: &str,
        images: &[crate::turn_images::ProviderImage],
        model: Option<&str>,
        reasoning: Option<&str>,
        sink: &dyn ProviderSink,
        host: &dyn SessionHost,
    ) -> io::Result<TurnOutcome> {
        let thread = reader.thread.clone().ok_or_else(protocol_error)?;
        let request = reader.request.clone().ok_or_else(protocol_error)?;
        sink.on_event(ProviderEvent::SessionBound { session_id: thread.clone() });
        let mut params = json!({
            "threadId": thread, "input": crate::turn_images::codex_input(prompt, images)
        });
        if let Some(model) = model {
            params["model"] = json!(model);
        }
        if let Some(reasoning) = reasoning {
            params["effort"] = json!(reasoning);
        }
        // Asked ahead of the turn so the answer arrives while it is being read.
        // An account without limits answers with an error, which is left alone.
        let usage = reader.id();
        self.send(&json!({ "id": usage, "method": "account/rateLimits/read", "params": {} }))?;
        let id = reader.id();
        // The app-server compacts a thread on request; a message would be answered by the model.
        let compact = prompt.trim().eq_ignore_ascii_case("/compact");
        if compact {
            self.send(&json!({ "id": id, "method": "thread/compact/start", "params": { "threadId": thread } }))?;
        } else {
            self.send(&json!({ "id": id, "method": "turn/start", "params": params }))?;
        }
        let fail = |kind: FailureKind, message: String| {
            sink.on_event(ProviderEvent::Failed { kind, message });
            Err(protocol_error())
        };
        let mut output = String::new();
        let mut last_item = None;
        loop {
            let msg = reader.receive()?;
            if msg.get("method").is_some() && msg.get("id").is_some() {
                let mut writer = FrameWriter::new(&self.writer);
                match provider_app_server::answer_codex_request(
                    &request, &msg, &reader.file_changes, &mut writer, sink,
                ) {
                    Ok(()) => {}
                    // The turn is being cancelled: refuse and keep the session.
                    Err(AppServerError::Cancelled) => self.refuse(&msg)?,
                    Err(AppServerError::PermissionDenied(message)) => {
                        return fail(FailureKind::PermissionDenied, message);
                    }
                    Err(_) => return Err(protocol_error()),
                }
                continue;
            }
            if msg.get("method").is_none() {
                if msg["id"].as_i64() == Some(usage) && msg.get("result").is_some() {
                    host.rate_limit("account", &msg["result"], false);
                }
                if msg["id"].as_i64() != Some(id) {
                    continue;
                }
                // Compaction names no turn: it begins one of its own, which `turn/completed` ends.
                if compact && msg.get("result").is_some() {
                    continue;
                }
                let Some(turn) = msg["result"]["turn"]["id"].as_str() else {
                    let reason = msg["error"]["message"].as_str().unwrap_or("Codex did not start the turn.");
                    return fail(FailureKind::ProtocolError, reason.to_owned());
                };
                let mut turns = lock(&self.turns);
                turns.codex_turn = Some(turn.to_owned());
                if turns.interrupt_requested {
                    self.interrupt_turn(&thread, turn);
                }
                continue;
            }
            reader.note(&msg);
            let params = &msg["params"];
            // Names no thread, so it is read ahead of the check below.
            if msg["method"] == "account/rateLimits/updated" {
                host.rate_limit("account", params, true);
                continue;
            }
            if params["threadId"].as_str() != Some(thread.as_str()) {
                continue;
            }
            match msg["method"].as_str() {
                Some("item/agentMessage/delta") => {
                    if let Some(delta) = params["delta"].as_str() {
                        let text = crate::provider::append_message_delta(
                            &mut output, &mut last_item, params["itemId"].as_str(), delta,
                        );
                        sink.on_event(ProviderEvent::Delta { text });
                    }
                }
                Some(method @ ("item/started" | "item/completed")) => {
                    for event in activity_of(&params["item"], method == "item/started") {
                        sink.on_event(ProviderEvent::Activity { event });
                    }
                }
                Some("thread/tokenUsage/updated") => {
                    let last = &params["tokenUsage"]["last"];
                    let tokens = |key: &str| last[key].as_u64().unwrap_or(0);
                    let window = params["tokenUsage"]["modelContextWindow"].as_u64().unwrap_or(0);
                    // The prompt of the last call is what the context holds now.
                    if tokens("inputTokens") > 0 {
                        let mut usage = json!({
                            "contextTokens": tokens("inputTokens"),
                            "inputTokens": tokens("inputTokens"),
                            "cacheReadInputTokens": tokens("cachedInputTokens"),
                        });
                        if window > 0 {
                            usage["contextWindow"] = json!(window);
                        }
                        sink.on_event(ProviderEvent::ContextUsage { usage });
                    }
                }
                Some("turn/completed") => {
                    self.answered.fetch_add(1, Ordering::AcqRel);
                    if !matches!(params["turn"]["status"].as_str(), Some("completed" | "interrupted")) {
                        let reason = params["turn"]["error"]["message"].as_str()
                            .unwrap_or("Codex turn ended without completion.");
                        return fail(FailureKind::ProtocolError, reason.to_owned());
                    }
                    let listed = self.call(
                        reader, "thread/backgroundTerminals/list", json!({ "threadId": thread }),
                    )?;
                    reader.keep(&listed);
                    return Ok(TurnOutcome { session_id: thread, output, live_tasks: reader.tasks() });
                }
                _ => {}
            }
        }
    }

    fn interrupt_turn(&self, thread: &str, turn: &str) {
        self.watch_answer();
        // The response is skipped by the loop reading the turn.
        let _ = self.send(&json!({
            "id": "interrupt", "method": "turn/interrupt",
            "params": { "threadId": thread, "turnId": turn },
        }));
    }

    /// Starts the turn that reports the commands that have ended.
    fn report(&self, reader: &mut Reader, host: &dyn SessionHost) -> io::Result<()> {
        let (run_id, sink) = host
            .start_woken()
            .ok_or_else(|| io::Error::other("The woken turn could not be recorded."))?;
        let done = std::mem::take(&mut reader.finished);
        for command in &done {
            let status = if command.exit_code == Some(0) { "completed" } else { "failed" };
            host.task_status(&command.process, status);
        }
        self.begin_speaking(reader, &run_id);
        let outcome = self.drive(reader, &report_prompt(&done), &[], None, None, sink.as_ref(), host);
        self.end_speaking();
        match outcome {
            Ok(outcome) => {
                host.finish_woken(sink.as_ref(), &run_id, Ok(outcome));
                Ok(())
            }
            Err(error) => {
                host.finish_woken(sink.as_ref(), &run_id, Err(ended_message(None)));
                Err(error)
            }
        }
    }
}

fn report_prompt(done: &[Finished]) -> String {
    let mut prompt = "[Grimoire Core] A command you left running in the background has finished. \
        This message is automatic; the person has not written anything.\n"
        .to_owned();
    for command in done {
        let exit = command.exit_code.map_or_else(|| "unknown".to_owned(), |code| code.to_string());
        prompt.push_str(&format!("\nCommand: {}\nExit code: {exit}\n", command.command));
        if !command.output.trim().is_empty() {
            prompt.push_str(&format!("End of its output:\n{}\n", command.output.trim_end()));
        }
    }
    prompt.push_str(
        "\nTell the person the result. Do not start new work, or resume work that was cancelled, \
         unless their earlier request asked for it.",
    );
    prompt
}

impl LiveSession for CodexSession {
    fn pid(&self) -> u32 {
        self.control.pid()
    }

    fn exited(&self) -> bool {
        matches!(self.control.wait_for_exit(Duration::ZERO), Ok(Some(_)))
    }

    fn close(&self) {
        // Codex ends when its input does, after it has written the conversation.
        lock(&self.writer).0 = None;
        let _ = self.control.wait_for_exit(CLOSE_TIMEOUT);
        self.terminate();
    }

    fn terminate(&self) {
        self.control.terminate_and_reap(TERMINATE_TIMEOUT);
    }

    /// Core never sends a turn while another is being reported.
    fn has_sent_turn(&self) -> bool {
        false
    }

    fn is_working_on(&self, run_id: &str) -> bool {
        lock(&self.turns).speaking.as_deref() == Some(run_id)
    }

    fn turn(
        &self,
        request: &ProviderRunRequest,
        sink: &dyn ProviderSink,
        host: &dyn SessionHost,
    ) -> io::Result<Option<TurnOutcome>> {
        let mut reader = lock(&self.reader);
        if reader.thread.is_none() {
            if let Err(error) = self.start_thread(&mut reader, request) {
                // Said here, or the run would only report that the session ended.
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message: error.to_string(),
                });
                return Err(error);
            }
        }
        // Marked before the check: a cancel either stops the turn or follows it.
        self.begin_speaking(&reader, &request.run_id);
        if sink.is_cancelled() {
            self.end_speaking();
            return Ok(None);
        }
        let outcome = self.drive(&mut reader, &request.prompt, &request.images, request.model.as_deref(), request.reasoning.as_deref(), sink, host);
        self.end_speaking();
        outcome.map(Some)
    }

    fn listen(&self, host: &dyn SessionHost, wait: Duration) -> io::Result<()> {
        let mut reader = match self.reader.try_lock() {
            Ok(reader) => reader,
            Err(TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        if reader.thread.is_none() {
            return Ok(());
        }
        // Claimed like a turn, so none starts while the report is made.
        if !reader.finished.is_empty() && host.claim_idle() {
            return self.report(&mut reader, host);
        }
        match reader.frames.recv_timeout(wait) {
            Ok(msg) if msg.get("method").is_some() && msg.get("id").is_some() => self.refuse(&msg),
            Ok(msg) => {
                if msg["method"] == "account/rateLimits/updated" {
                    host.rate_limit("account", &msg["params"], true);
                }
                reader.note(&msg);
                Ok(())
            }
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    fn interrupt(&self, run_id: &str) {
        let mut turns = lock(&self.turns);
        if turns.speaking.as_deref() != Some(run_id) {
            return;
        }
        turns.interrupt_requested = true;
        if let (Some(thread), Some(turn)) = (&turns.thread, &turns.codex_turn) {
            self.interrupt_turn(thread, turn);
        }
    }

    fn stop_task(&self, task_id: &str, _host: &dyn SessionHost) -> io::Result<Vec<String>> {
        let mut reader = lock(&self.reader);
        let thread = reader.thread.clone().ok_or_else(protocol_error)?;
        self.watch_answer();
        self.call(&mut reader, "thread/backgroundTerminals/terminate",
            json!({ "threadId": thread, "processId": task_id }))?;
        self.answered.fetch_add(1, Ordering::AcqRel);
        reader.left.remove(task_id);
        reader.finished.retain(|done| done.process != task_id);
        Ok(reader.tasks())
    }
}

/// What an item says to show, in the shapes the plugin draws for Claude: a call when it
/// starts and its result when it ends. A picture of the work, so every text is cut short.
fn activity_of(item: &Value, started: bool) -> Vec<Value> {
    fn clip(text: &str) -> String {
        const LIMIT: usize = 4_000;
        match text.char_indices().nth(LIMIT) {
            Some((end, _)) => format!("{}…", &text[..end]),
            None => text.to_owned(),
        }
    }
    let Some(id) = item["id"].as_str() else { return Vec::new() };
    let call = |name: &str, input: Value| json!({ "kind": "tool_use", "id": id, "name": name, "input": input });
    let result = |content: String, failed: bool| {
        json!({ "kind": "tool_result", "id": id, "content": clip(&content), "isError": failed })
    };
    let failed = |status: &str| matches!(status, "failed" | "declined");
    match item["type"].as_str() {
        Some("commandExecution") if started => {
            vec![call("Bash", json!({ "command": clip(item["command"].as_str().unwrap_or_default()) }))]
        }
        Some("commandExecution") => {
            let code = item["exitCode"].as_i64();
            let bad = failed(item["status"].as_str().unwrap_or_default()) || code.is_some_and(|code| code != 0);
            vec![result(item["aggregatedOutput"].as_str().unwrap_or_default().to_owned(), bad)]
        }
        Some("fileChange") if started => {
            let changes: Vec<Value> = item["changes"].as_array().into_iter().flatten().take(50)
                .map(|change| json!({
                    "path": change["path"], "kind": change["kind"]["type"],
                    "diff": clip(change["diff"].as_str().unwrap_or_default()),
                }))
                .collect();
            let first = changes.first().map_or(Value::Null, |change| change["path"].clone());
            vec![call("Edit", json!({ "file_path": first, "changes": changes }))]
        }
        Some("fileChange") => {
            let status = item["status"].as_str().unwrap_or_default();
            vec![result(status.to_owned(), failed(status))]
        }
        Some("mcpToolCall") if started => {
            let name = format!("mcp__{}__{}", item["server"].as_str().unwrap_or("mcp"), item["tool"].as_str().unwrap_or("tool"));
            let arguments = clip(&item["arguments"].to_string());
            vec![call(&name, json!({ "arguments": arguments }))]
        }
        Some("mcpToolCall") => {
            let bad = failed(item["status"].as_str().unwrap_or_default()) || !item["error"].is_null();
            let said = if item["error"].is_null() { &item["result"] } else { &item["error"] };
            vec![result(said.to_string(), bad)]
        }
        Some("reasoning") if !started => {
            let words: Vec<&str> = item["summary"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).collect();
            match words.join("\n\n") {
                text if text.trim().is_empty() => Vec::new(),
                text => vec![json!({ "kind": "thinking", "content": clip(&text) })],
            }
        }
        Some("webSearch") if !started => vec![
            call("WebSearch", json!({ "query": clip(item["query"].as_str().unwrap_or_default()) })),
            result(String::new(), false),
        ],
        _ => Vec::new(),
    }
}

pub(crate) fn maybe_run_synthetic_codex_session() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()?.into_string().ok()? != SYNTHETIC_CODEX_SESSION_ARG || args.next().is_some() {
        return None;
    }
    if process_ownership::has_sensitive_core_env() {
        return Some(ExitCode::FAILURE);
    }
    let pid = std::process::id();
    let thread = format!("codex-{pid}");
    let mut started = 0;
    let mut lines = io::stdin().lock().lines();
    let mut stdout = io::stdout().lock();
    let mut send = move |message: Value| {
        let _ = writeln!(stdout, "{message}");
        let _ = stdout.flush();
    };
    let item = |method: &str, id: &str, process: Value, exit: Value| {
        json!({ "method": method, "params": { "item": {
            "type": "commandExecution", "id": id, "processId": process, "exitCode": exit,
        } } })
    };
    let mut terminals: Vec<Value> = Vec::new();
    // A command ends once Codex has said it is still running.
    let mut ending: Option<(String, String, i64)> = None;
    while let Some(Ok(line)) = lines.next() {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            return Some(ExitCode::FAILURE);
        };
        let id = msg["id"].clone();
        match msg["method"].as_str() {
            Some("initialize") => send(json!({ "id": id, "result": {} })),
            Some("thread/backgroundTerminals/list") => {
                send(json!({ "id": id, "result": { "data": terminals } }));
                if let Some((exec, process, exit)) = ending.take() {
                    std::thread::sleep(Duration::from_millis(500));
                    terminals.retain(|terminal| terminal["processId"] != process.as_str());
                    send(item("item/completed", &exec, json!(process), json!(exit)));
                }
            }
            Some("account/rateLimits/read") => {
                send(json!({ "id": id, "result": { "rateLimits": { "primary": { "usedPercent": 40 }, "secondary": { "usedPercent": 92 } } } }));
            }
            Some("thread/backgroundTerminals/terminate") => {
                terminals.retain(|terminal| terminal["processId"] != msg["params"]["processId"]);
                send(json!({ "id": id, "result": {} }));
            }
            Some("thread/start" | "thread/resume") => {
                let told = msg["params"]["developerInstructions"].as_str();
                if !told.is_some_and(|text| text.contains("exec_command")) {
                    send(json!({ "id": id, "error": { "message": "No background instructions." } }));
                    continue;
                }
                send(json!({ "id": id, "result": { "thread": { "id": thread } } }));
            }
            Some("thread/compact/start") => {
                send(json!({ "id": id, "result": {} }));
                send(json!({ "method": "item/agentMessage/delta",
                    "params": { "threadId": thread, "delta": "compacted" } }));
                send(json!({ "method": "turn/completed",
                    "params": { "threadId": thread, "turn": { "id": "turn-1", "status": "completed" } } }));
            }
            Some("turn/start") => {
                let items = msg["params"]["input"].as_array().cloned().unwrap_or_default();
                let mut prompt = items.iter().find(|item| item["type"] == "text")
                    .and_then(|item| item["text"].as_str()).unwrap_or_default().to_owned();
                // What the turn carried besides words, so a test can see it arrived.
                let images = items.iter().filter(|item| item["type"] == "localImage").count();
                if images > 0 {
                    prompt.push_str(&format!(" images={images}"));
                }
                // The report quotes the command, not the markers of the turn that started it.
                let report = prompt.starts_with("[Grimoire");
                send(json!({ "id": id, "result": { "turn": { "id": "turn-1" } } }));
                let mut task = None;
                if prompt.contains("[task]") {
                    started += 1;
                    let (exec, process) = (format!("exec-{started}"), format!("process-{started}"));
                    // As under approval, the start does not name the process yet.
                    send(item("item/started", &exec, Value::Null, Value::Null));
                    terminals.push(json!({
                        "itemId": exec, "processId": process, "command": format!("command-{started}"),
                    }));
                    task = Some((exec, process));
                }
                // An account notice names no thread.
                if prompt.contains("[limit]") {
                    send(json!({ "method": "account/rateLimits/updated",
                        "params": { "rateLimits": { "primary": { "usedPercent": 95 } } } }));
                }
                if prompt.contains("[other-limit]") {
                    send(json!({ "method": "account/rateLimits/updated", "params": { "rateLimits": {
                        "limitId": "extra", "primary": { "usedPercent": 100, "windowDurationMins": 300 } } } }));
                }
                if prompt.contains("[tools]") {
                    let mut item = |method: &str, body: Value| send(json!({ "method": method,
                        "params": { "threadId": thread, "turnId": "turn-1", "item": body } }));
                    item("item/started", json!({ "type": "commandExecution", "id": "c1", "command": "ls" }));
                    item("item/completed", json!({ "type": "commandExecution", "id": "c1",
                        "aggregatedOutput": "a.md", "exitCode": 1, "status": "completed" }));
                    item("item/completed", json!({ "type": "reasoning", "id": "r1",
                        "summary": ["thinking it over"], "content": [] }));
                }
                if prompt.contains("[usage]") {
                    send(json!({ "method": "thread/tokenUsage/updated", "params": {
                        "threadId": thread, "turnId": "turn-1", "tokenUsage": {
                            "last": { "inputTokens": 3000, "cachedInputTokens": 2000 },
                            "modelContextWindow": 258000 } } }));
                }
                send(json!({ "method": "item/agentMessage/delta",
                    "params": { "threadId": thread, "delta": format!("pid={pid} {prompt}") } }));
                let mut status = "completed";
                // A slow turn ends only when Core interrupts it.
                if prompt.contains("[slow]") {
                    if lines.next().is_none() {
                        break;
                    }
                    status = "interrupted";
                }
                send(json!({ "method": "turn/completed",
                    "params": { "threadId": thread, "turn": { "id": "turn-1", "status": status } } }));
                let exit = if prompt.contains("[wake-fail]") { 3 } else { 0 };
                ending = task.filter(|_| prompt.contains("[wake") && !report)
                    .map(|(exec, process)| (exec, process, exit));
            }
            Some("initialized" | "turn/interrupt") => {}
            _ => return Some(ExitCode::FAILURE),
        }
    }
    Some(ExitCode::SUCCESS)
}
