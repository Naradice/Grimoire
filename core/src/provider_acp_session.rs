//! An ACP agent kept while a command it started is still running. Observed with
//! `agy acp`: it may hold the prompt open until the command ends, or answer at once
//! and later speak by itself. Such a turn has no response, so its end is inferred.

use crate::process_ownership::{self, OwnedProcessControl, TERMINATE_TIMEOUT};
use crate::provider::{FailureKind, ProviderEvent, ProviderRunRequest, ProviderSink};
use crate::provider_acp::{self, AcpError};
use crate::provider_session::{
    FrameWriter, LiveSession, Pipe, SessionHost, TurnOutcome, ended_message, json_frames, lock,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::env;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

pub(crate) const SYNTHETIC_ACP_SESSION_ARG: &str = "--synthetic-acp-session-provider";
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const TICK: Duration = Duration::from_millis(50);

/// How long the agent's silence has to last to mean something.
#[derive(Clone, Copy)]
pub(crate) struct Silences {
    /// After the usage report that follows an answer: the woken turn is over.
    pub settled: Duration,
    /// After a command ended: the agent is not going to say anything about it.
    pub unanswered: Duration,
    /// Within a woken turn that never reports its usage.
    pub stalled: Duration,
}

impl Silences {
    /// Measured with `agy acp`, whose report follows the last words within 0.5 s and
    /// whose first words follow a command's end within 6 s.
    pub(crate) const AGENT: Self = Self {
        settled: Duration::from_secs(5),
        unanswered: Duration::from_secs(20),
        stalled: Duration::from_secs(120),
    };
}

struct Ended {
    call: String,
    status: &'static str,
    at: Instant,
}

/// What only the thread reading the process's output touches.
struct Reader {
    frames: Receiver<Value>,
    session: Option<String>,
    /// The first turn's request: the session's permissions come from it.
    request: Option<ProviderRunRequest>,
    next_id: i64,
    /// Commands the agent has started and not ended.
    open: BTreeSet<String>,
    /// Those of them a turn ended without, which are the session's tasks.
    left: BTreeSet<String>,
    /// Tasks that have ended and not been answered for.
    ended: Vec<Ended>,
    /// Frames that arrived as a turn was about to be sent; it reads them first.
    stash: VecDeque<Value>,
}

impl Reader {
    fn receive(&mut self) -> io::Result<Value> {
        if let Some(msg) = self.stash.pop_front() {
            return Ok(msg);
        }
        self.frames.recv().map_err(|_| io::ErrorKind::UnexpectedEof.into())
    }

    fn id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }

    /// Keeps track of commands, whichever exchange their updates arrive in.
    fn note(&mut self, msg: &Value) {
        let update = &msg["params"]["update"];
        let Some(call) = update["toolCallId"].as_str() else {
            return;
        };
        let status = match update["status"].as_str() {
            Some("completed") => Some("completed"),
            Some("failed") => Some("failed"),
            _ => None,
        };
        if update["sessionUpdate"] == "tool_call" && update["kind"] == "execute" && status.is_none() {
            self.open.insert(call.to_owned());
        }
        if let Some(status) = status {
            self.open.remove(call);
            if self.left.remove(call) {
                self.ended.push(Ended { call: call.to_owned(), status, at: Instant::now() });
            }
        }
    }

    fn report_ended(&mut self, host: &dyn SessionHost) {
        for task in self.ended.drain(..) {
            host.task_status(&task.call, task.status);
        }
    }

    fn tasks(&self) -> Vec<String> {
        self.left.iter().cloned().collect()
    }
}

/// Which run the process is working on, and what is needed to interrupt it.
#[derive(Default)]
struct Turns {
    speaking: Option<String>,
    session: Option<String>,
    interrupted: bool,
}

pub(crate) struct AcpSession {
    control: Arc<OwnedProcessControl>,
    writer: Mutex<Pipe>,
    reader: Mutex<Reader>,
    turns: Mutex<Turns>,
    working_dir: Option<PathBuf>,
    silences: Silences,
    answered: Arc<AtomicU64>,
}

fn protocol_error() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

/// Whether the frame is the agent doing something, rather than keeping books.
fn speaks(msg: &Value) -> bool {
    msg["method"] == "session/request_permission"
        || matches!(
            msg["params"]["update"]["sessionUpdate"].as_str(),
            Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call")
        )
}

impl AcpSession {
    pub(crate) fn open(
        executable: &Path,
        args: &[String],
        working_dir: Option<PathBuf>,
        silences: Silences,
    ) -> io::Result<Self> {
        let process = process_ownership::spawn_owned_stdio_process(executable, args, working_dir.as_deref())?;
        Ok(Self {
            control: process.control,
            writer: Mutex::new(Pipe(Some(process.stdin))),
            reader: Mutex::new(Reader {
                frames: json_frames(process.stdout),
                session: None,
                request: None,
                next_id: 0,
                open: BTreeSet::new(),
                left: BTreeSet::new(),
                ended: Vec::new(),
                stash: VecDeque::new(),
            }),
            turns: Mutex::default(),
            working_dir,
            silences,
            answered: Arc::default(),
        })
    }

    fn send(&self, message: &Value) -> io::Result<()> {
        let mut pipe = lock(&self.writer);
        writeln!(pipe, "{message}")?;
        pipe.flush()
    }

    /// Answers a request there is nobody to ask about.
    fn refuse(&self, msg: &Value) -> io::Result<()> {
        let body = if msg["method"] == "session/request_permission" {
            json!({ "result": { "outcome": { "outcome": "cancelled" } } })
        } else {
            json!({ "error": { "code": -32601, "message": "Grimoire Core has no turn to answer this in." } })
        };
        let mut reply = json!({ "jsonrpc": "2.0", "id": msg["id"] });
        for (key, value) in body.as_object().into_iter().flatten() {
            reply[key] = value.clone();
        }
        self.send(&reply)
    }

    /// Sends a request and reads until its response, dropping replayed history.
    fn call(&self, reader: &mut Reader, method: &str, params: Value) -> io::Result<Value> {
        let id = reader.id();
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        loop {
            let msg = reader.receive()?;
            if msg.get("method").is_some() {
                if msg.get("id").is_some() {
                    self.refuse(&msg)?;
                }
            } else if msg["id"].as_i64() == Some(id) {
                return Ok(msg);
            }
        }
    }

    fn start(&self, reader: &mut Reader, request: &ProviderRunRequest) -> io::Result<()> {
        let result = |response: Value| {
            response.get("result").cloned().ok_or_else(|| {
                io::Error::other(response["error"]["message"].as_str().unwrap_or("ACP request failed.").to_owned())
            })
        };
        result(self.call(reader, "initialize", json!({
            "protocolVersion": 1, "clientCapabilities": {},
            "clientInfo": { "name": "grimoire-core", "version": "0.1.0" },
        }))?)?;
        let cwd = self.working_dir.clone().map_or_else(env::current_dir, Ok)?;
        let mut params = json!({ "cwd": cwd, "mcpServers": provider_acp::acp_mcp_servers(request) });
        let session = match &request.resume_session_id {
            Some(requested) => {
                params["sessionId"] = json!(requested);
                let mut response = self.call(reader, "session/load", params.clone())?;
                if response["error"]["code"].as_i64() == Some(-32601) {
                    response = self.call(reader, "session/resume", params)?;
                }
                result(response)?["sessionId"].as_str().unwrap_or(requested).to_owned()
            }
            None => result(self.call(reader, "session/new", params)?)?["sessionId"]
                .as_str()
                .ok_or_else(protocol_error)?
                .to_owned(),
        };
        if let Some(model) = &request.model {
            result(self.call(reader, "session/set_model", json!({ "sessionId": session, "modelId": model }))?)?;
        }
        reader.session = Some(session);
        reader.request = Some(request.clone());
        Ok(())
    }

    fn begin_speaking(&self, reader: &Reader, run_id: &str) {
        *lock(&self.turns) = Turns {
            speaking: Some(run_id.to_owned()),
            session: reader.session.clone(),
            interrupted: false,
        };
    }

    fn end_speaking(&self) {
        *lock(&self.turns) = Turns::default();
    }

    /// Takes one frame of a turn: tracks commands, streams words, settles requests.
    fn take(
        &self,
        reader: &mut Reader,
        msg: &Value,
        sink: &dyn ProviderSink,
        output: &mut String,
    ) -> io::Result<()> {
        reader.note(msg);
        let request = reader.request.as_ref().ok_or_else(protocol_error)?;
        let mut writer = FrameWriter::new(&self.writer);
        match provider_acp::handle_server_message(msg, request, true, &mut writer, sink, Some(output)) {
            Ok(_) => Ok(()),
            // The turn is being cancelled: refuse and keep the session.
            Err(AcpError::Cancelled) if msg.get("id").is_some() => self.refuse(msg),
            Err(AcpError::Cancelled) => Ok(()),
            Err(AcpError::PermissionDenied(message)) => {
                sink.on_event(ProviderEvent::Failed { kind: FailureKind::PermissionDenied, message });
                Err(protocol_error())
            }
            Err(_) => Err(protocol_error()),
        }
    }

    fn prompt(
        &self,
        reader: &mut Reader,
        text: &str,
        sink: &dyn ProviderSink,
    ) -> io::Result<String> {
        let session = reader.session.clone().ok_or_else(protocol_error)?;
        let id = reader.id();
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": "session/prompt", "params": {
            "sessionId": session, "prompt": [{ "type": "text", "text": text }],
        } }))?;
        let mut output = String::new();
        loop {
            let msg = reader.receive()?;
            if msg.get("method").is_none() && msg["id"].as_i64() == Some(id) {
                self.answered.fetch_add(1, Ordering::AcqRel);
                if let Some(error) = msg.get("error") {
                    let message = error["message"].as_str().unwrap_or("ACP prompt failed.").to_owned();
                    sink.on_event(ProviderEvent::Failed { kind: FailureKind::ProtocolError, message });
                    return Err(protocol_error());
                }
                return Ok(output);
            }
            self.take(reader, &msg, sink, &mut output)?;
        }
    }

    /// Reads a turn the agent began, until its silence says it is over.
    fn read_woken(
        &self,
        reader: &mut Reader,
        first: Value,
        sink: &dyn ProviderSink,
    ) -> io::Result<String> {
        let before = reader.open.clone();
        let mut output = String::new();
        let mut reported = false;
        let mut next = Some(first);
        let mut heard = Instant::now();
        loop {
            if let Some(msg) = next.take() {
                self.take(reader, &msg, sink, &mut output)?;
                reported = msg["params"]["update"]["sessionUpdate"] == "usage_update" && !output.is_empty();
                // Waiting for the person's answer is not the agent's silence.
                heard = Instant::now();
            }
            match reader.frames.recv_timeout(TICK) {
                Ok(msg) => next = Some(msg),
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Err(RecvTimeoutError::Timeout) => {
                    let quiet = heard.elapsed();
                    let interrupted = lock(&self.turns).interrupted;
                    // A command this turn started keeps it going until the report.
                    let busy = !reported && reader.open.difference(&before).next().is_some();
                    let over = (interrupted || reported) && quiet >= self.silences.settled;
                    if over || (!busy && quiet >= self.silences.stalled) {
                        return Ok(output);
                    }
                }
            }
        }
    }

    fn woken(&self, reader: &mut Reader, first: Value, host: &dyn SessionHost) -> io::Result<()> {
        let (run_id, sink) = host
            .start_woken()
            .ok_or_else(|| io::Error::other("The woken turn could not be recorded."))?;
        reader.report_ended(host);
        let session = reader.session.clone().ok_or_else(protocol_error)?;
        self.begin_speaking(reader, &run_id);
        sink.on_event(ProviderEvent::SessionBound { session_id: session.clone() });
        let output = self.read_woken(reader, first, sink.as_ref());
        // Tells a watchdog set by a cancel that the turn did end.
        self.answered.fetch_add(1, Ordering::AcqRel);
        self.end_speaking();
        match output {
            Ok(output) => {
                reader.left.extend(reader.open.iter().cloned());
                let live_tasks = reader.tasks();
                let outcome = TurnOutcome { session_id: session, output, live_tasks };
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

impl LiveSession for AcpSession {
    fn pid(&self) -> u32 {
        self.control.pid()
    }

    fn exited(&self) -> bool {
        matches!(self.control.wait_for_exit(Duration::ZERO), Ok(Some(_)))
    }

    fn close(&self) {
        lock(&self.writer).0 = None;
        let _ = self.control.wait_for_exit(CLOSE_TIMEOUT);
        self.terminate();
    }

    fn terminate(&self) {
        self.control.terminate_and_reap(TERMINATE_TIMEOUT);
    }

    /// Core never sends a turn while a woken one runs.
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
        if reader.session.is_none() {
            if let Err(error) = self.start(&mut reader, request) {
                // Said here, or the run would only report that the session ended.
                sink.on_event(ProviderEvent::Failed {
                    kind: FailureKind::ProtocolError,
                    message: error.to_string(),
                });
                return Err(error);
            }
        }
        let session = reader.session.clone().ok_or_else(protocol_error)?;
        self.begin_speaking(&reader, &request.run_id);
        if sink.is_cancelled() {
            self.end_speaking();
            return Ok(None);
        }
        sink.on_event(ProviderEvent::SessionBound { session_id: session.clone() });
        let output = self.prompt(&mut reader, &request.prompt, sink);
        self.end_speaking();
        let output = output?;
        // What ended during the turn was the agent's to mention in it.
        reader.report_ended(host);
        let started: Vec<String> = reader.open.iter().cloned().collect();
        reader.left.extend(started);
        Ok(Some(TurnOutcome { session_id: session, output, live_tasks: reader.tasks() }))
    }

    fn listen(&self, host: &dyn SessionHost, wait: Duration) -> io::Result<()> {
        let mut reader = match self.reader.try_lock() {
            Ok(reader) => reader,
            Err(TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        if reader.session.is_none() {
            return Ok(());
        }
        if reader.ended.first().is_some_and(|task| task.at.elapsed() >= self.silences.unanswered) {
            reader.report_ended(host);
            return Ok(());
        }
        match reader.frames.recv_timeout(wait) {
            Ok(msg) if !reader.ended.is_empty() && speaks(&msg) => {
                // Claimed like a turn, so none starts while the agent speaks.
                if host.claim_idle() {
                    return self.woken(&mut reader, msg, host);
                }
                reader.stash.push_back(msg);
                Ok(())
            }
            Ok(msg) => {
                reader.note(&msg);
                if msg.get("method").is_some() && msg.get("id").is_some() {
                    self.refuse(&msg)?;
                }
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
        turns.interrupted = true;
        let Some(session) = turns.session.clone() else {
            return;
        };
        let answered = self.answered.clone();
        let before = answered.load(Ordering::Acquire);
        let _ = self.send(&json!({
            "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": session },
        }));
        // A woken turn has no response to wait for; it ends on silence.
        let control = self.control.clone();
        let turn_ended = self.silences.settled + ANSWER_TIMEOUT;
        std::thread::spawn(move || {
            std::thread::sleep(turn_ended);
            if answered.load(Ordering::Acquire) == before {
                control.terminate_and_reap(TERMINATE_TIMEOUT);
            }
        });
    }

    /// ACP cannot stop one command, so stopping one ends the session and all of them.
    fn stop_task(&self, _task_id: &str, _host: &dyn SessionHost) -> io::Result<Vec<String>> {
        Ok(Vec::new())
    }
}

pub(crate) fn maybe_run_synthetic_acp_session() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()?.into_string().ok()? != SYNTHETIC_ACP_SESSION_ARG || args.next().is_some() {
        return None;
    }
    if process_ownership::has_sensitive_core_env() {
        return Some(ExitCode::FAILURE);
    }
    let pid = std::process::id();
    let mut started = 0;
    let mut lines = io::stdin().lock().lines();
    let mut stdout = io::stdout().lock();
    let mut send = move |message: Value| {
        let _ = writeln!(stdout, "{message}");
        let _ = stdout.flush();
    };
    let update = |update: Value| {
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "update": update } })
    };
    let words = |text: String| {
        update(json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }))
    };
    let usage = || update(json!({ "sessionUpdate": "usage_update" }));
    while let Some(Ok(line)) = lines.next() {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            return Some(ExitCode::FAILURE);
        };
        let id = msg["id"].clone();
        match msg["method"].as_str() {
            Some("initialize") => send(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
            Some("session/new" | "session/load") => {
                send(json!({ "jsonrpc": "2.0", "id": id, "result": { "sessionId": format!("acp-{pid}") } }));
            }
            Some("session/prompt") => {
                let prompt = msg["params"]["prompt"][0]["text"].as_str().unwrap_or_default().to_owned();
                let mut task = None;
                if prompt.contains("[task]") {
                    started += 1;
                    let call = format!("call-{started}");
                    send(update(json!({
                        "sessionUpdate": "tool_call", "toolCallId": call, "kind": "execute", "status": "in_progress",
                    })));
                    task = Some(call);
                }
                send(words(format!("pid={pid} {prompt}")));
                let mut reason = "end_turn";
                // A slow turn ends only when Core cancels it.
                if prompt.contains("[slow]") {
                    if lines.next().is_none() {
                        break;
                    }
                    reason = "cancelled";
                }
                send(usage());
                send(json!({ "jsonrpc": "2.0", "id": id, "result": { "stopReason": reason } }));
                let wakes = prompt.contains("[wake]");
                if let Some(call) = task.filter(|_| wakes || prompt.contains("[quiet]")) {
                    std::thread::sleep(Duration::from_millis(300));
                    send(update(json!({
                        "sessionUpdate": "tool_call_update", "toolCallId": call, "status": "completed",
                    })));
                    if wakes {
                        send(words(format!("pid={pid} woken")));
                        send(usage());
                    }
                }
            }
            Some("session/cancel") => {}
            _ => return Some(ExitCode::FAILURE),
        }
    }
    Some(ExitCode::SUCCESS)
}
