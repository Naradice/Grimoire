//! What each provider last said about the account's rate limits.
//!
//! Two records are kept, both in memory only. `entries` holds the provider's own words from
//! the turns Core ran; the plugin parses them for its meters and for a role's `spawn_max_usage`.
//! `plans` holds what is left of each window, read by Core and shown to the thread choosing where
//! to start another; it is also filled by asking the provider while no turn runs.
//!
//! Asking is done by a thread per provider that nothing in Core waits for. When it fails, hangs
//! or stops, the plan is unknown or old, and that is all that happens.

use crate::AppState;
use crate::plan_limits::{self, Mode, PlanWindow, Settings, Short, Verdict, Windows};
use crate::process_ownership::{OwnedStdioProcess, TERMINATE_TIMEOUT, spawn_owned_stdio_process_with};
use crate::provider_session::lock;
use axum::extract::{RawQuery, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::env;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Windows one provider may name; far above what any reports.
const MAX_WINDOWS: usize = 16;
/// Windows one plan may have, over all the limits of the account; two to six are usual.
const MAX_PLAN_WINDOWS: usize = 64;

const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Bytes `agy` may print; its answer is about one thousand.
const OUTPUT_LIMIT: u64 = 128_000;
/// Bytes of one line, and of all, that a `codex app-server` may print. An answer is a few
/// thousand; the rest is room for notices nobody asked for.
const LINE_LIMIT: u64 = 256_000;
const LINES_LIMIT: u64 = 1_000_000;
const USUAL_WAIT: Duration = Duration::from_secs(5 * 60);
/// The wait close to a floor, and the least between two attempts whatever asks for them.
const SHORT_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
/// Characters of a problem of `usage.json` that go with a refusal or a warning.
const NOTE_LIMIT: usize = 300;
/// Points above a floor from which the plan is read more often.
const NEAR_FLOOR: u8 = 15;
/// How long a request for a fresh plan may be held; what is known then is the answer.
const FRESH_WAIT: Duration = Duration::from_secs(3);

const SYNTHETIC_USAGE_ARG: &str = "--synthetic-usage-provider";

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageEntry {
    payload: Value,
    /// Epoch milliseconds.
    observed_at: u64,
}

#[derive(Default)]
struct Plan {
    /// Codex's last full answer with its updates merged in.
    codex: Option<Value>,
    windows: Windows,
}

/// Where the thread asking one provider stands.
#[derive(Default)]
struct Asking {
    attempted: Option<Instant>,
    busy: bool,
    wanted: bool,
    failures: u32,
    failure: Option<&'static str>,
}

impl Asking {
    fn may_ask(&self) -> bool {
        self.attempted.is_none_or(|at| at.elapsed() >= SHORT_WAIT)
    }
}

#[derive(Default)]
struct Plans {
    plans: BTreeMap<String, Plan>,
    asking: BTreeMap<String, Asking>,
}

pub(crate) struct ProviderUsage {
    /// By provider id, then by the window the provider names.
    entries: Mutex<BTreeMap<String, BTreeMap<String, UsageEntry>>>,
    plans: Mutex<Plans>,
    wake: Condvar,
    settings: PathBuf,
    /// What of `usage.json` was last logged as wrong.
    said: Mutex<Option<String>>,
}

impl ProviderUsage {
    /// `settings` is where `usage.json` would be; it need not exist.
    pub(crate) fn new(settings: PathBuf) -> Self {
        Self { entries: Mutex::default(), plans: Mutex::default(), wake: Condvar::new(), settings, said: Mutex::default() }
    }

    fn settings(&self) -> Settings {
        let mut settings = Settings::read(&self.settings);
        let unmatched = {
            let plans = lock(&self.plans);
            settings.unmatched(|named| plans.plans.iter()
                .filter(|(provider, _)| settings_name(provider) == named)
                .flat_map(|(_, plan)| plan.windows.values())
                .collect())
        };
        if let Some(unmatched) = unmatched {
            settings.problem = Some(settings.problem.map_or(unmatched.clone(), |problem| format!("{problem}. {unmatched}")));
        }
        let mut said = lock(&self.said);
        if *said != settings.problem {
            if let Some(problem) = &settings.problem {
                eprintln!("{problem}.");
            }
            said.clone_from(&settings.problem);
        }
        settings
    }

    /// Before judging: where a verdict can matter, has an old plan read again, for at most
    /// `FRESH_WAIT`. Blocks, so never inside a transaction.
    pub(crate) fn refresh_for_gate(&self) {
        if self.settings().mode < Mode::Warn {
            return;
        }
        self.want_fresh();
        let deadline = Instant::now() + FRESH_WAIT;
        while self.reading() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// What holds for new work of `model` on the provider Core names `provider`, going by what
    /// is kept: nothing is asked here.
    pub(crate) fn gate(&self, provider: &str, model: Option<&str>) -> Verdict {
        let settings = self.settings();
        let plans = lock(&self.plans);
        let windows = plans.plans.get(provider).into_iter().flat_map(|plan| plan.windows.values());
        let verdict = settings.judge(settings_name(provider), model, windows, now_ms());
        // A floor that does not hold as written is said with the verdict, where the asker sees it.
        let noted = |mut what: String| {
            if let Some(problem) = &settings.problem {
                let cut: String = problem.chars().take(NOTE_LIMIT).collect();
                what = format!("{what}. Note, so a floor may not be what was set: {cut}");
            }
            what
        };
        let said = |short: Short, more: &dyn Fn(&str) -> String| match short {
            Short::Below(what) => Short::Below(noted(more(&what))),
            Short::Unknown(what) => Short::Unknown(noted(more(&what))),
        };
        match verdict {
            Verdict::Clear => Verdict::Clear,
            Verdict::Warn(short) => Verdict::Warn(said(short, &str::to_owned)),
            Verdict::Refuse(short) => {
                // What else there is, so that the asker need not try them one by one.
                let others: Vec<String> = plans.plans.iter()
                    .filter_map(|(other, plan)| room(&settings, settings_name(other), other == provider, &plan.windows))
                    .collect();
                let others = if others.is_empty() { "none".to_owned() } else { others.join(", ") };
                Verdict::Refuse(said(short, &|what| format!("{what}. Providers that can take new work now: {others}")))
            }
        }
    }

    /// Keeps what a turn's process said. `partial` is a notice that names only what changed.
    pub(crate) fn record(&self, provider_id: &str, window: &str, payload: &Value, partial: bool) {
        if !plan_limits::is_small(payload) {
            return;
        }
        let observed_at = now_ms();
        {
            let mut entries = lock(&self.entries);
            let windows = entries.entry(provider_id.to_owned()).or_default();
            let kept = if partial {
                let mut merged = windows.get(window).map_or(Value::Null, |known| known.payload.clone());
                plan_limits::merge_codex_update(&mut merged, payload);
                merged
            } else {
                payload.clone()
            };
            // Notices that each name another limit must not add up without end.
            if plan_limits::is_small(&kept) && (windows.len() < MAX_WINDOWS || windows.contains_key(window)) {
                windows.insert(window.to_owned(), UsageEntry { payload: kept, observed_at });
            }
        }
        let mut plans = lock(&self.plans);
        let plan = plans.plans.entry(provider_id.to_owned()).or_default();
        if payload["rateLimits"].is_object() {
            plan.read_codex(payload, partial, observed_at);
        } else {
            for (key, window) in plan_limits::claude_windows(payload, observed_at) {
                if plan_limits::says_more(&window, plan.windows.get(&key))
                    || plan_limits::claude_unreadable(payload, &key)
                {
                    plan.windows.insert(key, window);
                }
            }
        }
    }

    /// Oldest first, so that a reader applying them in order ends on the latest.
    fn snapshot(&self) -> BTreeMap<String, Vec<UsageEntry>> {
        lock(&self.entries)
            .iter()
            .map(|(provider, windows)| {
                let mut listed: Vec<UsageEntry> = windows.values().cloned().collect();
                listed.sort_by_key(|entry| entry.observed_at);
                (provider.clone(), listed)
            })
            .collect()
    }

    fn shown(&self, settings: &Settings) -> BTreeMap<String, ShownPlan> {
        let plans = lock(&self.plans);
        plans.plans.iter().map(|(provider, plan)| {
            let windows = plan.windows.values()
                .map(|window| ShownWindow {
                    floor: settings.floor(settings_name(provider), window),
                    window: window.clone(),
                })
                .collect();
            let failure = plans.asking.get(provider).and_then(|asking| asking.failure);
            (provider.clone(), ShownPlan { windows, failure })
        }).collect()
    }

    /// Asks for plans older than `SHORT_WAIT` to be read again; several askers share one read.
    fn want_fresh(&self) {
        for asking in lock(&self.plans).asking.values_mut() {
            asking.wanted |= !asking.busy && asking.may_ask();
        }
        self.wake.notify_all();
    }

    /// Whether a read is under way that is worth waiting for: one that failed last time is not.
    fn reading(&self) -> bool {
        lock(&self.plans).asking.values().any(|asking| {
            let busy = asking.busy && asking.attempted.is_some_and(|at| at.elapsed() < PROBE_TIMEOUT);
            (busy || asking.wanted) && asking.failures == 0
        })
    }

    /// Reads one provider's plan now and then, for as long as Core runs.
    fn keep_asking(&self, provider: &str, source: &Source) {
        loop {
            let settings = self.settings();
            let mut wait = SHORT_WAIT;
            if settings.mode != Mode::Off {
                self.asking(provider, |asking| {
                    asking.busy = true;
                    asking.wanted = false;
                    asking.attempted = Some(Instant::now());
                });
                let answer = source.ask();
                let mut plans = lock(&self.plans);
                let plan = plans.plans.entry(provider.to_owned()).or_default();
                let failure = answer.and_then(|answer| plan.take(source.kind, &answer, now_ms())).err();
                let windows: Vec<PlanWindow> = plan.windows.values().cloned().collect();
                let asking = plans.asking.entry(provider.to_owned()).or_default();
                asking.busy = false;
                asking.failure = failure;
                asking.failures = if failure.is_some() { asking.failures.saturating_add(1) } else { 0 };
                wait = next_wait(&windows, |window| settings.floor(settings_name(provider), window),
                    asking.failures, now_ms());
            } else {
                self.asking(provider, |asking| asking.wanted = false);
            }
            let plans = lock(&self.plans);
            let _ = self.wake.wait_timeout_while(plans, wait, |plans| {
                !plans.asking.get(provider).is_some_and(|asking| asking.wanted)
            });
        }
    }

    fn asking(&self, provider: &str, change: impl FnOnce(&mut Asking)) {
        change(lock(&self.plans).asking.entry(provider.to_owned()).or_default());
    }
}

impl Plan {
    /// `false`, with nothing changed, where that would be more than a plan can hold.
    fn read_codex(&mut self, payload: &Value, partial: bool, now: u64) -> bool {
        if !plan_limits::is_small(payload) {
            return false;
        }
        let known = if partial {
            let mut merged = self.codex.clone().unwrap_or(Value::Null);
            plan_limits::merge_codex_update(&mut merged, payload);
            merged
        } else {
            payload.clone()
        };
        let mut windows = plan_limits::codex_windows(&known, now);
        if windows.len() > MAX_PLAN_WINDOWS || !plan_limits::is_small(&known) {
            return false;
        }
        if partial {
            // A window the notice left out was last heard of earlier.
            let named = plan_limits::codex_windows(payload, now);
            let prefix = plan_limits::other_limit(&known, payload)
                .map_or(String::new(), |limit| format!("~{limit}/"));
            for (key, window) in &mut windows {
                // Heard of is a window whose share was said: a notice that only names it does not
                // make an older share any newer.
                let heard = key.strip_prefix(&prefix)
                    .and_then(|slot| named.get(slot))
                    .is_some_and(|said| said.remaining.is_some());
                if let Some(before) = self.windows.get(key).filter(|_| !heard) {
                    window.observed_at = before.observed_at;
                }
            }
        }
        self.windows = windows;
        self.codex = Some(known);
        true
    }

    fn take(&mut self, kind: Kind, answer: &Value, now: u64) -> Result<(), &'static str> {
        const UNREADABLE: &str = "the answer could not be read";
        match kind {
            Kind::Codex if !answer["rateLimits"].is_object() => return Err(UNREADABLE),
            Kind::Codex => {
                if !self.read_codex(answer, false, now) {
                    return Err(TOO_LARGE);
                }
            }
            Kind::Antigravity => {
                let windows = plan_limits::antigravity_windows(answer, now).ok_or(UNREADABLE)?;
                if windows.len() > MAX_PLAN_WINDOWS {
                    return Err(TOO_LARGE);
                }
                self.windows = windows;
            }
        }
        Ok(())
    }
}

/// How long until a plan is read again.
fn next_wait(
    windows: &[PlanWindow], floor: impl Fn(&PlanWindow) -> Option<u8>, failures: u32, now: u64,
) -> Duration {
    if failures > 0 {
        return USUAL_WAIT.saturating_mul(1 << (failures - 1).min(8)).min(LONGEST_WAIT);
    }
    let near = windows.iter().any(|window| {
        matches!((window.remaining, floor(window)), (Some(left), Some(floor)) if left <= floor.saturating_add(NEAR_FLOOR))
    });
    let usual = if near { SHORT_WAIT } else { USUAL_WAIT };
    // A little after the reset, so that the answer is of the new period.
    windows.iter().filter_map(|window| window.resets_at)
        .map(|at| Duration::from_millis(at.saturating_sub(now)) + Duration::from_secs(5))
        .fold(usual, Duration::min)
        .max(SHORT_WAIT)
}

/// How `provider` is named among those that can take new work, where it can. Antigravity's two
/// groups of models run out apart, so one of them may have room while the other has none.
fn room(settings: &Settings, provider: &str, refused: bool, windows: &Windows) -> Option<String> {
    let takes = |model| !matches!(settings.judge(provider, model, windows.values(), now_ms()), Verdict::Refuse(_));
    if provider != "antigravity" {
        return (!refused && takes(None)).then(|| provider.to_owned());
    }
    match (takes(Some("gemini")), takes(Some("claude"))) {
        (true, true) => (!refused).then(|| provider.to_owned()),
        (true, false) => Some(format!("{provider} (Gemini models only)")),
        (false, true) => Some(format!("{provider} (Claude/GPT models only)")),
        (false, false) => None,
    }
}

/// The provider as `usage.json` names it.
fn settings_name(provider: &str) -> &str {
    if provider == "acp-agy" { "antigravity" } else { provider }
}

#[derive(Clone, Copy)]
enum Kind {
    Codex,
    Antigravity,
}

/// How one provider is asked for its plan without running a turn.
struct Source {
    kind: Kind,
    executable: PathBuf,
    args: Vec<String>,
    working_dir: Option<PathBuf>,
}

impl Source {
    fn ask(&self) -> Result<Value, &'static str> {
        // `agy` draws its terminal screen unless told that nobody is looking.
        let quiet: &[(&str, &str)] = match self.kind {
            Kind::Codex => &[],
            Kind::Antigravity => &[("CI", "1"), ("TERM", "dumb")],
        };
        let process = spawn_owned_stdio_process_with(
            &self.executable, &self.args, self.working_dir.as_deref(), quiet,
        ).map_err(|_| "its command could not be started")?;
        let control = process.control.clone();
        let answer = match self.kind {
            Kind::Codex => ask_codex(process),
            Kind::Antigravity => read_json(process),
        };
        control.terminate_and_reap(TERMINATE_TIMEOUT);
        answer
    }
}

const NO_ANSWER: &str = "it did not answer in time";
const ENDED: &str = "its command ended without an answer";
const TOO_LARGE: &str = "its answer was too large";

/// The JSON lines a command prints, until it ends, prints something else, or passes a limit.
/// Nothing is read after that, so a command that goes on is held by its full pipe until it is ended.
fn limited_frames(stdout: File) -> Receiver<Result<Value, &'static str>> {
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let mut left = LINES_LIMIT;
        loop {
            let limit = left.min(LINE_LIMIT);
            let mut line = Vec::new();
            // One byte over the limit tells a line that passes it from one that just fits.
            let Ok(read) = (&mut stdout).take(limit + 1).read_until(b'\n', &mut line) else { break };
            if read as u64 > limit {
                let _ = sender.send(Err(TOO_LARGE));
                break;
            }
            left -= read as u64;
            let Ok(frame) = serde_json::from_slice(&line) else { break };
            if sender.send(Ok(frame)).is_err() {
                break;
            }
        }
    });
    frames
}

/// Asks a `codex app-server` of its own, which is given no thread and so runs no turn.
fn ask_codex(process: OwnedStdioProcess) -> Result<Value, &'static str> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut stdin = process.stdin;
    let frames = limited_frames(process.stdout);
    let mut send = |message: Value| {
        writeln!(stdin, "{message}").and_then(|()| stdin.flush()).map_err(|_| ENDED)
    };
    let answer = |id: u32| -> Result<Value, &'static str> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = frames.recv_timeout(left).map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => NO_ANSWER,
                mpsc::RecvTimeoutError::Disconnected => ENDED,
            })??;
            if frame.get("method").is_none() && frame["id"] == id {
                // The provider's own message is not kept: it may name the account.
                return frame.get("result").cloned().ok_or("it answered with an error");
            }
        }
    };
    send(json!({ "id": 1, "method": "initialize", "params": {
        "clientInfo": { "name": "grimoire-core", "version": env!("CARGO_PKG_VERSION") } } }))?;
    answer(1)?;
    send(json!({ "method": "initialized" }))?;
    send(json!({ "id": 2, "method": "account/rateLimits/read", "params": {} }))?;
    answer(2)
}

/// Reads the one JSON document a command prints before it ends.
fn read_json(process: OwnedStdioProcess) -> Result<Value, &'static str> {
    drop(process.stdin);
    let (sender, printed) = mpsc::channel();
    let stdout = process.stdout;
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let read = stdout.take(OUTPUT_LIMIT + 1).read_to_end(&mut text);
        let _ = sender.send(read.map(|_| text));
    });
    let text = printed.recv_timeout(PROBE_TIMEOUT).map_err(|_| NO_ANSWER)?.map_err(|_| ENDED)?;
    if text.len() as u64 > OUTPUT_LIMIT {
        return Err(TOO_LARGE);
    }
    if text.iter().all(u8::is_ascii_whitespace) {
        return Err(ENDED);
    }
    serde_json::from_slice(&text).map_err(|_| "the answer could not be read")
}

/// The providers that can be asked, from the same settings that let Core run them.
fn sources() -> Vec<(String, Source)> {
    if let Ok(fixture) = env::var("GRIMOIRE_CORE_FIXTURE_USAGE") {
        return fixture.split(',').filter_map(|one| {
            let (provider, scenario) = one.split_once('=')?;
            Some((provider.to_owned(), Source {
                kind: if provider == "acp-agy" { Kind::Antigravity } else { Kind::Codex },
                executable: env::current_exe().ok()?,
                args: [SYNTHETIC_USAGE_ARG, provider, scenario].map(str::to_owned).to_vec(),
                working_dir: None,
            }))
        }).collect();
    }
    let working_dir = env::var_os("GRIMOIRE_CORE_WORK_DIR").map(PathBuf::from);
    let mut sources = Vec::new();
    let mut add = |provider: &str, bin: &str, kind: Kind, args: &[&str]| {
        if let Some(executable) = env::var_os(bin).map(PathBuf::from) {
            let args = args.iter().map(|&arg| arg.to_owned()).collect();
            sources.push((provider.to_owned(), Source { kind, executable, args, working_dir: working_dir.clone() }));
        }
    };
    add("codex", "GRIMOIRE_CORE_CODEX_BIN", Kind::Codex, &["app-server", "--listen", "stdio://"]);
    if env::var("GRIMOIRE_CORE_ENABLE_AGY_ACP").is_ok_and(|value| value == "1") {
        add("acp-agy", "GRIMOIRE_CORE_AGY_BIN", Kind::Antigravity,
            &["--print", "/usage", "--output-format", "json", "--print-timeout", "10s"]);
    }
    sources
}

/// Starts asking the configured providers. Never fails: without a thread a plan stays unknown.
/// The threads are not waited for at shutdown; the job of a command they run ends with Core.
pub(crate) fn start(usage: &Arc<ProviderUsage>) {
    if env::var_os("GRIMOIRE_CORE_CLAUDE_BIN").is_some() {
        // Claude has no way to be asked; its plan is known once a turn of it has run.
        lock(&usage.plans).plans.entry("claude".to_owned()).or_default();
    }
    for (provider, source) in sources() {
        let asked = usage.clone();
        lock(&usage.plans).plans.entry(provider.clone()).or_default();
        usage.asking(&provider, |asking| asking.wanted = true);
        let name = provider.clone();
        let started = std::thread::Builder::new()
            .name(format!("usage-{provider}"))
            .spawn(move || asked.keep_asking(&name, &source));
        if started.is_err() {
            usage.asking(&provider, |asking| {
                asking.wanted = false;
                asking.failure = Some("Core could not start asking");
            });
        }
    }
}

#[derive(Serialize)]
struct ShownWindow {
    #[serde(flatten)]
    window: PlanWindow,
    /// Percent to be left, as the person set it; null where none is.
    floor: Option<u8>,
}

#[derive(Serialize)]
struct ShownPlan {
    windows: Vec<ShownWindow>,
    /// Why the last attempt to read the plan failed; the windows are then of an earlier one.
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UsageResponse {
    providers: BTreeMap<String, Vec<UsageEntry>>,
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    plans: Option<BTreeMap<String, ShownPlan>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings_problem: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gate: Option<Gate>,
}

/// The value of `name` in a query string, percent escapes taken out.
fn query_value(query: &str, name: &str) -> Option<String> {
    let value = query.split('&').find_map(|part| part.strip_prefix(name)?.strip_prefix('='))?;
    let (mut bytes, mut rest) = (Vec::new(), value.as_bytes());
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = (byte == b'%').then(|| tail.get(..2)).flatten()
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        bytes.push(escaped.unwrap_or(byte));
        rest = if escaped.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8(bytes).ok()
}

#[derive(Serialize)]
struct Gate {
    action: &'static str,
    message: String,
}

/// `?fresh=1` has plans older than a minute read again first, for at most `FRESH_WAIT`.
/// `?judge=<provider>&model=<model>` also says what holds for new work on them.
async fn read(State(state): State<Arc<AppState>>, RawQuery(query): RawQuery) -> Json<UsageResponse> {
    let usage = &state.usage;
    let settings = usage.settings();
    let query = query.unwrap_or_default();
    if settings.mode != Mode::Off && query_value(&query, "fresh").as_deref() == Some("1") {
        usage.want_fresh();
        let deadline = Instant::now() + FRESH_WAIT;
        while usage.reading() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let model = query_value(&query, "model");
    let gate = query_value(&query, "judge").and_then(|provider| match usage.gate(&provider, model.as_deref()) {
        Verdict::Clear => None,
        Verdict::Warn(short) => Some(Gate { action: "warn", message: short.what().to_owned() }),
        Verdict::Refuse(short) => Some(Gate { action: "refuse", message: short.what().to_owned() }),
    });
    Json(UsageResponse {
        providers: usage.snapshot(),
        mode: settings.mode.name(),
        plans: (settings.mode != Mode::Off).then(|| usage.shown(&settings)),
        settings_problem: settings.problem,
        gate,
    })
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/provider-usage", get(read))
}

/// Prints 300 MB, or as much as is read of it: an end, so that a Core without a limit fails a
/// test and not the computer.
fn pour(million: &str) -> ExitCode {
    let mut stdout = std::io::stdout().lock();
    for _ in 0..300 {
        if stdout.write_all(million.as_bytes()).is_err() {
            return ExitCode::FAILURE;
        }
    }
    let _ = stdout.flush();
    std::thread::sleep(Duration::from_secs(600));
    ExitCode::SUCCESS
}

/// Stands in for `codex app-server` and `agy --print /usage`, well behaved or not.
pub(crate) fn maybe_run_synthetic_usage() -> Option<ExitCode> {
    let mut args = env::args().skip(1);
    if args.next()? != SYNTHETIC_USAGE_ARG {
        return None;
    }
    let (provider, scenario) = (args.next()?, args.next()?);
    if crate::process_ownership::has_sensitive_core_env() {
        return Some(ExitCode::FAILURE);
    }
    match scenario.as_str() {
        "crash" => return Some(ExitCode::FAILURE),
        "hang" => std::thread::sleep(Duration::from_secs(600)),
        "garbage" => {
            println!("not json");
            return Some(ExitCode::SUCCESS);
        }
        _ => {}
    }
    if provider == "acp-agy" && scenario == "longline" {
        return Some(pour(&"x".repeat(1_000_000)));
    }
    if provider == "acp-agy" {
        println!("{:#}", json!({ "command": { "data": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "window": "5h", "remaining_fraction": 0.0, "reset_time": "2099-01-01T00:00:00Z" },
                { "window": "weekly", "remaining_fraction": 0.5, "reset_time": "2099-01-02T00:00:00Z" } ] },
            { "name": "Claude and GPT models", "buckets": [
                { "window": "5h", "remaining_fraction": 0.8, "reset_time": "2099-01-01T00:00:00Z" } ] },
        ] } } }));
        return Some(ExitCode::SUCCESS);
    }
    for line in std::io::stdin().lines().map_while(Result::ok) {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let answer = match message["method"].as_str() {
            Some("initialize") => json!({ "id": message["id"], "result": {} }),
            Some("account/rateLimits/read") if scenario == "error" => {
                json!({ "id": message["id"], "error": { "message": "secret@example.test has no plan" } })
            }
            Some("account/rateLimits/read") if scenario == "longline" => return Some(pour(&"x".repeat(1_000_000))),
            Some("account/rateLimits/read") if scenario == "flood" => {
                return Some(pour(&format!("{}\n", json!({ "method": "noise", "params": "x".repeat(1_000) })).repeat(1_000)));
            }
            Some("account/rateLimits/read") if scenario == "cut" => {
                print!(r#"{{"id":{},"result":{{"rateLimits":{{"primary":{{"usedPercent":1"#, message["id"]);
                return Some(ExitCode::SUCCESS);
            }
            Some("account/rateLimits/read") if scenario == "shape" => {
                json!({ "id": message["id"], "result": { "rateLimits": [{ "primary": "?" }] } })
            }
            // Well formed, but naming far more limits than an account has.
            Some("account/rateLimits/read") if matches!(scenario.as_str(), "crowd" | "many") => {
                let limits: serde_json::Map<String, Value> = (0..if scenario == "crowd" { 100_000 } else { 100 })
                    .map(|limit| (format!("limit-{limit}"), json!({
                        "primary": { "usedPercent": 1, "windowDurationMins": 300 },
                        "secondary": { "usedPercent": 1, "windowDurationMins": 10_080 } })))
                    .collect();
                json!({ "id": message["id"], "result": {
                    "rateLimits": { "primary": { "usedPercent": 1 } }, "rateLimitsByLimitId": limits } })
            }
            Some("account/rateLimits/read") => json!({ "id": message["id"], "result": { "rateLimits": {
                "limitId": "codex",
                "primary": { "usedPercent": 1, "windowDurationMins": 300, "resetsAt": 4_070_908_800u64 },
                "secondary": { "usedPercent": 100, "windowDurationMins": 10_080, "resetsAt": null },
            } } }),
            _ => continue,
        };
        println!("{answer}");
    }
    Some(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage() -> ProviderUsage {
        ProviderUsage::new(PathBuf::from("no-such-folder/usage.json"))
    }

    fn window(left: u8, resets_at: Option<u64>) -> PlanWindow {
        PlanWindow { group: None, window: "5h".to_owned(), remaining: Some(left), resets_at, observed_at: 0 }
    }

    #[test]
    fn a_partial_notice_keeps_the_weekly_window_and_when_it_was_heard() {
        let usage = usage();
        usage.record("codex", "account", &json!({ "rateLimits": { "limitId": "codex",
            "primary": { "usedPercent": 10, "windowDurationMins": 300, "resetsAt": 4_070_908_800u64 },
            "secondary": { "usedPercent": 92, "windowDurationMins": 10_080, "resetsAt": 4_070_908_800u64 } } }), false);
        std::thread::sleep(Duration::from_millis(20));
        usage.record("codex", "account", &json!({ "rateLimits": {
            "primary": { "usedPercent": 11, "windowDurationMins": 300 } } }), true);

        let said = &usage.snapshot()["codex"][0].payload["rateLimits"];
        assert_eq!((&said["primary"]["usedPercent"], &said["secondary"]["usedPercent"]), (&json!(11), &json!(92)));
        let plans = lock(&usage.plans);
        let windows = &plans.plans["codex"].windows;
        assert_eq!((windows["primary"].remaining, windows["secondary"].remaining), (Some(89), Some(8)));
        assert!(windows["primary"].observed_at > windows["secondary"].observed_at);
        drop(plans);

        // A full answer is the whole truth: a window it no longer has is gone.
        usage.record("codex", "account", &json!({ "rateLimits": {
            "secondary": { "usedPercent": 93, "windowDurationMins": 10_080 } } }), false);
        assert_eq!(lock(&usage.plans).plans["codex"].windows.len(), 1);
    }

    #[test]
    fn what_turns_report_is_kept_only_while_it_is_small() {
        let usage = usage();
        let full = json!({ "rateLimits": { "limitId": "codex", "primary": { "usedPercent": 10 } } });
        usage.record("codex", "account", &full, false);
        usage.record("codex", "account", &json!({ "rateLimits": { "primary": { "usedPercent": 99 } },
            "more": "x".repeat(100_000) }), false);
        let said = |usage: &ProviderUsage| usage.snapshot()["codex"][0].payload.clone();
        assert_eq!(said(&usage), full);
        assert_eq!(lock(&usage.plans).plans["codex"].windows["primary"].remaining, Some(90));

        // Neither do notices that each name another limit add up.
        for limit in 0..1_000 {
            usage.record("codex", "account", &json!({ "rateLimits": { "limitId": format!("limit-{limit}"),
                "primary": { "usedPercent": 50, "windowDurationMins": 300 } } }), true);
        }
        assert!(said(&usage).to_string().len() <= 64_000);
        assert_eq!(lock(&usage.plans).plans["codex"].windows.len(), MAX_PLAN_WINDOWS);
        // The plan's own window is still followed.
        usage.record("codex", "account", &json!({ "rateLimits": { "primary": { "usedPercent": 12 } } }), true);
        assert_eq!(lock(&usage.plans).plans["codex"].windows["primary"].remaining, Some(88));
    }

    #[test]
    fn another_limits_notice_is_never_the_plans_own() {
        let notice = |limit: Value, used: u8| json!({ "rateLimits": { "limitId": limit,
            "primary": { "usedPercent": used, "windowDurationMins": 300 } } });
        let left = |usage: &ProviderUsage| -> Vec<(Option<String>, String, Option<u8>)> {
            lock(&usage.plans).plans["codex"].windows.values()
                .map(|one| (one.group.clone(), one.window.clone(), one.remaining)).collect()
        };
        let own = |window: &str, left| (None, window.to_owned(), left);
        let extra = |left| (Some("extra".to_owned()), "5h".to_owned(), Some(left));
        let said = |usage: &ProviderUsage| usage.snapshot()["codex"][0].payload["rateLimits"].clone();

        // First of all, before any full answer: the plan's own windows are unknown, not used up.
        let usage = usage();
        usage.record("codex", "account", &notice(json!("extra"), 100), true);
        assert_eq!(left(&usage), [own("5h", None), own("weekly", None), extra(0)]);
        assert_eq!(said(&usage), json!({}));
        // A notice that names no limit, or an empty one, is about the plan's own.
        usage.record("codex", "account", &notice(Value::Null, 10), true);
        assert_eq!(left(&usage), [own("5h", Some(90)), extra(0)]);
        usage.record("codex", "account", &notice(json!(""), 11), true);
        usage.record("codex", "account", &notice(json!("extra"), 99), true);
        assert_eq!(left(&usage), [own("5h", Some(89)), extra(1)]);
        assert_eq!(said(&usage)["primary"]["usedPercent"], 11);

        // After a full answer that does not name its limit.
        usage.record("codex", "account", &json!({ "rateLimits": {
            "primary": { "usedPercent": 20, "windowDurationMins": 300 } } }), false);
        usage.record("codex", "account", &notice(json!("extra"), 100), true);
        assert_eq!(left(&usage), [own("5h", Some(80)), extra(0)]);
        assert_eq!(said(&usage)["primary"]["usedPercent"], 20);
        usage.record("codex", "account", &notice(json!("codex"), 21), true);
        assert_eq!(left(&usage), [own("5h", Some(79)), extra(0)]);

        // A full answer may name another limit as the plan's own.
        usage.record("codex", "account", &notice(json!("extra"), 30), false);
        usage.record("codex", "account", &notice(json!("codex"), 100), true);
        assert_eq!(left(&usage), [own("5h", Some(70)), (Some("codex".to_owned()), "5h".to_owned(), Some(0))]);
    }

    #[test]
    fn a_plan_is_read_more_often_near_a_floor_and_less_often_while_it_fails() {
        let minutes = |minutes: u64| Duration::from_secs(minutes * 60);
        let floor = |_: &PlanWindow| Some(30);
        assert_eq!(next_wait(&[window(9, None)], |_| None, 0, 0), minutes(5));
        assert_eq!(next_wait(&[window(46, None)], floor, 0, 0), minutes(5));
        assert_eq!(next_wait(&[window(45, None)], floor, 0, 0), minutes(1));
        assert_eq!(next_wait(&[window(80, Some(120_000))], floor, 0, 0), Duration::from_secs(125));
        // A reset that has passed is asked about soon, but not without pause.
        assert_eq!(next_wait(&[window(80, Some(1))], floor, 0, 9_000), minutes(1));
        let failing: Vec<Duration> = [1, 2, 3, 4, 5, 90].map(|failures| next_wait(&[], floor, failures, 0)).to_vec();
        assert_eq!(failing, [5, 10, 20, 40, 60, 60].map(minutes));
    }

    #[test]
    fn a_notice_without_a_share_neither_renews_an_old_one_nor_carries_it_to_a_new_period() {
        let dir = std::env::temp_dir().join(format!("grimoire-usage-share-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("usage.json"), r#"{ "mode": "refuse" }"#).unwrap();
        let usage = ProviderUsage::new(dir.join("usage.json"));
        let (reset, later) = (4_070_908_800u64, 4_070_912_400u64);
        let full = json!({ "rateLimits": { "primary":
            { "usedPercent": 10, "windowDurationMins": 300, "resetsAt": reset } } });
        let notice = |said: Value| json!({ "rateLimits": { "primary": said } });
        let unknown = |usage: &ProviderUsage| matches!(usage.gate("codex", None), Verdict::Refuse(Short::Unknown(_)));
        let age = |usage: &ProviderUsage| {
            for window in lock(&usage.plans).plans.get_mut("codex").unwrap().windows.values_mut() {
                window.observed_at -= 31 * 60 * 1000;
            }
        };

        usage.record("codex", "account", &full, false);
        assert_eq!(usage.gate("codex", None), Verdict::Clear);
        age(&usage);
        usage.record("codex", "account", &notice(json!({ "windowDurationMins": 300 })), true);
        assert!(unknown(&usage));
        usage.record("codex", "account", &notice(json!({ "resetsAt": reset })), true);
        assert!(unknown(&usage));

        usage.record("codex", "account", &full, false);
        usage.record("codex", "account", &notice(json!({ "resetsAt": later })), true);
        assert!(unknown(&usage));
        // And stays so through what names no share.
        usage.record("codex", "account", &notice(json!({ "windowDurationMins": 300 })), true);
        assert!(unknown(&usage));
        usage.record("codex", "account", &notice(json!({ "usedPercent": -5 })), true);
        assert!(unknown(&usage));
        usage.record("codex", "account", &notice(json!({ "usedPercent": 20 })), true);
        assert_eq!(usage.gate("codex", None), Verdict::Clear);

        // Claude: a share that cannot be one takes the place of the one known.
        let claude = |used: i32| json!({ "rateLimitType": "five_hour", "utilization": used, "resetsAt": reset });
        usage.record("claude", "five_hour", &claude(50), false);
        assert_eq!(usage.gate("claude", None), Verdict::Clear);
        usage.record("claude", "five_hour", &claude(-1), false);
        assert!(matches!(usage.gate("claude", None), Verdict::Warn(Short::Unknown(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_refusal_names_the_antigravity_group_that_still_has_room() {
        let settings = Settings::default();
        let group = |name: &str, left| PlanWindow { group: Some(name.to_owned()), ..window(left, None) };
        let windows = |gemini, claude| Windows::from(
            [("a".to_owned(), group("Gemini", gemini)), ("b".to_owned(), group("Claude/GPT", claude))]);
        let dir = std::env::temp_dir().join(format!("grimoire-usage-room-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("usage.json"), r#"{ "mode": "refuse" }"#).unwrap();
        let refusing = Settings::read(&dir.join("usage.json"));
        std::fs::remove_dir_all(&dir).unwrap();
        let fresh = |mut windows: Windows| {
            windows.values_mut().for_each(|window| window.observed_at = now_ms());
            windows
        };
        let named = |refused, gemini, claude| room(&refusing, "antigravity", refused, &fresh(windows(gemini, claude)));
        assert_eq!(named(false, 0, 80).as_deref(), Some("antigravity (Claude/GPT models only)"));
        assert_eq!(named(true, 0, 80).as_deref(), Some("antigravity (Claude/GPT models only)"));
        assert_eq!(named(false, 80, 0).as_deref(), Some("antigravity (Gemini models only)"));
        assert_eq!(named(false, 80, 80).as_deref(), Some("antigravity"));
        assert_eq!(named(false, 0, 0), None);
        assert_eq!(room(&settings, "codex", true, &Windows::new()), None);
    }

    #[test]
    fn askers_share_one_read_and_none_follows_within_a_minute() {
        let usage = usage();
        usage.asking("codex", |asking| asking.busy = true);
        usage.want_fresh();
        assert!(!lock(&usage.plans).asking["codex"].wanted);
        usage.asking("codex", |asking| *asking = Asking { attempted: Some(Instant::now()), ..Asking::default() });
        usage.want_fresh();
        assert!(!usage.reading());
        usage.asking("codex", |asking| asking.attempted = Instant::now().checked_sub(SHORT_WAIT));
        usage.want_fresh();
        assert!(usage.reading());
        // One that keeps failing is asked again, but nobody waits for it.
        usage.asking("codex", |asking| asking.failures = 1);
        assert!(lock(&usage.plans).asking["codex"].wanted && !usage.reading());
    }
}
