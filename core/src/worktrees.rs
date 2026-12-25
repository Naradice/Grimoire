//! Git worktrees per Task in a work place (`docs/task-platform/19-work-places-design.md`, 19.11):
//! the record Core keeps of each, the Task service's requests to ensure and to remove one, and what
//! holds a run to it.
//!
//! Core makes and removes worktrees itself; the service never names a path. What Core's Git commands
//! may run of a repository is in `git`.

use crate::AppState;
use crate::git::Git;
use crate::process_ownership;
use crate::work_places::{self, Place, Refusal, refusal};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const MAX_PREDECESSORS: usize = 32;
const MAX_REPORTED: usize = 200;

pub(crate) const OTHER_TASK: Refusal =
    refusal("worktree_not_for_this_task", "The worktree is another run's or Task's.");
pub(crate) const REMOVING: Refusal = refusal("worktree_removing", "The worktree is being removed.");
const NOT_A_REPOSITORY: Refusal = refusal("not_a_repository", "The place is not the top folder of a Git repository.");
const GIT_FAILED: Refusal = refusal("git_failed", "Git could not do this in the repository.");
const NOT_AS_RECORDED: Refusal =
    refusal("worktree_not_as_recorded", "The worktree is not what Core recorded; a person looks at it.");
const BRANCH_EXISTS: Refusal = refusal("branch_exists", "The Task's branch already exists and is not Core's.");
const BRANCH_MISSING: Refusal = refusal("branch_missing", "The Task's branch is gone.");
const NO_DEFAULT: Refusal = refusal("no_default_branch", "The repository's default branch cannot be told.");
const PREDECESSOR_UNKNOWN: Refusal =
    refusal("predecessor_unknown", "The final commit of a preceding Task cannot be told.");
const PREDECESSOR_RUNNING: Refusal = refusal("predecessor_not_ended", "A preceding Task has not ended.");
const PREDECESSOR_DIRTY: Refusal =
    refusal("predecessor_uncommitted", "A preceding Task has uncommitted work.");
const BASE_MISSING: Refusal = refusal(
    "base_missing_predecessor",
    "No starting commit contains the work of every preceding Task; nothing is merged for them.",
);

// ---- The record -------------------------------------------------------------------------------

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS worktrees (
            id TEXT PRIMARY KEY NOT NULL,
            place TEXT NOT NULL,
            reference TEXT NOT NULL,
            run TEXT NOT NULL,
            task TEXT NOT NULL,
            path TEXT NOT NULL,
            branch TEXT NOT NULL,
            base_commit TEXT NOT NULL,
            state TEXT NOT NULL,
            made INTEGER NOT NULL DEFAULT 0,
            deleting INTEGER NOT NULL DEFAULT 0,
            reason TEXT,
            ignored_json TEXT,
            UNIQUE (place, run, task)
        );
        CREATE TABLE IF NOT EXISTS worktree_processes (
            worktree_id TEXT NOT NULL,
            pid INTEGER NOT NULL,
            created INTEGER NOT NULL,
            PRIMARY KEY (worktree_id, pid, created)
        );",
    )
}

/// Who a worktree is for, as the Task service says it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub(crate) run: String,
    pub(crate) task: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) place: String,
    reference: String,
    run: String,
    task: String,
    pub(crate) path: PathBuf,
    branch: String,
    base_commit: String,
    /// `creating`, `ready`, `removing` or `removed`.
    state: String,
    /// It was ready once, so its branch has moved on from the base.
    made: bool,
    /// Core has begun to delete its files.
    deleting: bool,
    reason: Option<String>,
    ignored: Option<String>,
}

const COLUMNS: &str =
    "id, place, reference, run, task, path, branch, base_commit, state, made, deleting, reason, ignored_json";

fn record(row: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        id: row.get(0)?,
        place: row.get(1)?,
        reference: row.get(2)?,
        run: row.get(3)?,
        task: row.get(4)?,
        path: PathBuf::from(row.get::<_, String>(5)?),
        branch: row.get(6)?,
        base_commit: row.get(7)?,
        state: row.get(8)?,
        made: row.get(9)?,
        deleting: row.get(10)?,
        reason: row.get(11)?,
        ignored: row.get(12)?,
    })
}

fn by_id(tx: &Transaction<'_>, id: &str) -> rusqlite::Result<Option<Record>> {
    tx.query_row(&format!("SELECT {COLUMNS} FROM worktrees WHERE id = ?1"), [id], record).optional()
}

fn by_owner(tx: &Transaction<'_>, place: &str, owner: &Owner) -> rusqlite::Result<Option<Record>> {
    tx.query_row(
        &format!("SELECT {COLUMNS} FROM worktrees WHERE place = ?1 AND run = ?2 AND task = ?3"),
        params![place, owner.run, owner.task],
        record,
    )
    .optional()
}

fn read<T>(
    state: &AppState, query: impl FnOnce(&Transaction<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    state.runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((query(tx)?, Vec::new())))
}

fn set(state: &AppState, id: &str, status: &str, reason: Option<&str>) -> rusqlite::Result<()> {
    read(state, |tx| {
        tx.execute("UPDATE worktrees SET state = ?2, reason = ?3 WHERE id = ?1", params![id, status, reason])?;
        Ok(())
    })
}

/// The folder a run in worktree `id` of the place works below, or why it may not. Asked in the
/// transaction that admits or creates the run.
pub(crate) fn admitted(
    tx: &Transaction<'_>, id: &str, place: &str, reference: &str, owner: Option<&Owner>,
) -> rusqlite::Result<Result<PathBuf, Refusal>> {
    let Some(found) = by_id(tx, id)?.filter(|record| record.place == place) else {
        return Ok(Err(work_places::UNAVAILABLE));
    };
    if owner.is_none_or(|owner| owner.run != found.run || owner.task != found.task) {
        return Ok(Err(OTHER_TASK));
    }
    Ok(match found.state.as_str() {
        _ if found.reference != reference => Err(work_places::CHANGED),
        "removing" => Err(REMOVING),
        // Still the folder Core made, and not a link put in its place.
        "ready" if work_places::is_unlinked_folder(&found.path) => Ok(found.path),
        _ => Err(work_places::UNAVAILABLE),
    })
}

/// Records the worker process of a session started in a worktree, and says whether the worktree may
/// still be used. In one transaction, so a removal either sees the process or the process is refused.
pub(crate) fn process_started(state: &AppState, id: &str, pid: u32) -> bool {
    let Some(created) = process_ownership::created_time(pid) else { return false };
    read(state, |tx| {
        tx.execute(
            "INSERT OR IGNORE INTO worktree_processes (worktree_id, pid, created) VALUES (?1, ?2, ?3)",
            params![id, pid, created as i64],
        )?;
        Ok(by_id(tx, id)?.is_some_and(|record| record.state == "ready"))
    })
    .unwrap_or(false)
}

/// Why the worktree may still be in use: an attempt in it has not ended, or a worker process that
/// worked in it is not confirmed gone.
fn in_use(tx: &Transaction<'_>, record: &Record) -> rusqlite::Result<Option<&'static str>> {
    let written = format!("{}@{}", record.place, record.id);
    let attempt: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM a2a_attempts a JOIN tasks t ON t.task_id = a.task_id
          WHERE substr(json_extract(a.project_json, '$.workingFolder'), 1, length(?1) + 1) = ?1 || ':'
            AND t.state NOT IN ('TASK_STATE_COMPLETED', 'TASK_STATE_FAILED', 'TASK_STATE_CANCELED',
                'TASK_STATE_REJECTED'))
          OR EXISTS (SELECT 1 FROM thread_places p JOIN runs r ON r.thread_id = p.thread_id
              WHERE p.place = ?1 AND r.status IN ('queued', 'running'))
          OR EXISTS (SELECT 1 FROM thread_places p JOIN provider_sessions s ON s.thread_id = p.thread_id
              WHERE p.place = ?1 AND s.state != 'closed')",
        [&written],
        |r| r.get(0),
    )?;
    if attempt {
        return Ok(Some("attempt_not_ended"));
    }
    let processes: Vec<(u32, i64)> = tx
        .prepare("SELECT pid, created FROM worktree_processes WHERE worktree_id = ?1")?
        .query_map([&record.id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (pid, created) in processes {
        if process_ownership::service_alive(pid, created as u64) {
            return Ok(Some("process_not_gone"));
        }
        tx.execute(
            "DELETE FROM worktree_processes WHERE worktree_id = ?1 AND pid = ?2 AND created = ?3",
            params![record.id, pid, created],
        )?;
    }
    Ok(None)
}

// ---- One Git operation at a time on a repository ----------------------------------------------

#[derive(Default)]
pub(crate) struct Repositories {
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl Repositories {
    fn of(&self, common: &Path) -> Arc<Mutex<()>> {
        let mut locks = self.locks.lock().unwrap_or_else(|poison| poison.into_inner());
        locks.entry(lower(common)).or_default().clone()
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

fn same(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => lower(&a) == lower(&b),
        _ => false,
    }
}

/// The common Git folder of the repository whose top folder is the place.
fn repository(place: &Path) -> Result<PathBuf, Refusal> {
    let git = Git::in_folder(place).ok_or(NOT_A_REPOSITORY)?;
    let top = git.text(&["rev-parse", "--show-toplevel"]).ok_or(NOT_A_REPOSITORY)?;
    if !same(Path::new(&top), place) {
        return Err(NOT_A_REPOSITORY);
    }
    common_folder(&git).ok_or(NOT_A_REPOSITORY)
}

fn common_folder(git: &Git) -> Option<PathBuf> {
    git.text(&["rev-parse", "--path-format=absolute", "--git-common-dir"]).map(PathBuf::from)
}

/// What Git lists of the worktree at `path`: whether it is locked. `None` when it is not registered.
fn listed(place: &Git, path: &Path) -> Result<Option<bool>, Refusal> {
    let text = place.text(&["worktree", "list", "--porcelain"]).ok_or(GIT_FAILED)?;
    let wanted = lower(path);
    Ok(text.replace("\r\n", "\n").split("\n\n").find_map(|block| {
        let mut lines = block.lines();
        let folder = lines.next()?.strip_prefix("worktree ")?;
        (lower(Path::new(folder)) == wanted)
            .then(|| lines.any(|line| line == "locked" || line.starts_with("locked ")))
    }))
}

/// Git in the worktree, once it is confirmed to be the recorded one of the repository: the same
/// folder, not reached through a link, registered, and of that repository.
fn identified(place: &Git, common: &Path, record: &Record) -> Result<(Git, bool), &'static str> {
    if !work_places::is_unlinked_folder(&record.path) {
        return Err("not_the_recorded_worktree");
    }
    let locked = listed(place, &record.path).map_err(|_| "unreadable")?.ok_or("not_the_recorded_worktree")?;
    // Without its `.git` file Git looks upwards, and the top folder it names is not this one.
    let git = Git::in_folder(&record.path).ok_or("unreadable")?;
    let top = git.text(&["rev-parse", "--show-toplevel"]).ok_or("unreadable")?;
    let theirs = common_folder(&git).ok_or("unreadable")?;
    if !same(Path::new(&top), &record.path) || !same(&theirs, common) {
        return Err("not_the_recorded_worktree");
    }
    Ok((git, locked))
}

fn on_branch(git: &Git, branch: &str) -> Result<(), &'static str> {
    let head = git.run(&["symbolic-ref", "--quiet", "HEAD"]).ok_or("unreadable")?;
    if !head.success {
        return Err(if head.stderr.is_empty() { "detached_head" } else { "unreadable" });
    }
    let expected = format!("refs/heads/{branch}");
    if String::from_utf8_lossy(&head.stdout).trim_end() == expected { Ok(()) } else { Err("branch_changed") }
}

/// `status` entries as `(code, path)`.
fn status(git: &Git, ignored: bool) -> Option<Vec<(String, String)>> {
    let mut args = vec!["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=normal",
        "--ignore-submodules=all"];
    if ignored {
        args.push("--ignored");
    }
    let output = git.run(&args)?;
    // A warning, such as a folder that cannot be read, means the answer may not be whole.
    if !output.success || output.stderr.lines().any(|line| !line.contains("LF will be replaced")
        && !line.contains("CRLF will be replaced") && !line.is_empty())
    {
        return None;
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| {
            let text = String::from_utf8_lossy(entry);
            Some((text.get(..2)?.to_owned(), text.get(3..)?.to_owned()))
        })
        .collect()
}

// ---- Ensuring ---------------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Predecessor {
    run: String,
    task: String,
    /// The commit its change was merged as, where the service recorded one.
    merge_commit: Option<String>,
    /// The plan waited for its merge: its change has to be on the default branch.
    #[serde(default)]
    merged: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ensure {
    place: String,
    place_reference: String,
    run: String,
    task: String,
    #[serde(default)]
    predecessors: Vec<Predecessor>,
}

/// Part of a branch name and of nothing else.
fn safe_part(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && !text.starts_with('-')
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

struct Refused {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        Refused { status: StatusCode::CONFLICT, code: refusal.code, message: refusal.message.to_owned() }
    }
}

impl From<rusqlite::Error> for Refused {
    fn from(_: rusqlite::Error) -> Self {
        Refused { status: StatusCode::INTERNAL_SERVER_ERROR, code: "database", message: "The database could not be used.".to_owned() }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": { "code": self.code, "message": self.message } }))).into_response()
    }
}

fn invalid(message: &str) -> Refused {
    Refused { status: StatusCode::BAD_REQUEST, code: "invalid_request", message: message.to_owned() }
}

/// Git's own words, without the folders they name.
fn failed(output: Option<crate::git::Output>) -> Refused {
    let said = output.map(|output| output.stderr).unwrap_or_default();
    let words = said.lines().find(|line| line.starts_with("fatal:") || line.starts_with("error:"));
    let mut refused = Refused::from(GIT_FAILED);
    if let Some(words) = words {
        eprintln!("Git failed for a worktree: {words}");
        refused.message = "Git could not do this in the repository; Core's log says why.".to_owned();
    }
    refused
}

/// The place as the person approved it.
fn approved_place(state: &AppState, name: &str, reference: &str) -> Result<Place, Refusal> {
    let place = state.places.read().places.into_iter().find(|place| place.name == name)
        .ok_or(work_places::UNAVAILABLE)?;
    if place.reference == reference { Ok(place) } else { Err(work_places::CHANGED) }
}

/// What a preceding Task left that the start has to contain: one of `commits`.
struct Needed {
    commits: Vec<String>,
    /// The service's record of the merge, which Core takes as said.
    merge: Option<String>,
    merged: bool,
}

fn needed(
    state: &AppState, git: &Git, common: &Path, place: &str, predecessors: &[Predecessor],
) -> Result<(Vec<Needed>, Vec<String>), Refused> {
    let (mut all, mut tips) = (Vec::new(), Vec::new());
    for one in predecessors {
        let owner = Owner { run: one.run.clone(), task: one.task.clone() };
        let mut commits = Vec::new();
        if let Some(record) = read(state, |tx| by_owner(tx, place, &owner))? {
            if record.state == "creating" {
                return Err(PREDECESSOR_UNKNOWN.into());
            }
            if read(state, |tx| in_use(tx, &record))?.is_some() {
                return Err(PREDECESSOR_RUNNING.into());
            }
            // While its folder is there, what is in it has to be committed; once Core has removed it,
            // it was.
            if record.state != "removed" {
                // Held to what a removal holds it to: nothing hidden from `status` counts as committed.
                let dirty = |reason| match reason {
                    "uncommitted_changes" | "untracked_files" | "hidden_changes" | "submodule" => PREDECESSOR_DIRTY,
                    _ => PREDECESSOR_UNKNOWN,
                };
                inspect(git, common, &record).map_err(dirty)?;
            }
            let tip = git.commit(&format!("refs/heads/{}", record.branch)).ok_or(PREDECESSOR_UNKNOWN)?;
            tips.push(tip.clone());
            commits.push(tip);
        }
        let mut merge_record = None;
        if let Some(merge) = &one.merge_commit {
            if !matches!(merge.len(), 40 | 64) || !merge.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(invalid("A merge commit is a full commit id."));
            }
            let merge = git.commit(merge).ok_or(PREDECESSOR_UNKNOWN)?;
            commits.push(merge.clone());
            merge_record = Some(merge);
        }
        if commits.is_empty() {
            return Err(PREDECESSOR_UNKNOWN.into());
        }
        all.push(Needed { commits, merge: merge_record, merged: one.merged });
    }
    Ok((all, tips))
}

/// Whether `commit` contains one of `wanted`.
fn holds_one(git: &Git, commit: &str, wanted: &[String]) -> Result<bool, Refusal> {
    for wanted in wanted {
        if git.contains(commit, wanted).ok_or(GIT_FAILED)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether `commit` contains the work of every preceding Task. Where the plan waits for a merge, what
/// `commit` contains of it has to be what a default branch contains: the recorded merge, where there is one.
fn satisfies(git: &Git, commit: &str, needed: &[Needed], defaults: &[String]) -> Result<bool, Refusal> {
    for one in needed {
        if !one.merged {
            if !holds_one(git, commit, &one.commits)? {
                return Ok(false);
            }
            continue;
        }
        let results = one.merge.as_ref().map_or(one.commits.as_slice(), std::slice::from_ref);
        let mut found = false;
        for result in results {
            let result = std::slice::from_ref(result);
            if !holds_one(git, commit, result)? {
                continue;
            }
            for default in defaults {
                found |= holds_one(git, default, result)?;
            }
        }
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The commits of the default branch, the newer first: its local branch and what was last fetched of it.
fn default_commits(git: &Git) -> Result<Vec<String>, Refusal> {
    let remote_head = git.text(&["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"]);
    let names: Vec<String> = match remote_head.as_deref().and_then(|r| r.strip_prefix("refs/remotes/origin/")) {
        Some(name) => vec![name.to_owned()],
        None => vec!["main".to_owned(), "master".to_owned()],
    };
    for name in names {
        let local = git.commit(&format!("refs/heads/{name}"));
        let fetched = git.commit(&format!("refs/remotes/origin/{name}"));
        match (local, fetched) {
            (Some(local), Some(fetched)) => {
                let newer = git.contains(&fetched, &local).ok_or(GIT_FAILED)?;
                return Ok(if newer { vec![fetched, local] } else { vec![local, fetched] });
            }
            (Some(one), None) | (None, Some(one)) => return Ok(vec![one]),
            (None, None) => {}
        }
    }
    Err(NO_DEFAULT)
}

fn ensure(state: &AppState, body: Ensure) -> Result<Value, Refused> {
    // The gate of 19.7: a release build makes no worktree.
    if !work_places::runs_enabled() {
        return Err(work_places::NOT_ENABLED.into());
    }
    let parts = body.predecessors.iter().flat_map(|one| [&one.run, &one.task]);
    if ![&body.run, &body.task].into_iter().chain(parts).all(|part| safe_part(part))
        || body.predecessors.len() > MAX_PREDECESSORS
    {
        return Err(invalid("Runs and Tasks are named with letters, digits, `-` and `_`."));
    }
    let place = approved_place(state, &body.place, &body.place_reference)?;
    let owner = Owner { run: body.run.clone(), task: body.task.clone() };
    let marked = || -> Result<(), Refused> {
        let known = read(state, |tx| by_owner(tx, &place.name, &owner))?;
        if known.is_some_and(|record| record.state == "removing") { Err(REMOVING.into()) } else { Ok(()) }
    };
    // Said at once, not after the removal that holds the repository.
    marked()?;
    let common = repository(&place.path)?;
    let lock = state.repositories.of(&common);
    let _serial = lock.lock().unwrap_or_else(|poison| poison.into_inner());
    work_places::test_pause_at("hold-git");
    // Waited for: the file may have been edited meanwhile.
    let place = approved_place(state, &body.place, &body.place_reference)?;
    let git = Git::in_folder(&place.path).ok_or(NOT_A_REPOSITORY)?;
    let known = read(state, |tx| by_owner(tx, &place.name, &owner))?;
    if known.as_ref().is_some_and(|record| record.state == "removing") {
        return Err(REMOVING.into());
    }
    let (needed, tips) = needed(state, &git, &common, &place.name, &body.predecessors)?;
    let defaults = if needed.iter().any(|one| one.merged) || known.is_none() {
        default_commits(&git)?
    } else {
        Vec::new()
    };
    let record = match known {
        None => {
            let branch = format!("task/{}/{}", owner.run, owner.task);
            if git.commit(&format!("refs/heads/{branch}")).is_some() {
                return Err(BRANCH_EXISTS.into());
            }
            let mut base = None;
            for candidate in defaults.iter().chain(&tips) {
                if satisfies(&git, candidate, &needed, &defaults)? {
                    base = Some(candidate.clone());
                    break;
                }
            }
            let base = base.ok_or(BASE_MISSING)?;
            read(state, |tx| {
                let id: String = tx.query_row("SELECT 'w' || lower(hex(randomblob(8)))", [], |r| r.get(0))?;
                let path = place.worktrees.join(&id);
                tx.execute(
                    "INSERT INTO worktrees (id, place, reference, run, task, path, branch, base_commit, state)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'creating')",
                    params![id, place.name, place.reference, owner.run, owner.task, path.to_string_lossy(),
                        branch, base],
                )?;
                by_id(tx, &id)?.ok_or(rusqlite::Error::QueryReturnedNoRows)
            })?
        }
        Some(record) => {
            // Approved again since: the worktree stays the Task's only where it still belongs to the place.
            if record.path.parent().map(lower) != Some(lower(&place.worktrees)) {
                return Err(NOT_AS_RECORDED.into());
            }
            let tip = git.commit(&format!("refs/heads/{}", record.branch));
            match &tip {
                Some(tip) if !satisfies(&git, tip, &needed, &defaults)? => return Err(BASE_MISSING.into()),
                None if record.made => return Err(BRANCH_MISSING.into()),
                Some(tip) if !record.made && *tip != record.base_commit => return Err(BRANCH_EXISTS.into()),
                _ => {}
            }
            record
        }
    };
    if record.state == "ready" {
        let (worktree, _) = identified(&git, &common, &record).map_err(|_| NOT_AS_RECORDED)?;
        on_branch(&worktree, &record.branch).map_err(|_| NOT_AS_RECORDED)?;
    } else {
        make(state, &git, &common, &place, &record)?;
    }
    read(state, |tx| {
        tx.execute(
            "UPDATE worktrees SET state = 'ready', made = 1, deleting = 0, reason = NULL, ignored_json = NULL,
                    reference = ?2 WHERE id = ?1",
            params![record.id, place.reference],
        )?;
        Ok(())
    })?;
    let mut answer = view(&read(state, |tx| by_id(tx, &record.id))?.ok_or(rusqlite::Error::QueryReturnedNoRows)?);
    answer["filtersDisabled"] = json!(git.filters);
    Ok(answer)
}

/// Whether a worktree folder holds nothing but its `.git` file.
fn unfilled(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| {
        entries.all(|entry| entry.is_ok_and(|entry| entry.file_name() == ".git"))
    })
}

/// Makes the folder of a record that is not ready, from its branch or its base. What is already at the
/// path is never overwritten: a folder left by a start that was cut off is taken on only when it holds
/// nothing yet or is clean.
fn make(state: &AppState, git: &Git, common: &Path, place: &Place, record: &Record) -> Result<(), Refused> {
    let present = fs::symlink_metadata(&record.path).is_ok();
    // Core removed it, so what is there now is not Core's.
    if present && record.state == "removed" {
        return Err(NOT_AS_RECORDED.into());
    }
    // From here a run is refused until it is whole.
    set(state, &record.id, "creating", None)?;
    fs::create_dir_all(&place.worktrees).map_err(|_| work_places::UNAVAILABLE)?;
    // Checked again now that it exists (19.3).
    let again = approved_place(state, &place.name, &place.reference)?;
    if !work_places::is_unlinked_folder(&again.worktrees) {
        return Err(work_places::UNAVAILABLE.into());
    }
    if present {
        let (worktree, _) = identified(git, common, record).map_err(|_| NOT_AS_RECORDED)?;
        on_branch(&worktree, &record.branch).map_err(|_| NOT_AS_RECORDED)?;
        if !unfilled(&record.path) {
            return match status(&worktree, false) {
                Some(entries) if entries.is_empty() => Ok(()),
                _ => Err(NOT_AS_RECORDED.into()),
            };
        }
    } else {
        let path = record.path.to_string_lossy().into_owned();
        // Still registered, with no folder: only its administration is left.
        if listed(git, &record.path)?.is_some() {
            let pruned = git.run(&["worktree", "remove", &path]);
            if !pruned.as_ref().is_some_and(|output| output.success) {
                return Err(failed(pruned));
            }
        }
        let exists = git.commit(&format!("refs/heads/{}", record.branch)).is_some();
        let added = if exists {
            git.run(&["worktree", "add", "--no-checkout", &path, &record.branch])
        } else {
            git.run(&["worktree", "add", "--no-checkout", "-b", &record.branch, &path, &record.base_commit])
        };
        if !added.as_ref().is_some_and(|output| output.success) {
            return Err(failed(added));
        }
    }
    // Checked out from inside, so that what only applies there (a conditional include, the worktree's own
    // configuration) is seen when the filters are looked for.
    let inside = Git::in_folder(&record.path).ok_or(GIT_FAILED)?;
    work_places::test_pause_at("hold-reset");
    // Looked at again, last thing: `reset --hard` writes over whatever is there.
    if !unfilled(&record.path) {
        return Err(NOT_AS_RECORDED.into());
    }
    let checked_out = inside.run(&["reset", "--hard", "--quiet", "HEAD"]);
    if !checked_out.as_ref().is_some_and(|output| output.success) {
        return Err(failed(checked_out));
    }
    Ok(())
}

// ---- Removing ---------------------------------------------------------------------------------

fn view(record: &Record) -> Value {
    let ignored = record.ignored.as_deref().and_then(|text| serde_json::from_str::<Value>(text).ok());
    json!({
        "id": record.id,
        "place": record.place,
        "run": record.run,
        "task": record.task,
        "folder": format!("{}@{}:.", record.place, record.id),
        "path": record.path,
        "branch": record.branch,
        "baseCommit": record.base_commit,
        "state": record.state,
        "reason": record.reason,
        "ignored": ignored,
    })
}

/// The answer to a removal: `removed`, `kept` (and usable as before) or `pending` (refused to
/// every start until a later removal ends it).
fn outcome(state: &AppState, id: &str, kept: Option<&str>) -> Result<Value, Refused> {
    let record = read(state, |tx| by_id(tx, id))?.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let outcome = match record.state.as_str() {
        "removed" => "removed",
        "removing" => "pending",
        _ => "kept",
    };
    let mut answer = view(&record);
    answer["outcome"] = json!(outcome);
    if let Some(reason) = kept {
        answer["reason"] = json!(reason);
    }
    Ok(answer)
}

/// Why the worktree's work is not all committed on its branch. What is left is its ignored files.
fn inspect(place: &Git, common: &Path, record: &Record) -> Result<Vec<String>, &'static str> {
    let (git, locked) = identified(place, common, record)?;
    let admin = git.text(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from).ok_or("unreadable")?;
    if locked || admin.join("index.lock").exists() || admin.join("HEAD.lock").exists() {
        return Err("git_locked");
    }
    on_branch(&git, &record.branch)?;
    let index = git.run(&["ls-files", "--stage", "-z"]).filter(|output| output.success).ok_or("unreadable")?;
    if index.stdout.split(|byte| *byte == 0).any(|entry| entry.starts_with(b"160000 ")) || admin.join("modules").exists()
    {
        return Err("submodule");
    }
    // Index flags under which `status` does not look at a file.
    let flags = git.run(&["ls-files", "-v", "-z"]).filter(|output| output.success).ok_or("unreadable")?;
    for entry in flags.stdout.split(|byte| *byte == 0).filter(|entry| entry.len() > 2) {
        let unwatched = entry[0].is_ascii_lowercase()
            || (entry[0] == b'S'
                && fs::symlink_metadata(record.path.join(String::from_utf8_lossy(&entry[2..]).as_ref())).is_ok());
        if unwatched {
            return Err("hidden_changes");
        }
    }
    let mut ignored = Vec::new();
    for (code, path) in status(&git, true).ok_or("unreadable")? {
        match code.as_str() {
            "!!" => ignored.push(path),
            "??" => return Err("untracked_files"),
            // What Core's own deletion, cut off, left missing: the branch has it.
            " D" if record.deleting => {}
            _ => return Err("uncommitted_changes"),
        }
    }
    Ok(ignored)
}

/// What is in a worktree folder, apart from its `.git` file. Links and junctions are not entered.
type Seen = BTreeMap<PathBuf, Entry>;

#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Folder,
    Link,
    File(u64, Option<SystemTime>),
}

fn entry(found: &fs::Metadata) -> Entry {
    if is_link(found) {
        Entry::Link
    } else if found.is_dir() {
        Entry::Folder
    } else {
        Entry::File(found.len(), found.modified().ok())
    }
}

fn seen(root: &Path) -> io::Result<Seen> {
    let mut all = Seen::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        for child in fs::read_dir(root.join(&folder))? {
            let child = child?;
            if folder.as_os_str().is_empty() && child.file_name() == ".git" {
                continue;
            }
            let relative = folder.join(child.file_name());
            let found = entry(&fs::symlink_metadata(root.join(&relative))?);
            if found == Entry::Folder {
                folders.push(relative.clone());
            }
            all.insert(relative, found);
        }
    }
    Ok(all)
}

/// Why the worktree is not deleted; if it may be, its ignored files and everything that was looked at.
/// The folder is listed first, so that whatever is listed has been judged or shows as changed later.
fn examine(place: &Git, common: &Path, record: &Record) -> Result<(Vec<String>, Seen), &'static str> {
    let listed = seen(&record.path);
    let ignored = inspect(place, common, record)?;
    Ok((ignored, listed.map_err(|_| "unreadable")?))
}

/// What the removal says of the ignored files it deletes. Kept with the record before the first file
/// goes, and added to by a later look, so that nothing seen is lost.
fn report(before: Option<&str>, ignored: &[String]) -> String {
    let before = before.and_then(|text| serde_json::from_str::<Value>(text).ok()).unwrap_or_default();
    let mut entries: Vec<String> = serde_json::from_value(before["entries"].clone()).unwrap_or_default();
    let mut count = before["count"].as_u64().unwrap_or(0);
    for path in ignored {
        if !entries.contains(path) {
            count += 1;
            if entries.len() < MAX_REPORTED {
                entries.push(path.clone());
            }
        }
    }
    json!({ "count": count, "entries": entries }).to_string()
}

const REPARSE_POINT: u32 = 0x400;

/// A link or junction, which is removed itself and never entered.
fn is_link(found: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        found.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        found.file_type().is_symlink()
    }
}

/// Why a deletion stopped.
enum Stopped {
    /// Something is there that was not looked at, or is not as it was.
    Changed,
    Failed,
}

fn delete_file(path: &Path, found: &fs::Metadata) -> io::Result<()> {
    if is_link(found) {
        return fs::remove_dir(path).or_else(|_| fs::remove_file(path));
    }
    let mut permissions = found.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_file(path)
}

/// Deletes what was looked at and nothing else: each file as it was seen, each folder once it is empty.
/// What is ignored goes first, while the files that say so are still there, and the `.git` file last, so
/// that a later look at what is left can still ask Git about it.
///
/// The folder holding each entry is checked just before the entry goes: a link or junction put in place of
/// the worktree, or of a folder above the entry, would otherwise lead the deletion outside.
fn delete_worktree(root: &Path, seen: &Seen, ignored: &[String]) -> Result<(), Stopped> {
    let present = |path: &Path| match fs::symlink_metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Stopped::Failed),
    };
    let unlinked = |folder: Option<&Path>| match folder {
        Some(folder) if work_places::is_unlinked_folder(folder) => Ok(()),
        _ => Err(Stopped::Changed),
    };
    let is_ignored = |path: &Path| ignored.iter().any(|ignored| path.starts_with(ignored.trim_end_matches('/')));
    let mut files: Vec<_> = seen.iter().filter(|(_, was)| **was != Entry::Folder).collect();
    files.sort_by_key(|(path, _)| !is_ignored(path));
    for (relative, was) in files {
        let path = root.join(relative);
        let Some(found) = present(&path)? else { continue };
        if entry(&found) != *was {
            return Err(Stopped::Changed);
        }
        unlinked(path.parent())?;
        delete_file(&path, &found).map_err(|_| Stopped::Failed)?;
    }
    // Backwards, so that what is inside a folder comes before it. Never a recursive deletion.
    for (relative, _) in seen.iter().rev().filter(|(_, was)| **was == Entry::Folder) {
        let path = root.join(relative);
        let Some(found) = present(&path)? else { continue };
        if entry(&found) != Entry::Folder {
            return Err(Stopped::Changed);
        }
        unlinked(path.parent())?;
        if fs::remove_dir(&path).is_err() {
            let filled = fs::read_dir(&path).is_ok_and(|mut entries| entries.next().is_some());
            return Err(if filled { Stopped::Changed } else { Stopped::Failed });
        }
    }
    unlinked(Some(root))?;
    if !unfilled(root) {
        return Err(Stopped::Changed);
    }
    let git = root.join(".git");
    if let Some(found) = present(&git)? {
        delete_file(&git, &found).map_err(|_| Stopped::Failed)?;
    }
    fs::remove_dir(root).map_err(|_| Stopped::Failed)
}

/// Why the approval a removal runs under no longer holds: the place as it was approved, and the same
/// repository there.
fn still_approved(state: &AppState, record: &Record, common: &Path) -> Result<(), &'static str> {
    let place = approved_place(state, &record.place, &record.reference).map_err(|refused| refused.code)?;
    match repository(&place.path) {
        Ok(now) if lower(&now) == lower(common) => Ok(()),
        _ => Err("unreadable"),
    }
}

fn remove(state: &AppState, id: &str, owner: Option<&Owner>) -> Result<Value, Refused> {
    let unknown = || Refused {
        status: StatusCode::NOT_FOUND,
        code: "worktree_not_found",
        message: "No such worktree.".to_owned(),
    };
    let record = read(state, |tx| by_id(tx, id))?.ok_or_else(unknown)?;
    // `None` is Core itself, taking up a removal it had begun.
    if owner.is_some_and(|owner| owner.run != record.run || owner.task != record.task) {
        return Err(OTHER_TASK.into());
    }
    if record.state == "removed" {
        return outcome(state, id, None);
    }
    let place = match approved_place(state, &record.place, &record.reference) {
        Ok(place) => place,
        Err(refused) => return outcome(state, id, Some(refused.code)),
    };
    let Ok(common) = repository(&place.path) else { return outcome(state, id, Some("unreadable")) };
    let lock = state.repositories.of(&common);
    let _serial = lock.lock().unwrap_or_else(|poison| poison.into_inner());
    // Waited for: the registration may have been changed or withdrawn meanwhile.
    if let Err(reason) = still_approved(state, &record, &common) {
        return outcome(state, id, Some(reason));
    }
    // In one transaction with the look: a start is admitted before it, and seen, or after it, and
    // refused.
    let held = read(state, |tx| {
        let Some(record) = by_id(tx, id)? else { return Ok(Some("unreadable")) };
        if record.state == "removed" {
            return Ok(Some("removed"));
        }
        // Never handed out whole: an ensure finishes it first.
        if record.state == "creating" {
            return Ok(Some("incomplete"));
        }
        let held = in_use(tx, &record)?;
        if held.is_none() {
            tx.execute("UPDATE worktrees SET state = 'removing', reason = NULL WHERE id = ?1", [id])?;
        }
        Ok(held)
    })?;
    if let Some(reason) = held {
        return outcome(state, id, (reason != "removed").then_some(reason));
    }
    work_places::test_pause_at("hold-remove");
    let record = read(state, |tx| by_id(tx, id))?.ok_or_else(unknown)?;
    // Once a file is gone the worktree is not handed back: it stays marked until the removal ends.
    let keep = |reason: &str| -> Result<Value, Refused> {
        set(state, id, if record.deleting { "removing" } else { "ready" }, Some(reason))?;
        outcome(state, id, Some(reason))
    };
    let pending = |reason: &str| -> Result<Value, Refused> {
        set(state, id, "removing", Some(reason))?;
        outcome(state, id, Some(reason))
    };
    let Ok(git) = Git::in_folder(&place.path).ok_or(()) else { return keep("unreadable") };
    let path = record.path.to_string_lossy().into_owned();
    let present = fs::symlink_metadata(&record.path).is_ok();
    // Cut off after the last file, or between it and the folder.
    let emptied = record.deleting
        && present
        && work_places::is_unlinked_folder(&record.path)
        && fs::read_dir(&record.path).is_ok_and(|mut entries| entries.next().is_none());
    // Before anything is deleted, the approval is looked at once more.
    if emptied || (!present && record.deleting) {
        if let Err(reason) = still_approved(state, &record, &common) {
            return keep(reason);
        }
        if emptied && fs::remove_dir(&record.path).is_err() {
            return pending("delete_failed");
        }
    } else if present {
        let (ignored, listing) = match examine(&git, &common, &record) {
            Ok(looked) => looked,
            Err(reason) => return keep(reason),
        };
        work_places::test_pause_at("hold-delete");
        if let Err(reason) = still_approved(state, &record, &common) {
            return keep(reason);
        }
        // Nothing is deleted when something has appeared or changed since the look.
        if seen(&record.path).ok().as_ref() != Some(&listing) {
            return pending("changed_during_removal");
        }
        let report = report(record.ignored.as_deref().filter(|_| record.deleting), &ignored);
        read(state, |tx| {
            tx.execute(
                "UPDATE worktrees SET deleting = 1, ignored_json = ?2 WHERE id = ?1",
                params![id, report],
            )?;
            Ok(())
        })?;
        work_places::test_pause_at("hold-deleting");
        match delete_worktree(&record.path, &listing, &ignored) {
            Ok(()) => {}
            Err(Stopped::Changed) => return pending("changed_during_removal"),
            Err(Stopped::Failed) => return pending("delete_failed"),
        }
    } else {
        return keep("not_the_recorded_worktree");
    }
    // The folder is gone; Git's administration of it goes, and no other worktree's.
    match listed(&git, &record.path) {
        Ok(None) => {}
        Ok(Some(_)) if git.run(&["worktree", "remove", &path]).is_some_and(|output| output.success) => {}
        _ => return pending("git_failed"),
    }
    read(state, |tx| {
        tx.execute("UPDATE worktrees SET state = 'removed', deleting = 0, reason = NULL WHERE id = ?1", [id])?;
        Ok(())
    })?;
    outcome(state, id, None)
}

/// Removals a previous Core did not finish are checked again from the start.
pub(crate) fn resume_removals(state: &AppState) {
    let pending: rusqlite::Result<Vec<String>> = read(state, |tx| {
        tx.prepare("SELECT id FROM worktrees WHERE state = 'removing'")?
            .query_map([], |r| r.get(0))?
            .collect()
    });
    for id in pending.unwrap_or_default() {
        if remove(state, &id, None).is_err() {
            eprintln!("Could not take up the removal of a worktree.");
        }
    }
}

// ---- Routes -----------------------------------------------------------------------------------

/// Behind the service's `coreToken` (`task_waits::routes`).
pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/a2a/worktrees", post(ensure_route))
        .route("/a2a/worktrees/{id}", get(read_route))
        .route("/a2a/worktrees/{id}/remove", post(remove_route))
}

async fn run(call: impl FnOnce() -> Result<Value, Refused> + Send + 'static) -> Result<Json<Value>, Refused> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| Refused {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal",
            message: "Core could not finish the request.".to_owned(),
        })?
        .map(Json)
}

async fn ensure_route(
    State(state): State<Arc<AppState>>, body: Result<Json<Ensure>, JsonRejection>,
) -> Result<Json<Value>, Refused> {
    let Json(body) = body.map_err(|_| invalid("The request is not readable."))?;
    run(move || ensure(&state, body)).await
}

async fn remove_route(
    State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>,
    body: Result<Json<Owner>, JsonRejection>,
) -> Result<Json<Value>, Refused> {
    let Json(owner) = body.map_err(|_| invalid("Name the run and the Task."))?;
    run(move || remove(&state, &id, Some(&owner))).await
}

async fn read_route(
    State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<String>,
) -> Result<Json<Value>, Refused> {
    run(move || {
        let record = read(&state, |tx| by_id(tx, &id))?.ok_or_else(|| Refused {
            status: StatusCode::NOT_FOUND,
            code: "worktree_not_found",
            message: "No such worktree.".to_owned(),
        })?;
        Ok(view(&record))
    })
    .await
}
