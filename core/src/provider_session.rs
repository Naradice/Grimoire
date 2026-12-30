//! A provider process that takes several turns, one at a time, over JSON lines.
//!
//! Core sends `turn`, `interrupt` and `stop_task`; the process answers with `delta`,
//! tool requests, `turn_complete` and `task_stopped`. It may also speak unasked:
//! `task_status`, and `woken_started` for a turn it began by itself, which runs to
//! its own `turn_complete`. A process that answers the end of a task reports that
//! end inside the woken turn, not before it.

use crate::project_launch::ProjectLaunch;
use crate::process_ownership::{self, OwnedProcessControl, TERMINATE_TIMEOUT};
use crate::provider_sdk_worker::{self, WorkerError};
use crate::provider::{
    PermissionMode, ProtocolFamily, ProviderAdapter, ProviderCapabilities, ProviderEvent,
    ProviderRunRequest, ProviderSink,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, mpsc};
use std::time::Duration;

const SYNTHETIC_SESSION_ARG: &str = "--synthetic-session-provider";
/// How long an interrupted turn or a task stop may take before the process is ended.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// How a turn ended on a process that is still usable.
pub(crate) struct TurnOutcome {
    pub session_id: String,
    pub output: String,
    pub live_tasks: Vec<String>,
}

/// What a provider process said went wrong, as opposed to how reading it failed.
#[derive(Debug)]
struct ProviderReason(String);

impl std::fmt::Display for ProviderReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ProviderReason {}

/// The message of a run whose session ended during its turn.
pub(crate) fn ended_message(error: Option<&io::Error>) -> String {
    match error.and_then(io::Error::get_ref).and_then(|inner| inner.downcast_ref::<ProviderReason>()) {
        Some(reason) => format!("The provider session ended during the turn: {}", reason.0),
        None => "The provider session ended during the turn.".to_owned(),
    }
}

/// A process's standard input, which closing its session drops.
pub(crate) struct Pipe(pub(crate) Option<File>);

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.flush()
    }
}

/// Reads a process's JSON lines at once, so that nothing it says between turns is
/// left in the pipe.
pub(crate) fn json_frames(stdout: File) -> Receiver<Value> {
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(frame) = line.and_then(|line| {
                serde_json::from_str::<Value>(&line).map_err(io::Error::from)
            }) else {
                break;
            };
            if sender.send(frame).is_err() {
                break;
            }
        }
    });
    frames
}

/// A live provider process, whatever it speaks.
pub(crate) trait LiveSession: Send + Sync {
    fn pid(&self) -> u32;
    fn exited(&self) -> bool;
    /// Asks an idle process to end, so that it finishes writing its session.
    fn close(&self);
    fn terminate(&self);
    /// Whether a person's turn has been sent and not yet answered.
    fn has_sent_turn(&self) -> bool;
    /// Whether the process is still working on the run.
    fn is_working_on(&self, run_id: &str) -> bool;
    /// Whether the process says that it applies the settings of a work place.
    fn declares_places(&self, _worktrees: bool) -> bool {
        false
    }
    /// Runs one person's turn; `None` when the run was cancelled before it could be
    /// sent. An error means the process can no longer be used.
    fn turn(
        &self,
        request: &ProviderRunRequest,
        sink: &dyn ProviderSink,
        host: &dyn SessionHost,
    ) -> io::Result<Option<TurnOutcome>>;
    /// Handles whatever the process said unasked. Does nothing while a turn or a
    /// task stop is reading.
    fn listen(&self, host: &dyn SessionHost, wait: Duration) -> io::Result<()>;
    /// Asks the process to stop a run's turn; its reader sees the turn end as usual.
    fn interrupt(&self, run_id: &str);
    /// Stops one task between turns and returns the ones still running.
    fn stop_task(&self, task_id: &str, host: &dyn SessionHost) -> io::Result<Vec<String>>;
}

/// What a session asks of Core for the things its process does unasked.
pub(crate) trait SessionHost {
    /// Opens a run for a turn the process began, and the sink that records it.
    fn start_woken(&self) -> Option<(String, Box<dyn ProviderSink>)>;
    /// The error is the run's message when the session ended during the turn.
    fn finish_woken(&self, sink: &dyn ProviderSink, run_id: &str, outcome: Result<TurnOutcome, String>);
    fn task_status(&self, task_id: &str, status: &str);
    /// Keeps what the process said about the account's rate limits. `partial` is a notice that
    /// names only what changed since the last one.
    fn rate_limit(&self, window: &str, payload: &Value, partial: bool);
    /// Takes an idle session for a turn Core starts; `false` when it is in use.
    fn claim_idle(&self) -> bool;
}

/// Which runs the process is working on: the turn now speaking, and a person's turn
/// sent to it. They differ while a woken turn runs ahead of one already sent.
#[derive(Default)]
struct Turns {
    speaking: Option<String>,
    sent: Option<String>,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Writes whole frames, holding the pipe only while one is written.
pub(crate) struct FrameWriter<'a, W: Write> {
    pipe: &'a Mutex<W>,
    frame: Vec<u8>,
}

impl<'a, W: Write> FrameWriter<'a, W> {
    pub(crate) fn new(pipe: &'a Mutex<W>) -> Self {
        Self { pipe, frame: Vec::new() }
    }
}

impl<W: Write> Write for FrameWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.frame.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut pipe = lock(self.pipe);
        pipe.write_all(&std::mem::take(&mut self.frame))?;
        pipe.flush()
    }
}

pub(crate) struct ProviderSession {
    control: Arc<OwnedProcessControl>,
    writer: Mutex<File>,
    /// What the process has said. Held for the length of a turn or a task stop.
    frames: Mutex<Receiver<Value>>,
    turns: Mutex<Turns>,
    /// Set by the first turn; every later one has the same.
    permission_mode: Mutex<PermissionMode>,
    /// The folder its turns work in, which a turn it starts by itself has too.
    folder: Mutex<Option<std::path::PathBuf>>,
    /// Counts finished exchanges, so a watchdog can tell that its own one ended.
    answered: Arc<AtomicU64>,
}

impl ProviderSession {
    /// Takes over a started process. Its output is read at once, so that nothing it
    /// says between turns is left in the pipe.
    pub(crate) fn new(control: Arc<OwnedProcessControl>, stdin: File, stdout: File) -> Self {
        let frames = json_frames(stdout);
        Self {
            control,
            writer: Mutex::new(stdin),
            frames: Mutex::new(frames),
            turns: Mutex::default(),
            permission_mode: Mutex::new(PermissionMode::ReadOnly),
            folder: Mutex::new(None),
            answered: Arc::default(),
        }
    }

    fn send(&self, frame: &Value) -> io::Result<()> {
        write_frame(&mut lock(&self.writer), frame)
    }

    fn receive(frames: &Receiver<Value>) -> io::Result<Value> {
        frames.recv().map_err(|_| io::ErrorKind::UnexpectedEof.into())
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

    /// Reads one turn's frames to its end. `None` when a woken turn begins first.
    fn read_turn(
        &self,
        frames: &Receiver<Value>,
        run_id: &str,
        sink: &dyn ProviderSink,
        host: &dyn SessionHost,
    ) -> io::Result<Option<TurnOutcome>> {
        let mut output = String::new();
        let mut spoke = false;
        loop {
            let frame = Self::receive(frames)?;
            let kind = frame["type"].as_str().unwrap_or_default();
            if kind == "woken_started" && !spoke {
                return Ok(None);
            }
            if kind == "task_status" {
                Self::report_task(&frame, host);
                continue;
            }
            if kind == "rate_limit" {
                Self::report_rate_limit(&frame, host);
                continue;
            }
            if kind == "context_usage" {
                sink.on_event(ProviderEvent::ContextUsage { usage: frame["usage"].clone() });
                continue;
            }
            if kind == "activity" {
                sink.on_event(ProviderEvent::Activity { event: frame["event"].clone() });
                continue;
            }
            spoke = true;
            lock(&self.turns).speaking = Some(run_id.to_owned());
            match kind {
                "session_bound" => sink.on_event(ProviderEvent::SessionBound {
                    session_id: frame["sessionId"].as_str().unwrap_or_default().to_owned(),
                }),
                "delta" => {
                    let text = frame["text"].as_str().unwrap_or_default();
                    output.push_str(text);
                    sink.on_event(ProviderEvent::Delta { text: text.to_owned() });
                }
                "ask_user" | "ask_plan" | "can_use_tool" => self.answer_tool(&frame, sink)?,
                "turn_complete" => {
                    Self::report_usage(&frame, sink);
                    lock(&self.turns).speaking = None;
                    self.answered.fetch_add(1, Ordering::AcqRel);
                    return Ok(Some(TurnOutcome {
                        session_id: frame["sessionId"].as_str().unwrap_or_default().to_owned(),
                        output,
                        live_tasks: task_ids(&frame),
                    }));
                }
                "worker_error" => {
                    Self::report_usage(&frame, sink);
                    let message = frame["message"].as_str().unwrap_or_default();
                    let words = message.split_whitespace().collect::<Vec<_>>().join(" ");
                    return Err(match words.chars().take(500).collect::<String>() {
                        reason if reason.is_empty() => io::ErrorKind::InvalidData.into(),
                        reason => io::Error::other(ProviderReason(reason)),
                    });
                }
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    }

    /// Asks the worker whether it applies the settings of a work place. An older one ends on the
    /// question, so anything but the answer is a no.
    fn ask_declaration(&self, frames: &Receiver<Value>, worktrees: bool) -> bool {
        self.watch_answer();
        let answer = self.send(&json!({ "type": "declare" })).and_then(|()| Self::receive(frames));
        self.answered.fetch_add(1, Ordering::AcqRel);
        answer.is_ok_and(|frame| {
            frame["type"] == "declared" && frame["places"] == 1 && (!worktrees || frame["worktrees"] == 1)
        })
    }

    fn answer_tool(&self, frame: &Value, sink: &dyn ProviderSink) -> io::Result<()> {
        let mode = *lock(&self.permission_mode);
        let folder = lock(&self.folder).clone();
        let mut writer = FrameWriter::new(&self.writer);
        match provider_sdk_worker::answer_tool_frame(frame, mode, folder.as_deref(), &mut writer, sink) {
            Ok(()) => Ok(()),
            // The turn is being cancelled: refuse the tool and keep the session.
            Err(WorkerError::Cancelled) => self.send(&json!({
                "type": "tool_decision", "requestId": frame["requestId"], "allow": false,
            })),
            Err(_) => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    fn report_task(frame: &Value, host: &dyn SessionHost) {
        if let (Some(task), Some(status @ ("completed" | "failed" | "stopped"))) =
            (frame["taskId"].as_str(), frame["status"].as_str())
        {
            host.task_status(task, status);
        }
    }

    /// A field of the frame that ends a turn, so a Core that does not read it is not disturbed.
    fn report_usage(frame: &Value, sink: &dyn ProviderSink) {
        if frame["usage"].is_object() {
            sink.on_event(ProviderEvent::Usage { usage: frame["usage"].clone() });
        }
    }

    fn report_rate_limit(frame: &Value, host: &dyn SessionHost) {
        if let Some(window) = frame["key"].as_str() {
            host.rate_limit(window, &frame["info"], false);
        }
    }

    /// Records a turn the process began by itself.
    fn woken(&self, frames: &Receiver<Value>, host: &dyn SessionHost) -> io::Result<()> {
        let (run_id, sink) = host
            .start_woken()
            .ok_or_else(|| io::Error::other("The woken turn could not be recorded."))?;
        let outcome = self.read_turn(frames, &run_id, sink.as_ref(), host);
        lock(&self.turns).speaking = None;
        match outcome {
            Ok(Some(outcome)) => {
                host.finish_woken(sink.as_ref(), &run_id, Ok(outcome));
                Ok(())
            }
            other => {
                let error = other.err().unwrap_or_else(|| io::ErrorKind::InvalidData.into());
                host.finish_woken(sink.as_ref(), &run_id, Err(ended_message(Some(&error))));
                Err(error)
            }
        }
    }
}

impl LiveSession for ProviderSession {
    fn pid(&self) -> u32 {
        self.control.pid()
    }

    fn declares_places(&self, worktrees: bool) -> bool {
        self.ask_declaration(&lock(&self.frames), worktrees)
    }

    fn exited(&self) -> bool {
        matches!(self.control.wait_for_exit(Duration::ZERO), Ok(Some(_)))
    }

    fn close(&self) {
        if self.send(&json!({ "type": "close" })).is_ok() {
            let _ = self.control.wait_for_exit(CLOSE_TIMEOUT);
        }
        self.terminate();
    }

    fn terminate(&self) {
        self.control.terminate_and_reap(TERMINATE_TIMEOUT);
    }

    fn has_sent_turn(&self) -> bool {
        lock(&self.turns).sent.is_some()
    }

    fn is_working_on(&self, run_id: &str) -> bool {
        let turns = lock(&self.turns);
        [&turns.speaking, &turns.sent].iter().any(|turn| turn.as_deref() == Some(run_id))
    }

    fn turn(
        &self,
        request: &ProviderRunRequest,
        sink: &dyn ProviderSink,
        host: &dyn SessionHost,
    ) -> io::Result<Option<TurnOutcome>> {
        let frames = lock(&self.frames);
        {
            // Held across the check: a cancel either stops the send or follows it.
            let mut turns = lock(&self.turns);
            if sink.is_cancelled() {
                return Ok(None);
            }
            // A worker that does not know places would load the folder's settings: it is asked before
            // it is given the turn, whatever an earlier process of it said.
            if let Some(place) = request.project.as_ref().and_then(|project| project.place.as_ref())
                && !self.ask_declaration(&frames, place.worktree.is_some())
            {
                return Err(io::Error::other(ProviderReason(format!(
                    "{}: {}",
                    crate::work_places::OLD_WORKER.code,
                    crate::work_places::OLD_WORKER.message
                ))));
            }
            *lock(&self.permission_mode) = request.permission_mode;
            *lock(&self.folder) = request.project.as_ref().map(|project| project.working_dir.clone());
            let mut frame = json!({
                "type": "turn",
                "turnId": request.run_id,
                "threadId": request.thread_id,
                "prompt": request.prompt,
                "resumeSessionId": request.resume_session_id,
                "permissionMode": request.permission_mode.as_str(),
                "model": request.model,
                "reasoning": request.reasoning,
                "autoCompactTokens": request.auto_compact_tokens,
                "mcpServers": request.mcp_servers.iter()
                    .map(|server| (server.name.clone(), server.sdk_config()))
                    .collect::<serde_json::Map<String, Value>>(),
            });
            if let Some(project) = &request.project {
                project.add_to_frame(&mut frame);
            }
            if !request.images.is_empty() {
                frame["images"] = crate::turn_images::ProviderImage::frame(&request.images);
            }
            self.send(&frame)?;
            turns.sent = Some(request.run_id.clone());
        }
        let outcome = loop {
            match self.read_turn(&frames, &request.run_id, sink, host)? {
                Some(outcome) => break outcome,
                None => self.woken(&frames, host)?,
            }
        };
        lock(&self.turns).sent = None;
        Ok(Some(outcome))
    }

    fn listen(&self, host: &dyn SessionHost, wait: Duration) -> io::Result<()> {
        let frames = match self.frames.try_lock() {
            Ok(frames) => frames,
            Err(TryLockError::Poisoned(poison)) => poison.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        match frames.recv_timeout(wait) {
            Ok(frame) => match frame["type"].as_str() {
                Some("woken_started") => self.woken(&frames, host),
                Some("task_status") => {
                    Self::report_task(&frame, host);
                    Ok(())
                }
                Some("rate_limit") => {
                    Self::report_rate_limit(&frame, host);
                    Ok(())
                }
                _ => Ok(()),
            },
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }

    fn interrupt(&self, run_id: &str) {
        let turns = lock(&self.turns);
        if turns.speaking.as_deref() == Some(run_id) {
            self.watch_answer();
        } else if turns.sent.as_deref() != Some(run_id) {
            return;
        }
        let _ = self.send(&json!({ "type": "interrupt", "turnId": run_id }));
    }

    fn stop_task(&self, task_id: &str, host: &dyn SessionHost) -> io::Result<Vec<String>> {
        let frames = lock(&self.frames);
        self.watch_answer();
        self.send(&json!({ "type": "stop_task", "taskId": task_id }))?;
        loop {
            let frame = Self::receive(&frames)?;
            match frame["type"].as_str() {
                Some("task_stopped") => {
                    self.answered.fetch_add(1, Ordering::AcqRel);
                    return Ok(task_ids(&frame));
                }
                Some("task_status") => Self::report_task(&frame, host),
                Some("rate_limit") => Self::report_rate_limit(&frame, host),
                Some("context_usage" | "activity") => {}
                Some("woken_started") => self.woken(&frames, host)?,
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
    }
}

fn write_frame(writer: &mut File, frame: &Value) -> io::Result<()> {
    writeln!(writer, "{frame}")?;
    writer.flush()
}

fn task_ids(frame: &Value) -> Vec<String> {
    frame["liveTasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task.as_str().map(ToOwned::to_owned))
        .collect()
}

/// The processes of live sessions, by Core's session id.
#[derive(Default)]
pub(crate) struct LiveSessions {
    sessions: Mutex<BTreeMap<String, Arc<dyn LiveSession>>>,
}

impl LiveSessions {
    pub(crate) fn get(&self, id: &str) -> Option<Arc<dyn LiveSession>> {
        lock(&self.sessions).get(id).cloned()
    }

    pub(crate) fn insert(&self, id: &str, session: Arc<dyn LiveSession>) {
        lock(&self.sessions).insert(id.to_owned(), session);
    }

    pub(crate) fn remove(&self, id: &str) -> Option<Arc<dyn LiveSession>> {
        lock(&self.sessions).remove(id)
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.sessions).len()
    }

    pub(crate) fn entries(&self) -> Vec<(String, Arc<dyn LiveSession>)> {
        lock(&self.sessions)
            .iter()
            .map(|(id, session)| (id.clone(), session.clone()))
            .collect()
    }
}

/// Stands in for a CLI that keeps a session and runs background tasks.
pub(crate) struct SyntheticSessionAdapter {
    capabilities: ProviderCapabilities,
}

impl SyntheticSessionAdapter {
    pub(crate) fn new() -> Self {
        let mut adapter = Self {
            capabilities: ProviderCapabilities {
                protocol: ProtocolFamily::SdkStream,
                auth_verified: true,
                supports_cancel: true,
                session_isolation: true,
                supports_resume: true,
                supports_background_tasks: true,
                allowed_permission_modes: vec![
                    PermissionMode::WorkspaceWrite,
                    PermissionMode::ApprovalRequired,
                ],
            },
        };
        // Claude reads only when told to; the tests of work places need the stand-in to.
        if crate::work_places::test_switch() {
            adapter.capabilities.allowed_permission_modes.push(PermissionMode::ReadOnly);
            // And for the tests of the permission ceiling and of rules in full access.
            adapter.capabilities.allowed_permission_modes.push(PermissionMode::FullAccess);
        }
        adapter
    }
}

impl ProviderAdapter for SyntheticSessionAdapter {
    fn id(&self) -> &str {
        "session-synthetic"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    /// Stands in for Claude only for the tests of work places.
    fn runs_in_places(&self) -> bool {
        crate::work_places::test_switch()
    }

    fn open_session(&self, project: Option<&ProjectLaunch>) -> Option<io::Result<Arc<dyn LiveSession>>> {
        let folder = project.map(|project| project.working_dir.as_path());
        let spawned = env::current_exe().and_then(|exe| {
            process_ownership::spawn_owned_stdio_process(&exe, &[SYNTHETIC_SESSION_ARG.to_owned()], folder)
        });
        Some(spawned.map(|process| {
            let session = ProviderSession::new(process.control, process.stdin, process.stdout);
            Arc::new(session) as Arc<dyn LiveSession>
        }))
    }

    /// Every run of a session provider goes through a session.
    fn execute(&self, _request: ProviderRunRequest, _sink: &dyn ProviderSink) {}
}

pub(crate) fn maybe_run_synthetic_session_provider() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    if args.next()?.into_string().ok()? != SYNTHETIC_SESSION_ARG || args.next().is_some() {
        return None;
    }
    if process_ownership::has_sensitive_core_env() {
        return Some(ExitCode::FAILURE);
    }
    let pid = std::process::id();
    let mut tasks: Vec<String> = Vec::new();
    let mut started = 0;
    let mut lines = io::stdin().lock().lines();
    let mut stdout = io::stdout().lock();
    let mut send = move |frame: Value| {
        let _ = writeln!(stdout, "{frame}");
        let _ = stdout.flush();
    };
    // Stand-ins for a worker that predates work places: for good, or from its third process on, each
    // earlier one leaving a mark in the folder named.
    let older = env::var_os("GRIMOIRE_TEST_OLD_WORKER").is_some()
        || env::var_os("GRIMOIRE_TEST_WORKER_DECLARES_TWICE").map(std::path::PathBuf::from).is_some_and(|marks| {
            let _ = std::fs::create_dir(&marks);
            std::fs::create_dir(marks.join("first")).is_err() && std::fs::create_dir(marks.join("second")).is_err()
        });
    while let Some(Ok(line)) = lines.next() {
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            return Some(ExitCode::FAILURE);
        };
        match frame["type"].as_str() {
            Some("declare") if !older => send(json!({ "type": "declared", "places": 1,
                "worktrees": u8::from(env::var_os("GRIMOIRE_TEST_WORKER_WITHOUT_WORKTREES").is_none()) })),
            Some("turn") => {
                let prompt = frame["prompt"].as_str().unwrap_or_default();
                let session = frame["resumeSessionId"]
                    .as_str()
                    .map_or_else(|| format!("sess-{pid}"), ToOwned::to_owned);
                send(json!({ "type": "session_bound", "sessionId": session }));
                if prompt.contains("[limit]") {
                    send(json!({ "type": "worker_error", "code": "worker_crashed",
                        "message": "You've hit your\n5-hour limit" }));
                    break;
                }
                if prompt.contains("[task]") {
                    started += 1;
                    tasks.push(format!("task-{started}"));
                }
                if prompt.contains("[tools]") {
                    send(json!({ "type": "delta", "text": "before " }));
                    send(json!({ "type": "activity", "event": {
                        "kind": "tool_use", "id": "t1", "name": "Read",
                        "input": { "file_path": "a.md" } } }));
                    send(json!({ "type": "activity", "event": {
                        "kind": "tool_result", "id": "t1", "content": "hello" } }));
                    send(json!({ "type": "activity", "event": {
                        "kind": "thinking", "content": "hmm" } }));
                }
                if prompt.contains("[usage]") {
                    for tokens in [800, 1200] {
                        send(json!({ "type": "context_usage", "usage": {
                            "contextTokens": tokens, "inputTokens": 100,
                            "contextWindow": 200000 } }));
                    }
                }
                if prompt.contains("[rate]") {
                    for utilization in [0.5, 0.9] {
                        send(json!({ "type": "rate_limit", "key": "five_hour",
                            "info": { "utilization": utilization } }));
                    }
                }
                // What the turn carried besides words, so a test can see it arrived.
                let images = frame["images"].as_array().map_or(String::new(), |images| format!(
                    " images={}", images.iter()
                        .filter_map(|image| image["mediaType"].as_str()).collect::<Vec<_>>().join(",")));
                // What the turn was launched with.
                // Asks to run each command named `[run <command>]`, or a question for `[question]`, and says
                // what it was told.
                let asked = prompt.split("[run ").skip(1).filter_map(|part| part.split_once(']')).map(|part| {
                    json!({ "type": "can_use_tool", "toolName": "Bash", "input": { "command": part.0 } })
                });
                let question = prompt.contains("[question]").then(|| json!({ "type": "ask_user",
                    "questions": [{ "question": "Which?", "options": [{ "label": "a" }] }] }));
                let asks: Vec<Value> = asked.chain(question).collect();
                for (number, mut ask) in asks.into_iter().enumerate() {
                    ask["requestId"] = json!(format!("synthetic-{number}"));
                    send(ask);
                    let Some(Ok(reply)) = lines.next() else { return Some(ExitCode::FAILURE) };
                    let reply = serde_json::from_str::<Value>(&reply).unwrap_or_default();
                    let chosen = if reply["allow"] == true { "allow" } else { "deny" };
                    send(json!({ "type": "delta", "text": format!("decision:{chosen};") }));
                }
                let launched = if prompt.contains("[launch]") {
                    format!(
                        " model={} reasoning={} mode={} rules={} place={} cwd={}",
                        frame["model"].as_str().unwrap_or("-"),
                        frame["reasoning"].as_str().unwrap_or("-"),
                        frame["permissionMode"].as_str().unwrap_or("-"),
                        frame["permissionRules"],
                        frame["place"],
                        env::current_dir().map(|d| d.display().to_string()).unwrap_or_default(),
                    )
                } else {
                    String::new()
                };
                send(json!({ "type": "delta", "text": format!("pid={pid} {prompt}{images}{launched}") }));
                if prompt.contains("[slow]") && lines.next().is_none() {
                    break;
                }
                let mut completed = json!({ "type": "turn_complete", "sessionId": session, "liveTasks": tasks });
                if prompt.contains("[tokens]") {
                    completed["usage"] = json!({ "inputTokens": 11, "outputTokens": 22,
                        "cacheWriteTokens": 33, "cacheReadTokens": 44, "costUsd": 0.5 });
                }
                send(completed);
                // A task that finishes later: the process then speaks unasked.
                let wakes = prompt.contains("[wake]") || prompt.contains("[wake-slow]");
                if wakes || prompt.contains("[quiet]") {
                    std::thread::sleep(Duration::from_millis(500));
                    let Some(task) = tasks.pop() else { continue };
                    // Before a woken turn it would leave the session idle, and closed.
                    if !wakes {
                        send(json!({ "type": "task_status", "taskId": task, "status": "completed" }));
                    } else {
                        send(json!({ "type": "woken_started" }));
                        send(json!({ "type": "delta", "text": format!("pid={pid} woken") }));
                        // A slow one ends only when Core interrupts it.
                        if prompt.contains("[wake-slow]") && lines.next().is_none() {
                            break;
                        }
                        send(json!({ "type": "turn_complete", "sessionId": session, "liveTasks": tasks }));
                    }
                }
            }
            Some("stop_task") => {
                tasks.retain(|task| Some(task.as_str()) != frame["taskId"].as_str());
                send(json!({ "type": "task_stopped", "liveTasks": tasks }));
            }
            // An interrupt can cross the end of the turn it was meant for.
            Some("interrupt") => {}
            Some("close") => break,
            _ => return Some(ExitCode::FAILURE),
        }
    }
    Some(ExitCode::SUCCESS)
}
