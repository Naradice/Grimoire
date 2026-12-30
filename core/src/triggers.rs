//! File and interval triggers (`docs/triggers.md`): Core notices that something changed, records it,
//! and registers it with the Task service under an event id that stays the same however often it is
//! sent. Nothing here starts a run or a model: what a registration leads to is the service's rules.
//!
//! `triggers.json` in Core's data directory is the whole allow-list; without it nothing is watched.

use crate::database_path;
use crate::inbox_tools::now;
use crate::knowledge::sha256_hex;
use crate::task_service::{self, Answered, Failure};
use crate::{AppState, database_call};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub(crate) const FILE_NAME: &str = "triggers.json";

const TICK: Duration = Duration::from_secs(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const MAX_TRIGGERS: usize = 16;
/// Shorter, a large folder costs a noticeable share of a core while nothing happens.
const MIN_INTERVAL_SECONDS: u64 = 5;
/// A folder with more entries is not read at all: nothing is picked out of part of it.
const MAX_ENTRIES: usize = 1_000;
const TOO_MANY: &str = "the folder holds too many files";
const MAX_NEW_PER_SCAN: usize = 20;
/// Detected and not yet answered, of one trigger. At this many, detection waits.
const MAX_PENDING: i64 = 100;
/// Held for a person (see `held`), of one trigger. At this many, it detects nothing new.
const DEFAULT_MAX_HELD: u64 = 20;
const MAX_HELD_LIMIT: u64 = 1_000;
/// Waiting for the service to have room, of one trigger. At this many, it detects nothing new.
const DEFAULT_MAX_WAITING: u64 = 200;
const MAX_WAITING_LIMIT: u64 = 10_000;
const TOO_WAITING: &str = "too many events wait for room at the Task service: nothing new is detected until there is some";
/// Between tries of a full service: at least what it says, at most this unless it says more.
const DEFAULT_MAX_RETRY_SECONDS: u64 = 900;
/// Where the service does not say (one from before it did).
const DEFAULT_RETRY_AFTER: u64 = 60;
const TOO_HELD: &str = "too many events are held: nothing new is detected until they are resolved";
/// In `token_hash`: who it may have been sent as is not known. No token has this.
const UNKNOWN_SENDER: &str = "";
/// The Task service's own limits.
const MAX_TITLE: usize = 80;
const MAX_INSTRUCTIONS: usize = 8_000;
const MAX_DONE_WHEN: usize = 2_000;
const DEFAULT_MAX_BYTES: u64 = 16 * 1024;
const MAX_BYTES_LIMIT: u64 = 32 * 1024;
const MAX_BACKOFF_SECONDS: i64 = 300;
/// Answers that were not usable. A service that cannot be reached is not counted: it is waited for.
const MAX_FAILURES: i64 = 100;
const KEPT_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// What is remembered of files that are gone, per trigger: the newest this many, for `KEPT_MS`.
const MAX_GONE: i64 = 1_000;
/// How often every file is read again whatever its metadata says: for a file system that does not tell
/// one file from another put in its place.
const RECHECK: Duration = Duration::from_secs(600);

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    // `trigger_cursors` is what has been seen. An interval trigger has one row, with an empty name,
    // its interval in `size` and its last slot in `hash`. `trigger_gone` names the cursors whose file
    // was not there at the last listing.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS trigger_cursors (
            trigger_id TEXT NOT NULL,
            name TEXT NOT NULL,
            size INTEGER NOT NULL,
            modified INTEGER NOT NULL,
            hash TEXT NOT NULL,
            event_id TEXT NOT NULL,
            PRIMARY KEY (trigger_id, name)
        );
        CREATE TABLE IF NOT EXISTS trigger_gone (
            trigger_id TEXT NOT NULL,
            name TEXT NOT NULL,
            gone_at INTEGER NOT NULL,
            PRIMARY KEY (trigger_id, name)
        );
        CREATE TABLE IF NOT EXISTS trigger_events (
            trigger_id TEXT NOT NULL,
            event_id TEXT NOT NULL,
            subject TEXT NOT NULL,
            body TEXT,
            state TEXT NOT NULL CHECK (state IN ('detected', 'registered', 'rejected', 'failed')),
            reason TEXT,
            task_id TEXT,
            attempts INTEGER NOT NULL DEFAULT 0,
            failures INTEGER NOT NULL DEFAULT 0,
            next_at INTEGER NOT NULL DEFAULT 0,
            detected_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (trigger_id, event_id)
        );
        CREATE INDEX IF NOT EXISTS trigger_events_due ON trigger_events (state, trigger_id, next_at);",
    )?;
    // Added later. `stamp`: see `safe_file_stamp`. `refused`: the last event was turned down, kept here
    // as the event itself is removed in time. `token_hash`: of the token the event was detected under.
    add_column(tx, "trigger_cursors", "stamp", "TEXT")?;
    add_column(tx, "trigger_events", "token_hash", "TEXT")?;
    // `maybe_sent`: the service may have made its Task, as far as Core can tell. `resend_token`: the
    // cursor's event was turned down or given up while that was so, and saving the same content again sends
    // that event again, under this token only.
    if add_column(tx, "trigger_events", "maybe_sent", "INTEGER NOT NULL DEFAULT 0")? {
        tx.execute("UPDATE trigger_events SET maybe_sent = 1 WHERE failures > 0", [])?;
    }
    add_column(tx, "trigger_cursors", "resend_token", "TEXT")?;
    // The seconds between tries while there is no room, kept over answers that decide nothing.
    add_column(tx, "trigger_events", "capacity_wait", "INTEGER NOT NULL DEFAULT 0")?;
    // Above 0: the service had no room (`waiting_capacity`), and how often it has said so to this event.
    add_column(tx, "trigger_events", "waiting", "INTEGER NOT NULL DEFAULT 0")?;
    // The service's own `Retry-After` of this request: not sent again before, whatever else makes it due.
    add_column(tx, "trigger_events", "not_before", "INTEGER NOT NULL DEFAULT 0")?;
    // Stored before the token was kept, sent, and not answered usably: the service may have made a Task
    // for a token that is not known any more, so it is sent with none. Those never answered that way are
    // bound to the token in use when first looked at by `send`.
    tx.execute(
        "UPDATE trigger_events SET token_hash = ?1, reason = 'sender_unknown'
          WHERE state = 'detected' AND token_hash IS NULL AND failures > 0",
        [UNKNOWN_SENDER],
    )?;
    if add_column(tx, "trigger_cursors", "refused", "INTEGER NOT NULL DEFAULT 0")? {
        tx.execute(
            "UPDATE trigger_cursors SET refused = 1 WHERE EXISTS (SELECT 1 FROM trigger_events e
               WHERE e.trigger_id = trigger_cursors.trigger_id AND e.event_id = trigger_cursors.event_id
                 AND e.state IN ('rejected', 'failed'))",
            [],
        )?;
    }
    Ok(())
}

/// Whether it had to be added.
fn add_column(tx: &Transaction<'_>, table: &str, column: &str, kind: &str) -> rusqlite::Result<bool> {
    let there: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, column],
        |r| r.get(0),
    )?;
    if !there {
        tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"), [])?;
    }
    Ok(!there)
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Files,
    Interval,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Interval => "interval",
        }
    }
}

/// No `Debug`: it holds the token.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    id: String,
    kind: Kind,
    /// `files`: the folder watched, relative to the vault.
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    interval_seconds: Option<u64>,
    /// How long a file must stay as it is before it is read.
    #[serde(default)]
    settle_seconds: Option<u64>,
    #[serde(default)]
    max_bytes: Option<u64>,
    token: String,
    /// The folder of the Task, as the service's start rules name it.
    task_folder: String,
    #[serde(default)]
    repository: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    done_when: Option<String>,
    #[serde(default)]
    max_held: Option<u64>,
    #[serde(default)]
    max_waiting: Option<u64>,
    #[serde(default)]
    max_retry_seconds: Option<u64>,
}

impl Entry {
    fn interval(&self) -> u64 {
        self.interval_seconds.unwrap_or(30)
    }

    fn settle(&self) -> Duration {
        Duration::from_secs(self.settle_seconds.unwrap_or(5))
    }

    fn max_bytes(&self) -> u64 {
        self.max_bytes.unwrap_or(DEFAULT_MAX_BYTES)
    }

    fn max_held(&self) -> u64 {
        self.max_held.unwrap_or(DEFAULT_MAX_HELD)
    }

    fn max_waiting(&self) -> u64 {
        self.max_waiting.unwrap_or(DEFAULT_MAX_WAITING)
    }

    fn max_retry_seconds(&self) -> u64 {
        self.max_retry_seconds.unwrap_or(DEFAULT_MAX_RETRY_SECONDS)
    }

    fn problem(&self, min_interval: u64) -> Option<&'static str> {
        let id = !self.id.is_empty()
            && self.id.len() <= 64
            && self.id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        let text = |value: &Option<String>, max: usize| value.as_deref().is_none_or(|v| !v.trim().is_empty() && length(v) <= max);
        if !id {
            Some("id")
        } else if self.token.is_empty() || self.token.len() > 512 || !self.token.bytes().all(|b| b.is_ascii_graphic()) {
            Some("token")
        } else if self.task_folder.trim().is_empty() || length(&self.task_folder) > 500 {
            Some("taskFolder")
        } else if !(min_interval..=86_400).contains(&self.interval()) {
            Some("intervalSeconds must be 5 to 86400")
        } else if !(1..=3_600).contains(&self.settle().as_secs()) {
            Some("settleSeconds")
        } else if !(1..=MAX_BYTES_LIMIT).contains(&self.max_bytes()) {
            Some("maxBytes")
        } else if !(1..=MAX_HELD_LIMIT).contains(&self.max_held()) {
            Some("maxHeld")
        } else if !(1..=MAX_WAITING_LIMIT).contains(&self.max_waiting()) {
            Some("maxWaiting")
        } else if !(1..=86_400).contains(&self.max_retry_seconds()) {
            Some("maxRetrySeconds")
        } else if !text(&self.title, MAX_TITLE) {
            Some("title")
        } else if !text(&self.instructions, MAX_INSTRUCTIONS) {
            Some("instructions")
        } else if !text(&self.done_when, MAX_DONE_WHEN) {
            Some("doneWhen")
        } else if self.kind == Kind::Interval && (self.title.is_none() || self.instructions.is_none()) {
            Some("an interval trigger needs title and instructions")
        } else if self.kind == Kind::Files && self.folder.is_none() {
            Some("folder")
        } else {
            None
        }
    }
}

/// UTF-16 units, as the service counts.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(Default)]
struct Config {
    entries: Vec<Entry>,
    /// What was ignored, and why. Never a value from the file but the id.
    problems: Vec<(String, &'static str)>,
    /// Every token written in the file, also of an entry that is ignored.
    tokens: Vec<String>,
    /// There is no file at all, which is not the same as one that sets up nothing.
    missing: bool,
}

/// A debug build that serves no operational vault can be told by its tests to look more often.
fn min_interval() -> u64 {
    let test = cfg!(debug_assertions)
        && std::env::var_os("GRIMOIRE_CORE_TEST_TRIGGER_INTERVALS").is_some_and(|value| value == "1")
        && database_path::operational_vault().is_none();
    if test { 1 } else { MIN_INTERVAL_SECONDS }
}

/// A test of the debug build may shorten it, as with the intervals.
fn recheck() -> Duration {
    let test = std::env::var("GRIMOIRE_CORE_TEST_TRIGGER_RECHECK_SECONDS").ok().and_then(|value| value.parse().ok());
    match test {
        Some(seconds) if min_interval() == 1 => Duration::from_secs(seconds),
        _ => RECHECK,
    }
}

fn read_config(file: &Path) -> Config {
    let mut config = Config::default();
    let text = match fs::metadata(file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            config.missing = true;
            return config;
        }
        Ok(metadata) if metadata.len() <= MAX_CONFIG_BYTES => fs::read_to_string(file).ok(),
        _ => None,
    };
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        triggers: Vec<Value>,
    }
    let Some(file) = text.and_then(|text| serde_json::from_str::<File>(text.trim_start_matches('\u{feff}')).ok()) else {
        config.problems.push((String::new(), "the file cannot be read"));
        return config;
    };
    let mut ids = HashSet::new();
    for (index, value) in file.triggers.into_iter().enumerate() {
        let id = value["id"].as_str().filter(|id| id.len() <= 64).map_or_else(|| format!("#{index}"), str::to_owned);
        config.tokens.extend(value["token"].as_str().filter(|token| !token.is_empty()).map(str::to_owned));
        let problem = if index >= MAX_TRIGGERS {
            "too many triggers"
        } else {
            match serde_json::from_value::<Entry>(value) {
                Err(_) => "a field is missing, unknown or of the wrong type",
                Ok(entry) => match entry.problem(min_interval()) {
                    Some(problem) => problem,
                    None if !ids.insert(entry.id.clone()) => "the id is used twice",
                    None => {
                        config.entries.push(entry);
                        continue;
                    }
                },
            }
        };
        config.problems.push((id, problem));
    }
    refuse(&mut config, "it holds a credential", |entry, _, tokens| {
        [&entry.title, &entry.instructions, &entry.done_when, &entry.repository, &entry.project_id]
            .into_iter()
            .flatten()
            .chain([&entry.task_folder])
            .any(|text| holds_any(text, tokens))
    });
    // Two that watch one folder would give one file the same event id.
    let same_folder = |a: &Entry, b: &Entry| {
        a.kind == Kind::Files
            && b.kind == Kind::Files
            && a.folder.as_deref().map(str::to_lowercase) == b.folder.as_deref().map(str::to_lowercase)
    };
    refuse(&mut config, "another files trigger watches the same folder", |entry, entries, _| {
        entries.iter().any(|other| other.id != entry.id && same_folder(entry, other))
    });
    config
}

/// Sets aside the entries `bad` points at, each judged among all of them.
fn refuse(config: &mut Config, problem: &'static str, bad: impl Fn(&Entry, &[Entry], &[String]) -> bool) {
    let refused: Vec<bool> = config.entries.iter().map(|entry| bad(entry, &config.entries, &config.tokens)).collect();
    let mut refused = refused.into_iter();
    let problems = &mut config.problems;
    config.entries.retain(|entry| {
        let drop = refused.next() == Some(true);
        if drop {
            problems.push((entry.id.clone(), problem));
        }
        !drop
    });
}

/// The folder watched: inside the vault, named by plain relative components, none of them hidden
/// (`.grimoire`, `.obsidian`) and none of them a link.
fn watched(folder: &str) -> Option<PathBuf> {
    let vault = database_path::resolve_isolated_vault_root()?;
    // The vault itself may be a synchronised folder; what is below it is what is checked.
    let canonical = fs::canonicalize(vault).ok()?;
    let mut path = match canonical.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(plain) => PathBuf::from(plain),
        None => canonical,
    };
    for part in folder.split('/') {
        if part.starts_with('.') || part.contains('\\') || !database_path::is_valid_relative_component(part) {
            return None;
        }
        path.push(part);
        let metadata = fs::symlink_metadata(&path).ok()?;
        if !metadata.is_dir() || database_path::is_link(&metadata) {
            return None;
        }
    }
    database_path::matches_canonical_path(&path).then_some(path)
}

/// Names of files still being written by the usual writers, and hidden ones.
fn is_temporary(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.starts_with(['.', '~'])
        || name.ends_with('~')
        || [".tmp", ".temp", ".part", ".partial", ".crdownload", ".swp"].iter().any(|end| lower.ends_with(end))
}

fn modified_of(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_nanos()).ok())
        .unwrap_or(0)
}

/// Hidden and system files (`desktop.ini`) are Windows' and Explorer's, not a person's request.
fn is_hidden(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
        metadata.file_attributes() & HIDDEN_OR_SYSTEM != 0
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

fn holds_any(text: &str, secrets: &[String]) -> bool {
    secrets.iter().any(|secret| !secret.is_empty() && text.contains(secret.as_str()))
}

/// What the database knows a file by. A name that holds a credential is not written down; no file
/// name has a `/`, so no other file is known the same way.
fn known_as(name: &str, secrets: &[String]) -> String {
    if holds_any(name, secrets) { hidden_as(name) } else { name.to_owned() }
}

fn hidden_as(name: &str) -> String {
    format!("/withheld/{}", sha256_hex(name.as_bytes()))
}

/// The names of a trigger's cursors that are already kept hidden. A file stays known that way also once
/// what its name held is no longer looked for: it is the same file, and the name is not written back.
fn hidden_names(state: &AppState, trigger: &str) -> rusqlite::Result<HashSet<String>> {
    state.runs.with_transaction(|tx| {
        let names = tx
            .prepare("SELECT name FROM trigger_cursors WHERE trigger_id = ?1 AND name LIKE '/withheld/%'")?
            .query_map([trigger], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        Ok::<_, rusqlite::Error>((names, Vec::new()))
    })
}

/// The content of a file nobody is writing, at most one byte more than `limit`. `None` to try later.
fn read_settled(path: &Path, size: i64, modified: i64, limit: u64) -> Option<Vec<u8>> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // No write sharing: opening fails while a writer holds the file. A link is opened as
        // itself and then refused below.
        const FILE_SHARE_READ_AND_DELETE: u32 = 0x1 | 0x4;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.share_mode(FILE_SHARE_READ_AND_DELETE).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || database_path::is_link(&metadata) {
        return None;
    }
    let mut content = Vec::new();
    (&file).take(limit + 1).read_to_end(&mut content).ok()?;
    let after = file.metadata().ok()?;
    (after.len() as i64 == size && modified_of(&after) == modified).then_some(content)
}

/// What one trigger has seen of a file since it last changed.
struct Sighting {
    size: i64,
    modified: i64,
    stamp: String,
    since: Instant,
}

/// The event of the request on its way, set and looked at inside a database transaction. Not stored:
/// after a restart no answer can arrive any more.
static SENDING: Mutex<Option<(String, String)>> = Mutex::new(None);

fn sending() -> MutexGuard<'static, Option<(String, String)>> {
    SENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Clears the mark however the request ends.
struct Sending;

impl Drop for Sending {
    fn drop(&mut self) {
        *sending() = None;
    }
}

#[derive(Default)]
struct Memory {
    next_scan: HashMap<String, Instant>,
    sightings: HashMap<(String, String), Sighting>,
    /// When every file of a trigger is next read again.
    recheck: HashMap<String, Instant>,
    /// Of the set of credentials the stored names were last looked through for.
    withheld: Option<String>,
    /// Already said.
    problems: HashSet<(String, &'static str)>,
}

/// What a detection puts down: the request to send, or why none will be.
struct Detected {
    event_id: String,
    subject: String,
    request: Result<String, &'static str>,
    token_hash: String,
    /// The event of an earlier detection, sent again.
    resend: bool,
}

/// What must not be sent, wherever in the request it stands: every string of it is looked through.
fn carries(body: &str, secrets: &[String]) -> bool {
    match serde_json::from_str::<Value>(body) {
        Ok(Value::Object(fields)) => fields.values().any(|value| value.as_str().is_some_and(|text| holds_any(text, secrets))),
        _ => true,
    }
}

/// The request, unless it holds a credential.
fn clean(body: String, secrets: &[String]) -> Result<String, &'static str> {
    if carries(&body, secrets) { Err("holds_a_credential") } else { Ok(body) }
}

fn request(entry: &Entry, event_id: &str, title: &str, instructions: &str) -> String {
    let mut body = json!({
        "eventId": event_id,
        "title": title,
        "instructions": instructions,
        "folder": entry.task_folder,
    });
    for (key, value) in [("doneWhen", &entry.done_when), ("repository", &entry.repository), ("projectId", &entry.project_id)] {
        if let Some(value) = value {
            body[key] = json!(value);
        }
    }
    body.to_string()
}

fn title_of(name: &str) -> String {
    let stem = Path::new(name).file_stem().and_then(|stem| stem.to_str()).unwrap_or(name);
    let mut title = String::new();
    for c in stem.chars().filter(|c| !c.is_control()) {
        if length(&title) + c.len_utf16() > MAX_TITLE {
            break;
        }
        title.push(c);
    }
    if title.trim().is_empty() { "File".to_owned() } else { title.trim().to_owned() }
}

/// The request a file makes: its text, under what the trigger says about such files.
fn file_request(entry: &Entry, secrets: &[String], name: &str, content: &[u8], event_id: &str) -> Result<String, &'static str> {
    if content.len() as u64 > entry.max_bytes() {
        return Err("too_large");
    }
    let text = std::str::from_utf8(content).map_err(|_| "broken")?;
    let text = text.trim_start_matches('\u{feff}');
    let is_json = name.to_ascii_lowercase().ends_with(".json");
    if text.trim().is_empty() || text.contains('\0') || (is_json && serde_json::from_str::<Value>(text).is_err()) {
        return Err("broken");
    }
    if holds_any(name, secrets) || holds_any(text, secrets) {
        return Err("holds_a_credential");
    }
    let lead = entry.instructions.as_deref().map(|lead| format!("{lead}\n\n")).unwrap_or_default();
    let instructions = format!("{lead}File: {}/{name}\n\n{text}", entry.folder.as_deref().unwrap_or_default());
    if length(&instructions) > MAX_INSTRUCTIONS {
        return Err("too_large");
    }
    let title = entry.title.clone().unwrap_or_else(|| title_of(name));
    clean(request(entry, event_id, &title, &instructions), secrets)
}

/// Waiting to be sent. Those held for a changed token are not: they wait for a person, not the service.
/// All of them, and of those the ones waiting for room at the service.
fn pending(state: &AppState, entry: &Entry) -> rusqlite::Result<(i64, i64)> {
    state.runs.with_transaction(|tx| {
        let count = tx.query_row(
            "SELECT COUNT(*), COUNT(NULLIF(waiting, 0)) FROM trigger_events
              WHERE state = 'detected' AND trigger_id = ?1 AND (token_hash IS NULL OR token_hash = ?2)",
            [&entry.id, &sha256_hex(entry.token.as_bytes())],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        Ok::<_, rusqlite::Error>((count, Vec::new()))
    })
}

/// Detected under a token the trigger no longer has, or an unknown one: waits for a person.
fn held(state: &AppState, entry: &Entry) -> rusqlite::Result<i64> {
    state.runs.with_transaction(|tx| {
        let count = tx.query_row(
            "SELECT COUNT(*) FROM trigger_events
              WHERE state = 'detected' AND trigger_id = ?1 AND token_hash <> ?2",
            [&entry.id, &sha256_hex(entry.token.as_bytes())],
            |r| r.get(0),
        )?;
        Ok::<_, rusqlite::Error>((count, Vec::new()))
    })
}

fn too_held(state: &AppState, entry: &Entry) -> rusqlite::Result<bool> {
    Ok(held(state, entry)? >= entry.max_held() as i64)
}

struct Cursor {
    size: i64,
    modified: i64,
    hash: String,
    stamp: Option<String>,
    /// The last event was turned down.
    refused: bool,
    /// The file was not there at the last listing.
    gone: bool,
    event_id: String,
    resend_token: Option<String>,
}

fn cursor(state: &AppState, trigger: &str, name: &str) -> rusqlite::Result<Option<Cursor>> {
    state.runs.with_transaction(|tx| {
        let found = tx
            .query_row(
                "SELECT c.size, c.modified, c.hash, c.stamp, c.refused,
                        EXISTS (SELECT 1 FROM trigger_gone g WHERE g.trigger_id = c.trigger_id AND g.name = c.name),
                        c.event_id, c.resend_token
                   FROM trigger_cursors c WHERE c.trigger_id = ?1 AND c.name = ?2",
                [trigger, name],
                |r| {
                    Ok(Cursor {
                        size: r.get(0)?, modified: r.get(1)?, hash: r.get(2)?, stamp: r.get(3)?, refused: r.get(4)?, gone: r.get(5)?,
                        event_id: r.get(6)?, resend_token: r.get(7)?,
                    })
                },
            )
            .optional()?;
        Ok::<_, rusqlite::Error>((found, Vec::new()))
    })
}

/// A file, or an interval, as it was looked at.
struct Seen<'a> {
    size: i64,
    modified: i64,
    hash: &'a str,
    stamp: Option<&'a str>,
}

/// Moves the cursor and records the event in one step, so that neither is there without the other.
fn record(state: &AppState, trigger: &str, name: &str, seen: Seen<'_>, detected: Option<&Detected>) -> rusqlite::Result<()> {
    let Seen { size, modified, hash, stamp } = seen;
    state.runs.with_transaction(|tx| {
        tx.execute(
            "INSERT INTO trigger_cursors (trigger_id, name, size, modified, hash, event_id, stamp) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT (trigger_id, name) DO UPDATE SET size = excluded.size, modified = excluded.modified,
               hash = excluded.hash, stamp = excluded.stamp,
               event_id = CASE excluded.event_id WHEN '' THEN event_id ELSE excluded.event_id END",
            params![trigger, name, size, modified, hash, detected.map_or("", |d| d.event_id.as_str()), stamp],
        )?;
        tx.execute("DELETE FROM trigger_gone WHERE trigger_id = ?1 AND name = ?2", [trigger, name])?;
        if let Some(detected) = detected {
            let at = now();
            let (body, kept, reason) = match &detected.request {
                Ok(body) => (Some(body.as_str()), "detected", None),
                Err(reason) => (None, "rejected", Some(*reason)),
            };
            tx.execute(
                "INSERT INTO trigger_events
                   (trigger_id, event_id, subject, body, state, reason, detected_at, updated_at, token_hash, maybe_sent, waiting)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?5 = 'detected' AND EXISTS (SELECT 1 FROM trigger_events w
                   WHERE w.state = 'detected' AND w.trigger_id = ?1 AND w.token_hash = ?8 AND w.waiting > 0))
                 ON CONFLICT (trigger_id, event_id) DO UPDATE SET body = excluded.body, state = excluded.state,
                   reason = excluded.reason, updated_at = excluded.updated_at, token_hash = excluded.token_hash,
                   task_id = NULL, attempts = 0, failures = 0, next_at = 0,
                   waiting = excluded.waiting
                 WHERE ?9",
                params![trigger, detected.event_id, detected.subject, body, kept, reason, at, detected.token_hash, detected.resend],
            )?;
            // From the event as stored: one with this id may have been there already. One sent again that
            // could not be made this time is still the one to send.
            tx.execute(
                "UPDATE trigger_cursors SET
                   resend_token = CASE WHEN ?4 THEN ?5 END,
                   refused = NOT ?6 AND EXISTS (SELECT 1 FROM trigger_events
                     WHERE trigger_id = ?1 AND event_id = ?3 AND state IN ('rejected', 'failed'))
                 WHERE trigger_id = ?1 AND name = ?2",
                params![
                    trigger,
                    name,
                    detected.event_id,
                    detected.resend && detected.request.is_err(),
                    detected.token_hash,
                    detected.resend
                ],
            )?;
        }
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

/// A file that is gone keeps its cursor, so that put back as it was (same modification time) it is
/// not asked again. Only so many are kept, and only so long.
fn mark_gone(tx: &Transaction<'_>, trigger: &str, present: &HashSet<String>, at: i64) -> rusqlite::Result<()> {
    let known: Vec<String> = tx
        .prepare("SELECT name FROM trigger_cursors WHERE trigger_id = ?1")?
        .query_map([trigger], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in known.iter().filter(|name| !present.contains(*name)) {
        tx.execute(
            "INSERT OR IGNORE INTO trigger_gone (trigger_id, name, gone_at) VALUES (?1, ?2, ?3)",
            params![trigger, name, at],
        )?;
    }
    // The oldest beyond the limits are forgotten altogether, but none that is there again and only
    // waits to be read.
    let dropped: Vec<String> = tx
        .prepare(
            "SELECT name FROM trigger_gone WHERE trigger_id = ?1
              AND (gone_at < ?2 OR rowid NOT IN
                (SELECT rowid FROM trigger_gone WHERE trigger_id = ?1 ORDER BY gone_at DESC, rowid DESC LIMIT ?3))",
        )?
        .query_map(params![trigger, at - KEPT_MS, MAX_GONE], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for name in dropped.iter().filter(|name| !present.contains(*name)) {
        tx.execute("DELETE FROM trigger_cursors WHERE trigger_id = ?1 AND name = ?2", [trigger, name])?;
        tx.execute("DELETE FROM trigger_gone WHERE trigger_id = ?1 AND name = ?2", [trigger, name])?;
    }
    Ok(())
}

fn forget(state: &AppState, trigger: &str, present: &HashSet<String>) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        mark_gone(tx, trigger, present, now())?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

fn scan_files(
    state: &AppState,
    entry: &Entry,
    secrets: &[String],
    stopped: bool,
    memory: &mut Memory,
) -> Result<(), &'static str> {
    const DATABASE: &str = "the database could not be used";
    const UNREADABLE: &str = "the folder could not be listed";
    let folder = entry.folder.as_deref().unwrap_or_default();
    let directory = watched(folder).ok_or("the folder is not a plain folder inside the vault")?;
    let mut names = Vec::new();
    for (count, found) in fs::read_dir(&directory).map_err(|_| UNREADABLE)?.enumerate() {
        if count >= MAX_ENTRIES {
            return Err(TOO_MANY);
        }
        // A name that is not UTF-8 cannot be told from another one, and is left alone.
        if let Ok(name) = found.map_err(|_| UNREADABLE)?.file_name().into_string() {
            names.push(name);
        }
    }
    names.sort();
    let hidden = hidden_names(state, &entry.id).map_err(|_| DATABASE)?;
    let kept_as = |name: &str| {
        let other = hidden_as(name);
        if hidden.contains(&other) { other } else { known_as(name, secrets) }
    };
    let present: HashSet<String> = names.iter().map(|name| kept_as(name)).collect();
    forget(state, &entry.id, &present).map_err(|_| DATABASE)?;
    memory.sightings.retain(|(trigger, name), _| trigger != &entry.id || present.contains(name));
    if Instant::now() >= *memory.recheck.entry(entry.id.clone()).or_insert_with(|| Instant::now() + recheck()) {
        state
            .runs
            .with_transaction(|tx| {
                tx.execute("UPDATE trigger_cursors SET stamp = NULL WHERE trigger_id = ?1", [&entry.id])?;
                Ok::<_, rusqlite::Error>(((), Vec::new()))
            })
            .map_err(|_| DATABASE)?;
        memory.recheck.insert(entry.id.clone(), Instant::now() + recheck());
    }

    let (all, waiting) = pending(state, entry).map_err(|_| DATABASE)?;
    // While the service has no room, what piles up is bounded by the trigger's own number.
    let mut room = match waiting {
        _ if stopped => 0,
        0 => MAX_PENDING - all,
        waiting => entry.max_waiting() as i64 - waiting,
    };
    let mut new = 0;
    for name in names {
        if is_temporary(&name) || name.contains('\u{fffd}') {
            continue;
        }
        let path = directory.join(&name);
        let Ok(metadata) = fs::symlink_metadata(&path) else { continue };
        if !metadata.is_file() || is_hidden(&metadata) {
            continue;
        }
        // Also one hard link only: another could bring a file from outside the folder.
        let Some(stamp) = database_path::safe_file_stamp(&path, &metadata) else { continue };
        let (size, modified) = (metadata.len() as i64, modified_of(&metadata));
        let known = kept_as(&name);
        let withheld = holds_any(&name, secrets);
        let seen = cursor(state, &entry.id, &known).map_err(|_| DATABASE)?;
        // Unchanged, and nothing to read again. Size and time can be the same over other content, so the
        // stamp is compared too, and one that was gone is read in any case.
        let unchanged = |c: &Cursor| !c.gone && c.size == size && c.modified == modified && c.stamp.as_deref() == Some(&stamp);
        if seen.as_ref().is_some_and(unchanged) {
            continue;
        }
        // At the limits no event is added, but what needs none is still taken note of.
        let full = new >= MAX_NEW_PER_SCAN || room <= 0;
        if full && seen.is_none() {
            continue;
        }
        let key = (entry.id.clone(), known.clone());
        let sighting = memory
            .sightings
            .entry(key.clone())
            .and_modify(|s| {
                if s.size != size || s.modified != modified || s.stamp != stamp {
                    *s = Sighting { size, modified, stamp: stamp.clone(), since: Instant::now() };
                }
            })
            .or_insert_with(|| Sighting { size, modified, stamp: stamp.clone(), since: Instant::now() });
        if sighting.since.elapsed() < entry.settle() {
            continue;
        }
        let too_large = size as u64 > entry.max_bytes();
        let content = if too_large {
            Vec::new()
        } else {
            match read_settled(&path, size, modified, entry.max_bytes()) {
                Some(content) => content,
                None => continue,
            }
        };
        let hash = if too_large { format!("too-large:{size}") } else { sha256_hex(&content) };
        // Saved again with the same content is no event, unless the last one was turned down: then
        // saving it again is how a person asks once more. A file that was gone is the same one only
        // with the same content and time: written anew, it is new, whatever it holds. Read again with
        // the same content and time, it was not saved.
        // With the same content as an event that may have reached the service, it is that event once more.
        let again = seen.as_ref().filter(|c| c.hash == hash).and_then(|c| Some((&c.event_id, c.resend_token.as_ref()?)));
        let same = seen.as_ref().is_some_and(|c| {
            c.hash == hash && (c.modified == modified || (!c.gone && !c.refused && c.resend_token.is_none()))
        });
        let resend = again.is_some();
        let (event_id, token_hash) = match again {
            Some((event_id, token_hash)) => (event_id.clone(), token_hash.clone()),
            None => (
                sha256_hex(format!("file\0{folder}\0{name}\0{hash}\0{modified}").as_bytes()),
                sha256_hex(entry.token.as_bytes()),
            ),
        };
        if !same && full {
            continue;
        }
        let detected = (!same).then(|| Detected {
            request: if withheld {
                Err("holds_a_credential")
            } else if too_large {
                Err("too_large")
            } else {
                file_request(entry, secrets, &name, &content, &event_id)
            },
            subject: if known != name {
                format!("{folder}/(name withheld {})", &event_id[..8])
            } else {
                format!("{folder}/{name}")
            },
            event_id,
            token_hash,
            resend,
        });
        let looked = Seen { size, modified, hash: &hash, stamp: Some(&stamp) };
        record(state, &entry.id, &known, looked, detected.as_ref()).map_err(|_| DATABASE)?;
        memory.sightings.remove(&key);
        if detected.is_some() {
            new += 1;
            room -= 1;
        }
    }
    Ok(())
}

/// One event for each slot of the interval that has begun since the last one looked at. Slots missed
/// while Core was down are one, and none is added while one still waits for the service.
fn tick_interval(state: &AppState, entry: &Entry, secrets: &[String], stopped: bool) -> rusqlite::Result<()> {
    let interval = entry.interval() as i64;
    let slot = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64) / interval;
    let last = cursor(state, &entry.id, "")?
        .filter(|c| c.size == interval)
        .and_then(|c| c.hash.parse::<i64>().ok());
    // The first look only starts the count: setting a trigger up registers nothing.
    let hash = slot.to_string();
    let looked = Seen { size: interval, modified: 0, hash: &hash, stamp: None };
    let Some(last) = last else { return record(state, &entry.id, "", looked, None) };
    // Stopped, the count stays where it is: the slots missed are one event once it goes on.
    if slot <= last || stopped {
        return Ok(());
    }
    let detected = (pending(state, entry)?.0 == 0).then(|| {
        // Named by the trigger too: triggers that share a token share the service's keys.
        let event_id = format!("interval-{}-{interval}-{slot}", entry.id);
        let (title, instructions) =
            (entry.title.as_deref().unwrap_or_default(), entry.instructions.as_deref().unwrap_or_default());
        Detected {
            request: clean(request(entry, &event_id, title, instructions), secrets),
            token_hash: sha256_hex(entry.token.as_bytes()),
            event_id,
            resend: false,
            subject: format!("every {interval} s"),
        }
    });
    record(state, &entry.id, "", looked, detected.as_ref())
}

enum Answer {
    Registered(String),
    Refused(String),
    /// Turned down for want of room: the same request is taken later.
    Full(String, Option<u64>),
    /// Nothing reached the service.
    NotSent,
    Unusable(String),
}

fn answer(result: Result<Answered, Failure>) -> Answer {
    let (status, body, wait) = match result {
        Err(Failure::NotSent) => return Answer::NotSent,
        Err(Failure::Unknown) => return Answer::Unusable("no_answer".to_owned()),
        Ok((status, body, wait)) => (status, body.unwrap_or(Value::Null), wait),
    };
    if status == 200 {
        return match body["taskId"].as_str().filter(|id| !id.is_empty() && id.len() <= 200) {
            Some(task) => Answer::Registered(task.to_owned()),
            None => Answer::Unusable("no_task_id".to_owned()),
        };
    }
    // Only a code of the service's own shape is kept: a message could repeat what was sent.
    let code = body["error"]["code"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .filter(|code| code.len() <= 64 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    let reason = code.map_or_else(|| format!("http_{status}"), |code| format!("http_{status}:{code}"));
    match status {
        // A service that does not say is one from before it did, and its 429 was for want of room too.
        429 if body["retryable"] != json!(false) => Answer::Full(reason, wait.max(body["retryAfterSeconds"].as_u64())),
        400 | 401 | 403 | 409 | 413 | 415 | 422 | 429 => Answer::Refused(reason),
        _ => Answer::Unusable(reason),
    }
}

/// Sends what is due, each event on its own backoff, the longest due first. It stops early only when
/// nothing answered at all, which would likely be the same for the next one; that one is tried on the
/// next pass, so one event that is never answered holds up none of the others.
fn send(state: &AppState) -> rusqlite::Result<()> {
    for _ in 0..MAX_NEW_PER_SCAN {
        if *state.shutdown.borrow() {
            break;
        }
        // Read again before every request: while the one before waited for its answer, a token, a
        // credential to look for, or whether a trigger is set up at all may have changed.
        let config = read_config(&state.triggers_file);
        if config.entries.is_empty() {
            break;
        }
        // The events of a trigger that is no longer set up wait. So do those detected under another
        // token: the service tells senders apart by it, and would make a second Task of what it may
        // have taken.
        let tokens: serde_json::Map<String, Value> =
            config.entries.iter().map(|entry| (entry.id.clone(), json!(sha256_hex(entry.token.as_bytes())))).collect();
        let tokens = Value::Object(tokens).to_string();
        state.runs.with_transaction(|tx| {
            // Stored by an earlier build and never answered: from now on it has this sender.
            tx.execute(
                "UPDATE trigger_events SET token_hash = (SELECT j.value FROM json_each(?1) j WHERE j.key = trigger_id)
                  WHERE state = 'detected' AND token_hash IS NULL
                    AND EXISTS (SELECT 1 FROM json_each(?1) j WHERE j.key = trigger_id)",
                [&tokens],
            )?;
            tx.execute(
                "UPDATE trigger_events SET reason = 'token_changed' WHERE state = 'detected' AND reason IS NOT 'token_changed'
                   AND token_hash <> ?2
                   AND EXISTS (SELECT 1 FROM json_each(?1) j WHERE j.key = trigger_id AND j.value <> token_hash)",
                [tokens.as_str(), UNKNOWN_SENDER],
            )?;
            tx.execute(
                "UPDATE trigger_events SET reason = NULL WHERE state = 'detected' AND reason = 'token_changed'
                   AND EXISTS (SELECT 1 FROM json_each(?1) j WHERE j.key = trigger_id AND j.value = token_hash)",
                [&tokens],
            )?;
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        })?;
        // Without a Task service set up, events wait.
        let Some(service) = state.task_service.config() else { break };
        let address = service.address;
        let mut secrets = config.tokens.clone();
        secrets.extend([service.tool_token, service.core_token, state.token.clone()]);
        let _sending = Sending;
        let due = state.runs.with_transaction(|tx| {
            let found = tx
                .query_row(
                    // Of a trigger the service had no room for, the first of those that wait is tried, and no other
                    // new request. One the service may have the Task of is asked on its own schedule all the same: a
                    // full service still answers what it knows.
                    "SELECT trigger_id, event_id, body, attempts, failures, subject, maybe_sent, waiting, token_hash,
                            capacity_wait
                       FROM trigger_events e
                      WHERE state = 'detected' AND next_at <= ?1 AND not_before <= ?1
                        AND EXISTS (SELECT 1 FROM json_each(?2) j WHERE j.key = trigger_id AND j.value = token_hash)
                        AND (maybe_sent OR NOT EXISTS (SELECT 1 FROM trigger_events w WHERE w.state = 'detected'
                              AND w.waiting > 0 AND w.trigger_id = e.trigger_id
                              AND w.token_hash = e.token_hash AND (e.waiting = 0 OR w.rowid < e.rowid)))
                      ORDER BY next_at, rowid LIMIT 1",
                    params![now(), tokens],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, i64>(3)?,
                            r.get::<_, i64>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, bool>(6)?,
                            r.get::<_, i64>(7)?,
                            r.get::<_, String>(8)?,
                            r.get::<_, i64>(9)?,
                        ))
                    },
                )
                .optional()?;
            *sending() = found.as_ref().map(|due| (due.0.clone(), due.1.clone()));
            Ok::<_, rusqlite::Error>((found, Vec::new()))
        })?;
        let Some((trigger, event_id, body, attempts, failures, subject, maybe_before, waiting, token_hash, capacity_wait)) = due
        else {
            break;
        };
        let Some(entry) = config.entries.iter().find(|entry| entry.id == trigger) else { break };
        // Looked through again: what is a credential may have changed since the request was stored.
        if carries(&body, &secrets) {
            let subject = if holds_any(&subject, &secrets) { "(withheld)".to_owned() } else { subject };
            state.runs.with_transaction(|tx| {
                tx.execute(
                    "UPDATE trigger_events SET state = 'rejected', reason = 'holds_a_credential', body = NULL,
                       subject = ?3, updated_at = ?4 WHERE trigger_id = ?1 AND event_id = ?2",
                    params![trigger, event_id, subject, now()],
                )?;
                refused(tx, &trigger, &event_id)?;
                Ok::<_, rusqlite::Error>(((), Vec::new()))
            })?;
            continue;
        }
        let attempts = attempts + 1;
        // Written down before it goes: stopped before the answer is, Core still knows it may have arrived.
        state.runs.with_transaction(|tx| {
            tx.execute(
                "UPDATE trigger_events SET maybe_sent = 1 WHERE trigger_id = ?1 AND event_id = ?2",
                [&trigger, &event_id],
            )?;
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        })?;
        let result = task_service::exchange_with_wait(address, "POST", "/trigger/tasks", &entry.token, &body, CALL_TIMEOUT);
        let silent = result.is_err();
        let delay = (1i64 << attempts.min(20)).min(MAX_BACKOFF_SECONDS);
        let mut next_at = now() + delay * 1000;
        let answer = answer(result);
        // Nothing sent, or turned down, says nothing about an earlier try. A conflict is of a Task there is.
        let maybe_sent = match &answer {
            Answer::NotSent => maybe_before,
            Answer::Refused(reason) => maybe_before || reason.starts_with("http_409"),
            Answer::Full(..) => maybe_before,
            Answer::Registered(_) | Answer::Unusable(_) => true,
        };
        // How often the service has had no room for this one: kept while it cannot be asked.
        let mut still_waiting = 0;
        let mut not_before = 0;
        // Only an answer that decides lets the others of the trigger be tried again: taken, or turned down
        // for another reason than room, to a new request or to the one tried for the waiting ones. What is
        // said to another one the service may already have says nothing about room.
        let release = (waiting > 0 || !maybe_before) && matches!(answer, Answer::Registered(_) | Answer::Refused(_));
        // Not reached, no answer, or one that decides nothing, to the one tried: there is no more room than before.
        let undecided = waiting > 0 && matches!(answer, Answer::Unusable(_) | Answer::NotSent);
        let mut asked = match capacity_wait {
            0 => DEFAULT_RETRY_AFTER.min(entry.max_retry_seconds()) as i64,
            seconds => seconds,
        };
        if undecided {
            next_at = now() + delay.max(asked) * 1000;
        }
        let (kept, reason, task, failures) = match answer {
            Answer::Full(reason, said) => {
                let said = said.map(|seconds| seconds.min(86_400) as i64);
                let base = said.unwrap_or(DEFAULT_RETRY_AFTER as i64).max(1);
                let longest = entry.max_retry_seconds() as i64;
                let wait = (base << waiting.min(20)).min(longest).max(said.unwrap_or(0));
                next_at = now() + wait * 1000;
                asked = wait;
                not_before = said.map_or(0, |seconds| now() + seconds * 1000);
                still_waiting = waiting + 1;
                ("detected", Some(reason), None, failures)
            }
            Answer::Registered(task) => ("registered", None, Some(task), failures),
            Answer::Refused(reason) => ("rejected", Some(reason), None, failures),
            Answer::NotSent => {
                still_waiting = waiting;
                ("detected", Some("unreachable".to_owned()), None, failures)
            }
            Answer::Unusable(reason) if failures + 1 >= MAX_FAILURES => ("failed", Some(reason), None, failures + 1),
            Answer::Unusable(reason) => {
                still_waiting = waiting;
                ("detected", Some(reason), None, failures + 1)
            }
        };
        state.runs.with_transaction(|tx| {
            tx.execute(
                "UPDATE trigger_events SET state = ?3, reason = ?4, task_id = ?5, attempts = ?6, failures = ?7,
                   next_at = ?8, updated_at = ?9, body = CASE ?3 WHEN 'detected' THEN body END, maybe_sent = ?10,
                   waiting = ?11, not_before = MAX(not_before, ?12), capacity_wait = ?13
                 WHERE trigger_id = ?1 AND event_id = ?2 AND (state = 'detected' OR ?3 = 'registered')",
                params![
                    trigger, event_id, kept, reason, task, attempts, failures, next_at, now(), maybe_sent, still_waiting,
                    not_before, if still_waiting > 0 { asked } else { 0 }
                ],
            )?;
            if still_waiting > waiting {
                // The other new requests of the trigger would be told the same: they wait for one to get
                // through. Those that waited already keep their time.
                tx.execute(
                    "UPDATE trigger_events SET waiting = 1, next_at = ?4, reason = 'capacity'
                      WHERE state = 'detected' AND trigger_id = ?1 AND token_hash = ?2 AND event_id <> ?3
                        AND waiting = 0 AND NOT maybe_sent",
                    params![trigger, token_hash, event_id, next_at],
                )?;
            } else if release {
                tx.execute(
                    "UPDATE trigger_events SET waiting = 0, next_at = 0, reason = NULL, capacity_wait = 0
                      WHERE state = 'detected' AND trigger_id = ?1 AND token_hash = ?2 AND event_id <> ?3 AND waiting > 0",
                    params![trigger, token_hash, event_id],
                )?;
            }
            if still_waiting > waiting || undecided {
                // The next of those that wait keeps to the same interval, also if this one is given up.
                tx.execute(
                    "UPDATE trigger_events SET capacity_wait = MAX(capacity_wait, ?4),
                       next_at = CASE WHEN ?5 THEN MAX(next_at, ?6) ELSE next_at END
                      WHERE state = 'detected' AND trigger_id = ?1 AND token_hash = ?2 AND event_id <> ?3
                        AND waiting > 0 AND NOT maybe_sent",
                    params![trigger, token_hash, event_id, asked, undecided, next_at],
                )?;
            }
            if matches!(kept, "rejected" | "failed") {
                refused(tx, &trigger, &event_id)?;
            } else if kept == "registered" {
                tx.execute(
                    "UPDATE trigger_cursors SET refused = 0, resend_token = NULL WHERE trigger_id = ?1 AND event_id = ?2",
                    [&trigger, &event_id],
                )?;
            }
            Ok::<_, rusqlite::Error>(((), Vec::new()))
        })?;
        if silent {
            break;
        }
    }
    Ok(())
}

/// Keeps on the cursor that its last event was turned down or given up: saving the file again asks anew,
/// unless the service may have the Task, and then it sends that event again.
fn refused(tx: &Transaction<'_>, trigger: &str, event_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE trigger_cursors SET (refused, resend_token) =
           (SELECT NOT e.maybe_sent, CASE WHEN e.maybe_sent THEN COALESCE(e.token_hash, '') END
              FROM trigger_events e WHERE e.trigger_id = ?1 AND e.event_id = ?2)
          WHERE trigger_id = ?1 AND event_id = ?2
            AND EXISTS (SELECT 1 FROM trigger_events e WHERE e.trigger_id = ?1 AND e.event_id = ?2)",
        [trigger, event_id],
    )?;
    Ok(())
}

fn prune(state: &AppState) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        tx.execute("DELETE FROM trigger_events WHERE state != 'detected' AND updated_at < ?1", [now() - KEPT_MS])?;
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

/// Rewrites the names already stored that hold a credential, which they did not when stored: cursors and
/// the gone files to what `known_as` gives them, so that they are still found, and subjects to nothing.
fn withhold(state: &AppState, secrets: &[String]) -> rusqlite::Result<()> {
    state.runs.with_transaction(|tx| {
        for table in ["trigger_cursors", "trigger_gone"] {
            let named: Vec<(String, String)> = tx
                .prepare(&format!("SELECT trigger_id, name FROM {table} WHERE name NOT LIKE '/withheld/%'"))?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (trigger, name) in named.iter().filter(|(_, name)| holds_any(name, secrets)) {
                tx.execute(
                    &format!("UPDATE OR REPLACE {table} SET name = ?3 WHERE trigger_id = ?1 AND name = ?2"),
                    [trigger, name, &known_as(name, secrets)],
                )?;
            }
        }
        let subjects: Vec<(i64, String)> = tx
            .prepare("SELECT rowid, subject FROM trigger_events")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (row, _) in subjects.iter().filter(|(_, subject)| holds_any(subject, secrets)) {
            tx.execute("UPDATE trigger_events SET subject = '(withheld)' WHERE rowid = ?1", [row])?;
        }
        Ok::<_, rusqlite::Error>(((), Vec::new()))
    })
}

fn pass(state: &AppState, memory: &mut Memory) {
    let config = read_config(&state.triggers_file);
    let mut problems = config.problems.clone();
    // Once for each set of what is looked for: names stored before it do not hold it.
    let mut known = config.tokens.clone();
    if let Some(service) = state.task_service.config() {
        known.extend([service.tool_token, service.core_token]);
    }
    known.push(state.token.clone());
    known.sort();
    let fingerprint = sha256_hex(known.join("\0").as_bytes());
    if memory.withheld.as_ref() != Some(&fingerprint) {
        match withhold(state, &known) {
            Ok(()) => memory.withheld = Some(fingerprint),
            Err(_) => problems.push((String::new(), "the database could not be used")),
        }
    }
    if config.entries.is_empty() {
        memory.next_scan.clear();
        memory.sightings.clear();
    } else {
        // What a file must not carry into a Task, in its text or its name.
        let mut secrets = config.tokens.clone();
        // While `task-service.json` cannot be read, its tokens cannot be looked for: no file is read.
        let service = state.task_service.config();
        let readable = service.is_some();
        if let Some(service) = service {
            secrets.extend([service.tool_token, service.core_token]);
        }
        secrets.push(state.token.clone());
        for entry in &config.entries {
            if entry.kind == Kind::Files && !readable {
                problems.push((entry.id.clone(), "task-service.json cannot be read; files wait"));
                continue;
            }
            let Ok(stopped) = too_held(state, entry) else {
                problems.push((entry.id.clone(), "the database could not be used"));
                continue;
            };
            if stopped {
                problems.push((entry.id.clone(), TOO_HELD));
            }
            let Ok((_, waiting)) = pending(state, entry) else {
                problems.push((entry.id.clone(), "the database could not be used"));
                continue;
            };
            if waiting >= entry.max_waiting() as i64 {
                problems.push((entry.id.clone(), TOO_WAITING));
            }
            if memory.next_scan.get(&entry.id).is_some_and(|at| Instant::now() < *at) {
                continue;
            }
            let looked = match entry.kind {
                Kind::Files => scan_files(state, entry, &secrets, stopped, memory),
                Kind::Interval => {
                    tick_interval(state, entry, &secrets, stopped).map_err(|_| "the database could not be used")
                }
            };
            // Also after a failure, so that a folder that cannot be read is not listed every second.
            // An interval is looked at every pass: the slot says whether it is time.
            if entry.kind == Kind::Files {
                memory.next_scan.insert(entry.id.clone(), Instant::now() + Duration::from_secs(entry.interval()));
            }
            if let Err(problem) = looked {
                problems.push((entry.id.clone(), problem));
            }
        }
    }
    for found in problems {
        if memory.problems.insert(found.clone()) {
            eprintln!("Trigger {}: {}.", found.0, found.1);
        }
    }
}

/// Looking and sending are apart: a service that is slow to answer does not delay detection.
pub(crate) async fn run_worker(state: Arc<AppState>) {
    tokio::join!(keep_looking(state.clone()), keep_sending(state));
}

/// One tick, or `false` once Core is stopping.
async fn tick(stopping: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        biased;
        _ = stopping.wait_for(|stopping| *stopping) => false,
        () = tokio::time::sleep(TICK) => true,
    }
}

async fn keep_looking(state: Arc<AppState>) {
    let mut stopping = state.shutdown.subscribe();
    let mut memory = Memory::default();
    let mut pruned: Option<Instant> = None;
    while tick(&mut stopping).await {
        let worker = state.clone();
        let prune_now = pruned.is_none_or(|at| at.elapsed() > Duration::from_secs(3_600));
        if prune_now {
            pruned = Some(Instant::now());
        }
        let done = tokio::task::spawn_blocking(move || {
            if prune_now && prune(&worker).is_err() {
                eprintln!("Could not prune the trigger events.");
            }
            pass(&worker, &mut memory);
            memory
        })
        .await;
        memory = match done {
            Ok(memory) => memory,
            Err(_) => {
                eprintln!("A trigger pass failed.");
                Memory::default()
            }
        };
    }
}

async fn keep_sending(state: Arc<AppState>) {
    let mut stopping = state.shutdown.subscribe();
    while tick(&mut stopping).await {
        let worker = state.clone();
        if !matches!(tokio::task::spawn_blocking(move || send(&worker)).await, Ok(Ok(()))) {
            eprintln!("Could not send the trigger events.");
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/triggers", get(list)).route("/triggers/discard", post(discard))
}

/// What is held, over all events however old: the list of the newest does not show them all.
#[derive(Default)]
struct Held {
    total: i64,
    by_reason: BTreeMap<&'static str, i64>,
    by_trigger: BTreeMap<String, i64>,
    /// Held because of the token, which is what `maxHeld` counts.
    of_token: HashMap<String, i64>,
    oldest: Option<i64>,
}

fn held_summary(tx: &Transaction<'_>, config: &Config) -> rusqlite::Result<Held> {
    let mut held = Held::default();
    let groups: Vec<(String, Option<String>, i64, i64)> = tx
        .prepare(
            "SELECT trigger_id, token_hash, COUNT(*), MIN(detected_at) FROM trigger_events
              WHERE state = 'detected' GROUP BY trigger_id, token_hash",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (trigger, hash, count, oldest) in groups {
        let current = config.entries.iter().find(|entry| entry.id == trigger).map(|e| sha256_hex(e.token.as_bytes()));
        let reason = match (hash.as_deref(), current) {
            (Some(UNKNOWN_SENDER), current) => {
                if current.is_some() {
                    *held.of_token.entry(trigger.clone()).or_default() += count;
                }
                "sender_unknown"
            }
            (_, None) => "not_set_up",
            (Some(hash), Some(current)) if hash != current => {
                *held.of_token.entry(trigger.clone()).or_default() += count;
                "token_changed"
            }
            _ => continue,
        };
        held.total += count;
        *held.by_reason.entry(reason).or_default() += count;
        *held.by_trigger.entry(trigger).or_default() += count;
        held.oldest = Some(held.oldest.map_or(oldest, |at| at.min(oldest)));
    }
    Ok(held)
}

/// Every string of an answer that holds a credential, and every subject while what would be one cannot
/// be told.
fn redact(value: &mut Value, secrets: &[String], blind: bool) {
    match value {
        Value::String(text) if holds_any(text, secrets) => *text = "(withheld)".to_owned(),
        Value::Array(values) => values.iter_mut().for_each(|value| redact(value, secrets, blind)),
        Value::Object(fields) => {
            for (name, value) in fields.iter_mut() {
                if blind && name == "subject" {
                    *value = json!("(withheld: credentials cannot be checked)");
                } else {
                    redact(value, secrets, blind);
                }
            }
        }
        _ => {}
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Discard {
    trigger_id: String,
    /// Only says what would be given up.
    #[serde(default)]
    dry_run: bool,
    /// Gives up nothing unless exactly this many would be.
    #[serde(default)]
    expected_count: Option<usize>,
    /// Also those the service may have made a Task of.
    #[serde(default)]
    accept_unknown_result: bool,
    /// Also those that wait for room at the service, which are not held.
    #[serde(default)]
    waiting_capacity: bool,
}

/// A person gives up the held events of one trigger. They stay listed, as `rejected` (`discarded`), with
/// no text, and are not sent. Nothing else does this. One whose request is on its way is left: what the
/// service answers is what became of it.
async fn discard(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Discard>,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let reading = state.clone();
    let config = tokio::task::spawn_blocking(move || read_config(&reading.triggers_file))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let current = config.entries.iter().find(|e| e.id == body.trigger_id).map(|e| sha256_hex(e.token.as_bytes()));
    // Of a trigger that is set aside, or of a file that cannot be read or is not there, what waits cannot
    // be told from what is held. A problem under `#` is of an entry whose id cannot be told either.
    let unclear = |id: &str| id.is_empty() || id.starts_with('#') || id == body.trigger_id;
    if current.is_none() && (config.missing || config.problems.iter().any(|(id, _)| unclear(id))) {
        return Err(StatusCode::CONFLICT);
    }
    let tokens = config.tokens;
    let answer = database_call(move || {
        state.runs.with_transaction(|tx| {
            let mut events: Vec<(String, bool)> = tx
                .prepare(
                    "SELECT event_id, maybe_sent FROM trigger_events WHERE state = 'detected' AND trigger_id = ?1
                      AND (?2 IS NULL OR token_hash <> ?2 OR (?3 AND waiting > 0)) ORDER BY rowid",
                )?
                .query_map(params![body.trigger_id, current, body.waiting_capacity], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let held = events.len();
            if let Some((trigger, event_id)) = sending().as_ref()
                && *trigger == body.trigger_id
            {
                events.retain(|(held, _)| held != event_id);
            }
            let in_flight = held - events.len();
            let unknown: Vec<&String> = events.iter().filter(|(_, unknown)| *unknown).map(|(id, _)| id).collect();
            let unknown = json!({ "count": unknown.len(), "eventIds": unknown });
            let ids: Vec<&String> = events.iter().map(|(id, _)| id).collect();
            if body.dry_run {
                let answer = json!({
                    "dryRun": true, "count": ids.len(), "eventIds": ids, "resultUnknown": unknown,
                    "sending": in_flight, "checkedAt": now(),
                });
                return Ok::<_, rusqlite::Error>(((StatusCode::OK, answer), Vec::new()));
            }
            if body.expected_count.is_some_and(|count| count != events.len()) {
                return Ok(((StatusCode::CONFLICT, json!({ "reason": "count_mismatch" })), Vec::new()));
            }
            // All or none: nothing is given up while one of them needs a person to say so.
            if !body.accept_unknown_result && events.iter().any(|(_, unknown)| *unknown) {
                let answer = json!({ "reason": "result_unknown", "resultUnknown": unknown });
                return Ok(((StatusCode::CONFLICT, answer), Vec::new()));
            }
            for (event_id, unknown) in &events {
                let reason = if *unknown { "discarded_unknown" } else { "discarded" };
                tx.execute(
                    "UPDATE trigger_events SET state = 'rejected', reason = ?4, body = NULL, updated_at = ?3
                      WHERE trigger_id = ?1 AND event_id = ?2",
                    params![body.trigger_id, event_id, now(), reason],
                )?;
                refused(tx, &body.trigger_id, event_id)?;
            }
            Ok(((StatusCode::OK, json!({ "discarded": events.len(), "sending": in_flight })), Vec::new()))
        })
    })
    .await?;
    let (status, mut answer) = answer;
    redact(&mut answer, &tokens, false);
    Ok((status, Json(answer)))
}

/// The counts by trigger, with an id that holds a credential named by its place instead: none is lost.
fn by_shown_id(counts: BTreeMap<String, i64>, secrets: &[String]) -> BTreeMap<String, i64> {
    let mut hidden = 0;
    counts
        .into_iter()
        .map(|(id, count)| {
            if holds_any(&id, secrets) {
                hidden += 1;
                (format!("(withheld {hidden})"), count)
            } else {
                (id, count)
            }
        })
        .collect()
}

/// The triggers as they stand, each with what is wrong with it.
fn set_up(config: &Config, held: &Held, waiting: &Waiting) -> Vec<Value> {
    config
        .entries
        .iter()
        .map(|entry| {
            let problem = (entry.kind == Kind::Files)
                .then(|| match watched(entry.folder.as_deref().unwrap_or_default()) {
                    None => Some("the folder is not a plain folder inside the vault"),
                    Some(directory) => fs::read_dir(directory)
                        .is_ok_and(|entries| entries.take(MAX_ENTRIES + 1).count() > MAX_ENTRIES)
                        .then_some(TOO_MANY),
                })
                .flatten()
                .or_else(|| {
                    (held.of_token.get(&entry.id).copied().unwrap_or(0) >= entry.max_held() as i64).then_some(TOO_HELD)
                })
                .or_else(|| {
                    (waiting.by_trigger.get(&entry.id).copied().unwrap_or(0) >= entry.max_waiting() as i64)
                        .then_some(TOO_WAITING)
                });
            json!({ "id": entry.id, "kind": entry.kind.name(), "problem": problem })
        })
        .chain(config.problems.iter().map(|(id, problem)| json!({ "id": id, "problem": problem })))
        .collect()
}

/// What waits for room at the service: of the triggers set up, under the token they have.
#[derive(Default)]
struct Waiting {
    total: i64,
    by_trigger: BTreeMap<String, i64>,
    oldest: Option<i64>,
    next_retry: Option<i64>,
}

fn waiting_summary(tx: &Transaction<'_>, config: &Config) -> rusqlite::Result<Waiting> {
    let mut waiting = Waiting::default();
    for entry in &config.entries {
        let of = [&entry.id, &sha256_hex(entry.token.as_bytes())];
        // The next try: of the first that waits, or of one the service may already have.
        let (count, oldest, next): (i64, Option<i64>, Option<i64>) = tx.query_row(
            "SELECT COUNT(*), MIN(detected_at), MIN(CASE WHEN maybe_sent OR rowid =
                   (SELECT MIN(rowid) FROM trigger_events w WHERE w.state = 'detected' AND w.waiting > 0
                      AND w.trigger_id = ?1 AND w.token_hash = ?2)
                 THEN MAX(next_at, not_before) END)
               FROM trigger_events WHERE state = 'detected' AND waiting > 0 AND trigger_id = ?1 AND token_hash = ?2",
            of,
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let (Some(oldest), Some(next)) = (oldest, next) else { continue };
        waiting.total += count;
        waiting.by_trigger.insert(entry.id.clone(), count);
        waiting.oldest = Some(waiting.oldest.map_or(oldest, |at| at.min(oldest)));
        waiting.next_retry = Some(waiting.next_retry.map_or(next, |at| at.min(next)));
    }
    Ok(waiting)
}

/// What is set up, and what became of what was detected. No token, no content.
async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Value>, StatusCode> {
    database_call(move || {
        let config = read_config(&state.triggers_file);
        let service = state.task_service.config();
        // Without either file, what would be a credential is not known.
        let blind = service.is_none() || config.tokens.is_empty();
        let mut secrets = config.tokens.clone();
        if let Some(service) = service {
            secrets.extend([service.tool_token, service.core_token]);
        }
        secrets.push(state.token.clone());
        let tokens: serde_json::Map<String, Value> =
            config.entries.iter().map(|entry| (entry.id.clone(), json!(sha256_hex(entry.token.as_bytes())))).collect();
        let tokens = Value::Object(tokens).to_string();
        let (events, mut held, mut waiting) = state.runs.with_transaction(|tx| {
            let events = tx
                .prepare(
                    "SELECT trigger_id, event_id, subject,
                       CASE WHEN state = 'detected' AND waiting > 0 AND EXISTS (SELECT 1 FROM json_each(?1) j
                         WHERE j.key = trigger_id AND j.value = token_hash) THEN 'waiting_capacity' ELSE state END,
                       reason, task_id, attempts, detected_at, updated_at
                       FROM trigger_events ORDER BY rowid DESC LIMIT 200",
                )?
                .query_map([&tokens], |r| {
                    Ok(json!({
                        "triggerId": r.get::<_, String>(0)?,
                        "eventId": r.get::<_, String>(1)?,
                        "subject": r.get::<_, String>(2)?,
                        "state": r.get::<_, String>(3)?,
                        "reason": r.get::<_, Option<String>>(4)?,
                        "taskId": r.get::<_, Option<String>>(5)?,
                        "attempts": r.get::<_, i64>(6)?,
                        "detectedAt": r.get::<_, i64>(7)?,
                        "updatedAt": r.get::<_, i64>(8)?,
                    }))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, rusqlite::Error>(((events, held_summary(tx, &config)?, waiting_summary(tx, &config)?), Vec::new()))
        })?;
        let triggers = set_up(&config, &held, &waiting);
        let mut answer = json!({
            "triggers": triggers,
            "held": {
                "total": held.total,
                "byReason": held.by_reason,
                "byTrigger": by_shown_id(std::mem::take(&mut held.by_trigger), &secrets),
                "oldestDetectedAt": held.oldest,
            },
            "waitingCapacity": {
                "total": waiting.total,
                "byTrigger": by_shown_id(std::mem::take(&mut waiting.by_trigger), &secrets),
                "oldestDetectedAt": waiting.oldest,
                "nextRetryAt": waiting.next_retry,
            },
            "events": events,
        });
        redact(&mut answer, &secrets, blind);
        Ok(answer)
    })
    .await
    .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn what_is_remembered_of_gone_files_is_bounded_in_number_and_age() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        initialize(&tx).unwrap();
        let add = |trigger: &str, name: &str| {
            tx.execute(
                "INSERT INTO trigger_cursors (trigger_id, name, size, modified, hash, event_id) VALUES (?1, ?2, 1, 1, 'h', 'e')",
                [trigger, name],
            )
            .unwrap();
        };
        let names = |trigger: &str| -> i64 {
            tx.query_row("SELECT COUNT(*) FROM trigger_cursors WHERE trigger_id = ?1", [trigger], |r| r.get(0)).unwrap()
        };
        let kept = |name: &str| -> bool {
            tx.query_row("SELECT EXISTS (SELECT 1 FROM trigger_cursors WHERE name = ?1)", [name], |r| r.get(0)).unwrap()
        };
        let none = HashSet::new();
        add("a", "oldest");
        add("b", "other");
        mark_gone(&tx, "a", &none, 1_000).unwrap();
        mark_gone(&tx, "b", &none, 1_000).unwrap();
        for n in 0..MAX_GONE {
            add("a", &format!("f{n}"));
        }
        mark_gone(&tx, "a", &none, 2_000).unwrap();
        assert_eq!(names("a"), MAX_GONE);
        assert!(!kept("oldest") && kept("other"));
        // A file that is there is never marked, however old its cursor.
        add("b", "here");
        mark_gone(&tx, "b", &HashSet::from(["here".to_owned()]), 1_001 + KEPT_MS).unwrap();
        assert!(kept("here") && !kept("other"));
        // Nor is one that is there again and not yet read, however long it was gone.
        add("c", "back");
        mark_gone(&tx, "c", &none, 1_000).unwrap();
        mark_gone(&tx, "c", &HashSet::from(["back".to_owned()]), 1_001 + KEPT_MS).unwrap();
        assert!(kept("back"));
        assert_eq!(names("b"), 1);
        let marks: i64 = tx.query_row("SELECT COUNT(*) FROM trigger_gone WHERE trigger_id = 'b'", [], |r| r.get(0)).unwrap();
        assert_eq!(marks, 0);
    }

    /// Rows stored by the build before the added columns keep what they said.
    #[test]
    fn what_an_earlier_build_stored_is_brought_up_to_date() {
        let mut db = Connection::open_in_memory().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute_batch(
            "CREATE TABLE trigger_cursors (trigger_id TEXT NOT NULL, name TEXT NOT NULL, size INTEGER NOT NULL,
               modified INTEGER NOT NULL, hash TEXT NOT NULL, event_id TEXT NOT NULL, PRIMARY KEY (trigger_id, name));
             CREATE TABLE trigger_events (trigger_id TEXT NOT NULL, event_id TEXT NOT NULL, subject TEXT NOT NULL,
               body TEXT, state TEXT NOT NULL, reason TEXT, task_id TEXT, attempts INTEGER NOT NULL DEFAULT 0,
               failures INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL DEFAULT 0, detected_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL, PRIMARY KEY (trigger_id, event_id));
             INSERT INTO trigger_cursors VALUES ('a', 'no', 1, 1, 'h', 'e1'), ('a', 'yes', 1, 1, 'h', 'e2');
             INSERT INTO trigger_events (trigger_id, event_id, subject, state, detected_at, updated_at)
               VALUES ('a', 'e1', 's', 'rejected', 0, 0), ('a', 'e2', 's', 'registered', 0, 0);",
        )
        .unwrap();
        initialize(&tx).unwrap();
        initialize(&tx).unwrap();
        let refused = |name: &str| -> bool {
            tx.query_row("SELECT refused FROM trigger_cursors WHERE name = ?1", [name], |r| r.get(0)).unwrap()
        };
        assert!(refused("no") && !refused("yes"));
        let unmarked: i64 = tx
            .query_row("SELECT COUNT(*) FROM trigger_events WHERE token_hash IS NULL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(unmarked, 2);
    }
}
