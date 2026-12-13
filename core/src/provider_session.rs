//! A provider process that takes several turns, one at a time, over JSON lines.
//!
//! Core sends `turn`, `interrupt` and `stop_task`; the process answers with `delta`,
//! `turn_complete` and `task_stopped`. Only the synthetic provider speaks it so far.

use crate::process_ownership::{self, OwnedProcessControl, TERMINATE_TIMEOUT};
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const SYNTHETIC_SESSION_ARG: &str = "--synthetic-session-provider";
/// How long an interrupted turn or a task stop may take before the process is ended.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

/// How a turn ended on a process that is still usable.
pub(crate) struct TurnOutcome {
    pub session_id: String,
    pub output: String,
    pub live_tasks: Vec<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

pub(crate) struct ProviderSession {
    control: Arc<OwnedProcessControl>,
    writer: Mutex<File>,
    reader: Mutex<BufReader<File>>,
    /// Whether a turn is running. Only changed while `writer` is held.
    in_turn: AtomicBool,
    /// Counts finished exchanges, so a watchdog can tell that its own one ended.
    answered: Arc<AtomicU64>,
}

impl ProviderSession {
    pub(crate) fn pid(&self) -> u32 {
        self.control.pid()
    }

    pub(crate) fn exited(&self) -> bool {
        matches!(self.control.wait_for_exit(Duration::ZERO), Ok(Some(_)))
    }

    pub(crate) fn terminate(&self) {
        self.control.terminate_and_reap(TERMINATE_TIMEOUT);
    }

    fn send(&self, frame: &Value) -> io::Result<()> {
        write_frame(&mut lock(&self.writer), frame)
    }

    fn receive(reader: &mut BufReader<File>) -> io::Result<Value> {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        serde_json::from_str(&line).map_err(|_| io::ErrorKind::InvalidData.into())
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

    /// Runs one turn; `None` when the run was cancelled before it could be sent.
    /// An error means the process can no longer be used.
    pub(crate) fn turn(
        &self,
        request: &ProviderRunRequest,
        sink: &dyn ProviderSink,
    ) -> io::Result<Option<TurnOutcome>> {
        let mut reader = lock(&self.reader);
        {
            // Held across the check: a cancel either stops the send or follows it.
            let mut writer = lock(&self.writer);
            if sink.is_cancelled() {
                return Ok(None);
            }
            write_frame(&mut writer, &json!({
                "type": "turn",
                "prompt": request.prompt,
                "resumeSessionId": request.resume_session_id,
            }))?;
            self.in_turn.store(true, Ordering::Release);
        }
        let mut output = String::new();
        let outcome = loop {
            let frame = Self::receive(&mut reader)?;
            match frame["type"].as_str() {
                Some("session_bound") => sink.on_event(ProviderEvent::SessionBound {
                    session_id: frame["sessionId"].as_str().unwrap_or_default().to_owned(),
                }),
                Some("delta") => {
                    let text = frame["text"].as_str().unwrap_or_default();
                    output.push_str(text);
                    sink.on_event(ProviderEvent::Delta { text: text.to_owned() });
                }
                Some("turn_complete") => {
                    break TurnOutcome {
                        session_id: frame["sessionId"].as_str().unwrap_or_default().to_owned(),
                        output,
                        live_tasks: task_ids(&frame),
                    };
                }
                _ => return Err(io::ErrorKind::InvalidData.into()),
            }
        };
        {
            let _writer = lock(&self.writer);
            self.in_turn.store(false, Ordering::Release);
            self.answered.fetch_add(1, Ordering::AcqRel);
        }
        Ok(Some(outcome))
    }

    /// Asks the running turn to stop; its `turn` call returns as usual.
    pub(crate) fn interrupt(&self) {
        let mut writer = lock(&self.writer);
        if self.in_turn.load(Ordering::Acquire) {
            self.watch_answer();
            let _ = write_frame(&mut writer, &json!({ "type": "interrupt" }));
        }
    }

    /// Stops one task between turns and returns the ones still running.
    pub(crate) fn stop_task(&self, task_id: &str) -> io::Result<Vec<String>> {
        let mut reader = lock(&self.reader);
        self.watch_answer();
        self.send(&json!({ "type": "stop_task", "taskId": task_id }))?;
        let frame = Self::receive(&mut reader)?;
        self.answered.fetch_add(1, Ordering::AcqRel);
        if frame["type"] != "task_stopped" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(task_ids(&frame))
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
    sessions: Mutex<BTreeMap<String, Arc<ProviderSession>>>,
}

impl LiveSessions {
    pub(crate) fn get(&self, id: &str) -> Option<Arc<ProviderSession>> {
        lock(&self.sessions).get(id).cloned()
    }

    pub(crate) fn insert(&self, id: &str, session: Arc<ProviderSession>) {
        lock(&self.sessions).insert(id.to_owned(), session);
    }

    pub(crate) fn remove(&self, id: &str) -> Option<Arc<ProviderSession>> {
        lock(&self.sessions).remove(id)
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.sessions).len()
    }

    pub(crate) fn entries(&self) -> Vec<(String, Arc<ProviderSession>)> {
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
        Self {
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
        }
    }
}

impl ProviderAdapter for SyntheticSessionAdapter {
    fn id(&self) -> &str {
        "session-synthetic"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }

    fn open_session(&self) -> Option<io::Result<ProviderSession>> {
        let spawned = env::current_exe().and_then(|exe| {
            process_ownership::spawn_owned_stdio_process(&exe, &[SYNTHETIC_SESSION_ARG.to_owned()], None)
        });
        Some(spawned.map(|process| ProviderSession {
            control: process.control,
            writer: Mutex::new(process.stdin),
            reader: Mutex::new(BufReader::new(process.stdout)),
            in_turn: AtomicBool::new(false),
            answered: Arc::default(),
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
    while let Some(Ok(line)) = lines.next() {
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            return Some(ExitCode::FAILURE);
        };
        match frame["type"].as_str() {
            Some("turn") => {
                let prompt = frame["prompt"].as_str().unwrap_or_default();
                let session = frame["resumeSessionId"]
                    .as_str()
                    .map_or_else(|| format!("sess-{pid}"), ToOwned::to_owned);
                send(json!({ "type": "session_bound", "sessionId": session }));
                if prompt.contains("[task]") {
                    started += 1;
                    tasks.push(format!("task-{started}"));
                }
                send(json!({ "type": "delta", "text": format!("pid={pid} {prompt}") }));
                if prompt.contains("[slow]") && lines.next().is_none() {
                    break;
                }
                send(json!({ "type": "turn_complete", "sessionId": session, "liveTasks": tasks }));
            }
            Some("stop_task") => {
                tasks.retain(|task| Some(task.as_str()) != frame["taskId"].as_str());
                send(json!({ "type": "task_stopped", "liveTasks": tasks }));
            }
            // An interrupt can cross the end of the turn it was meant for.
            Some("interrupt") => {}
            _ => return Some(ExitCode::FAILURE),
        }
    }
    Some(ExitCode::SUCCESS)
}
