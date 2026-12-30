//! Work places outside the vault (`docs/task-platform/19-work-places-design.md`): the folders a
//! person registered in `work-places.json`, the checks each use makes of them, `name:rest`
//! resolution, and what a run in a place is refused for.
//!
//! Only an attempt of the Task service, and a later wake of the thread it ran on, may use a place.
//! Every other caller goes through `project_launch::resolve`, which refuses the `:` of the form.

use crate::AppState;
use crate::database_path;
use crate::knowledge::sha256_hex;
use crate::project_launch::{self, PlaceRun, ProjectInput, ProjectLaunch};
use crate::provider::ProviderAdapter;
use crate::worktrees::{self, Owner};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) const FILE_NAME: &str = "work-places.json";

/// **The gate of 19.7.** Core allows no run in a place until the tests it names pass, and T9, T10
/// and T12 belong to later increments. Change this, and only this, to open it.
const RUNS_IN_PLACES_RELEASED: bool = false;

/// Whether a run in a place may start at all. A debug build that is not serving an operational vault
/// can be told to by its tests; a release build cannot.
pub(crate) fn runs_enabled() -> bool {
    RUNS_IN_PLACES_RELEASED || test_switch()
}

/// Also lets the synthetic session provider stand in for Claude.
pub(crate) fn test_switch() -> bool {
    // A debug build can be told to answer as a release build does; nothing tells a release build otherwise.
    let debug_build = cfg!(debug_assertions) && env::var_os("GRIMOIRE_CORE_TEST_AS_RELEASE").is_none();
    let asked = env::var_os("GRIMOIRE_CORE_TEST_PLACE_RUNS").is_some_and(|value| value == "1");
    honoured(debug_build, asked, database_path::operational_vault().is_some())
}

fn honoured(debug_build: bool, asked: bool, operational: bool) -> bool {
    debug_build && asked && !operational
}

/// For the tests of what changes while a start is under way: holds it between what it read and its
/// admission, while the folder named holds a file `hold`.
pub(crate) fn test_pause() {
    test_pause_at("hold");
}

/// Holds at the point named `hold`, saying so in the file `<hold>-reached` (`reached` for `hold`).
pub(crate) fn test_pause_at(hold: &str) {
    if !test_switch() {
        return;
    }
    let Some(folder) = env::var_os("GRIMOIRE_CORE_TEST_PAUSE").map(PathBuf::from) else { return };
    let reached = if hold == "hold" { "reached".to_owned() } else { format!("{hold}-reached") };
    if folder.join(hold).exists() {
        let _ = fs::write(folder.join(reached), "");
        let deadline = Instant::now() + Duration::from_secs(30);
        while folder.join(hold).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Why a run in a place does not start. Nothing weaker is tried instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) code: &'static str,
    pub(crate) message: &'static str,
}

pub(crate) const fn refusal(code: &'static str, message: &'static str) -> Refusal {
    Refusal { code, message }
}

pub(crate) const NOT_ENABLED: Refusal = refusal("places_not_enabled", "This Core does not yet run anything in a work place.");
const NOT_CLAUDE: Refusal = refusal("place_not_supported", "Only Claude can run in a work place.");
pub(crate) const OLD_WORKER: Refusal =
    refusal("place_not_supported", "The Claude worker does not say that it applies the settings of a work place.");
pub(crate) const HAS_RULES: Refusal = refusal(
    "folder_rules_not_applicable",
    "The role's deny and ask rules are written against the vault and are not applied in a work place.",
);
pub(crate) const CHANGED: Refusal = refusal("place_changed", "The place changed; a person approves again.");
/// The thread was bound to a place, or to another, while its start was under way: read again.
pub(crate) const BINDING_CHANGED: &str = "place_binding_changed";
pub(crate) const UNAVAILABLE: Refusal = refusal("working_folder_unavailable", "The working folder is not available.");

/// A refusal at admission that trying again would not change.
pub(crate) fn ends_a_start(code: &str) -> bool {
    [CHANGED.code, HAS_RULES.code, worktrees::OTHER_TASK.code, worktrees::REMOVING.code, crate::ceiling::NOT_ENFORCED]
        .contains(&code)
}

/// Whether a folder is written in the form of a place. `:` is a valid file name character elsewhere,
/// so the form exists on Windows only.
pub(crate) fn is_place_folder(folder: &str) -> bool {
    cfg!(windows) && folder.contains(':')
}

/// The name before the `:`, of a folder in the form of a place.
pub(crate) fn name_of(folder: &str) -> Option<&str> {
    is_place_folder(folder).then(|| folder.split_once(':').map(|(name, _)| name))?
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Place {
    pub(crate) name: String,
    /// Canonical.
    pub(crate) path: PathBuf,
    pub(crate) project_settings: bool,
    pub(crate) reference: String,
    /// Canonical as far as it exists. Where Core makes the worktrees of the place.
    #[serde(skip)]
    pub(crate) worktrees: PathBuf,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct Ignored {
    /// `None` when the file itself cannot be used.
    pub(crate) name: Option<String>,
    pub(crate) reason: &'static str,
}

#[derive(Debug, Default)]
pub(crate) struct Listing {
    pub(crate) places: Vec<Place>,
    pub(crate) ignored: Vec<Ignored>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    places: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    name: String,
    path: String,
    #[serde(default)]
    project_settings: bool,
    worktrees: Option<String>,
}

/// What no place may be, hold or lie in.
struct Guards {
    /// `None` when it cannot be told; then no entry is usable.
    home: Option<PathBuf>,
    forbidden: Vec<(&'static str, PathBuf)>,
}

pub(crate) struct Places {
    directory: PathBuf,
}

impl Places {
    pub(crate) fn new(directory: &Path) -> Self {
        Self { directory: directory.to_path_buf() }
    }

    /// Read and checked afresh each time: the person edits the file while Core runs.
    pub(crate) fn read(&self) -> Listing {
        read(&self.directory.join(FILE_NAME), &self.guards())
    }

    /// Every folder the file names, as written there, also by an entry that cannot be used: for
    /// what must not be quoted, never for where a run may start.
    pub(crate) fn named_folders(&self) -> Vec<PathBuf> {
        let text = fs::read_to_string(self.directory.join(FILE_NAME)).unwrap_or_default();
        serde_json::from_str::<File>(text.trim_start_matches('\u{feff}'))
            .map(|file| file.places)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|entry| [Some(entry.path), entry.worktrees])
            .flatten()
            .map(PathBuf::from)
            // A relative one would take ordinary words out of every text.
            .filter(|path| path.is_absolute())
            .collect()
    }

    fn guards(&self) -> Guards {
        let variable = |name: &str| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let home = variable("USERPROFILE");
        let mut forbidden = vec![("overlaps_core_data", self.directory.clone())];
        let installed = |path: Option<PathBuf>, levels: usize| {
            path.and_then(|path| path.ancestors().nth(levels).map(Path::to_path_buf))
        };
        forbidden.extend(
            [
                installed(env::current_exe().ok(), 1),
                // `<installation>/scripts/<worker>`.
                installed(variable("GRIMOIRE_CORE_CLAUDE_WORKER"), 2),
                installed(variable("GRIMOIRE_CORE_TOOLS_SCRIPT"), 1),
            ]
            .into_iter()
            .flatten()
            .map(|path| ("overlaps_installation", path)),
        );
        forbidden.extend(self.task_service_data().map(|path| ("overlaps_task_service_data", path)));
        forbidden.extend(
            [variable("LOCALAPPDATA"), variable("APPDATA"), home.as_ref().map(|home| home.join("AppData"))]
                .into_iter()
                .flatten()
                .map(|path| ("overlaps_application_data", path)),
        );
        forbidden.extend(
            [
                database_path::operational_vault(),
                database_path::resolve_isolated_vault_root(),
                variable("GRIMOIRE_CORE_WORK_DIR"),
                variable("GRIMOIRE_CORE_VAULT_ROOT"),
            ]
            .into_iter()
            .flatten()
            .map(|path| ("overlaps_vault", path)),
        );
        Guards { home, forbidden }
    }

    /// Where the service says it keeps its data, if its configuration says. The default is under the
    /// person's application data, which is refused anyway.
    fn task_service_data(&self) -> Option<PathBuf> {
        let text = fs::read_to_string(self.directory.join(crate::task_service::FILE_NAME)).ok()?;
        let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        value["dataDir"].as_str().map(PathBuf::from)
    }

    /// The place and the rest of the path that `folder` names, when a run may start there. The
    /// reference is not compared here: the caller does that in the transaction that admits the run.
    pub(crate) fn find(
        &self, folder: &str, adapter: Option<&dyn ProviderAdapter>, has_rules: bool,
    ) -> Result<Found, Refusal> {
        let (name, rest) = folder.split_once(':').ok_or(UNAVAILABLE)?;
        let (name, worktree) = match name.split_once('@') {
            Some((name, id)) => (name, Some(id.to_owned())),
            None => (name, None),
        };
        if !runs_enabled() {
            return Err(NOT_ENABLED);
        }
        if !adapter.is_some_and(ProviderAdapter::runs_in_places) {
            return Err(NOT_CLAUDE);
        }
        if has_rules {
            return Err(HAS_RULES);
        }
        let place = self.read().places.into_iter().find(|place| place.name == name).ok_or(UNAVAILABLE)?;
        let root = place.path.clone();
        Ok(Found { place, rest: rest.to_owned(), worktree, root })
    }

    /// Why a start may not be admitted, asked in the transaction that creates its run: `read` is the
    /// thread's binding as the start read it, `launch` what it resolved, `approved` the reference the
    /// person approved. What changed since is not run on.
    pub(crate) fn refused_at_admission(
        &self, tx: &Transaction<'_>, thread: &str, read: Option<&Binding>, launch: Option<&ProjectLaunch>,
        approved: Option<&str>, owner: Option<&Owner>, agent_id: &str,
    ) -> rusqlite::Result<Option<&'static str>> {
        if binding(tx, thread)?.as_ref() != read {
            return Ok(Some(BINDING_CHANGED));
        }
        let Some(run) = launch.and_then(|launch| launch.place.as_ref()) else { return Ok(None) };
        let unchanged = approved == Some(run.reference.as_str())
            && self.read().places.iter().any(|place| place.name == run.name && place.reference == run.reference);
        if !unchanged {
            return Ok(Some(CHANGED.code));
        }
        // A removal marked it since it was looked at, or it was never this Task's.
        if let Some(id) = &run.worktree
            && let Err(refused) = worktrees::admitted(tx, id, &run.name, &run.reference, owner)?
        {
            return Ok(Some(refused.code));
        }
        // Rules can be published while the worker is asked what it applies.
        Ok(crate::attempts::has_folder_rules(tx, agent_id)?.then_some(HAS_RULES.code))
    }
}

pub(crate) struct Found {
    pub(crate) place: Place,
    /// Below the place: `.` or a relative path with forward slashes.
    pub(crate) rest: String,
    /// The worktree named, which the caller asks `worktrees::admitted` about and roots this in.
    pub(crate) worktree: Option<String>,
    /// The place, or the worktree of it.
    pub(crate) root: PathBuf,
}

impl Found {
    /// What to make below the place, where the folder is missing and may be made.
    pub(crate) fn missing(&self) -> Option<ProjectInput> {
        let input = plain_input(&self.rest);
        project_launch::can_create_working_folder(&input, &self.root).then_some(input)
    }

    /// The launch of a run in the folder, which exists.
    pub(crate) fn launch(&self) -> Option<ProjectLaunch> {
        let working_dir = if self.rest == "." {
            self.root.clone()
        } else {
            project_launch::resolve(&plain_input(&self.rest), &self.root)?.working_dir
        };
        Some(ProjectLaunch {
            root: self.root.clone(),
            working_dir,
            additional_dirs: Vec::new(),
            deny: Vec::new(),
            ask: Vec::new(),
            root_marker: None,
            place: Some(PlaceRun {
                name: self.place.name.clone(),
                reference: self.place.reference.clone(),
                project_settings: self.place.project_settings,
                worktree: self.worktree.clone(),
            }),
        })
    }
}

fn plain_input(folder: &str) -> ProjectInput {
    ProjectInput {
        working_folder: folder.to_owned(),
        additional_folders: Vec::new(),
        deny: Vec::new(),
        ask: Vec::new(),
        root_marker: None,
    }
}

/// Whether a worker process of the provider says that it applies the settings of a place. Asked of a
/// process of its own, before anything is created; the session that runs the turn is asked again.
pub(crate) fn worker_declares(adapter: &dyn ProviderAdapter, worktrees: bool) -> bool {
    let Some(Ok(session)) = adapter.open_session(None) else { return false };
    let declares = session.declares_places(worktrees);
    session.close();
    declares
}

/// The folder a wake of a thread in a place works in, or why it does not start. The caller asks again
/// in the transaction that creates the run (`Places::refused_at_admission`).
pub(crate) fn start(
    state: &AppState, provider_id: &str, folder: &str, agent_id: &str, owner: Option<&Owner>,
) -> rusqlite::Result<Result<ProjectLaunch, Refusal>> {
    let has_rules = state.runs.with_transaction(|tx| {
        Ok::<_, rusqlite::Error>((crate::attempts::has_folder_rules(tx, agent_id)?, Vec::new()))
    })?;
    let adapter = state.providers.get_adapter(provider_id);
    let mut found = match state.places.find(folder, adapter.as_deref(), has_rules) {
        Ok(found) => found,
        Err(refused) => return Ok(Err(refused)),
    };
    if let Some(id) = &found.worktree {
        let root = state.runs.with_transaction(|tx| {
            let root = worktrees::admitted(tx, id, &found.place.name, &found.place.reference, owner)?;
            Ok::<_, rusqlite::Error>((root, Vec::new()))
        })?;
        match root {
            Ok(root) => found.root = root,
            Err(refused) => return Ok(Err(refused)),
        }
    }
    let Some(launch) = found.launch() else { return Ok(Err(UNAVAILABLE)) };
    if !adapter.as_deref().is_some_and(|adapter| worker_declares(adapter, found.worktree.is_some())) {
        return Ok(Err(OLD_WORKER));
    }
    Ok(Ok(launch))
}

// ---- Which threads work in a place ------------------------------------------------------------

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_places (
            thread_id TEXT PRIMARY KEY NOT NULL,
            place TEXT NOT NULL,
            task_id TEXT NOT NULL
        );",
    )
}

/// The attempt whose place, folder and reference every later start of the thread is held to.
#[derive(PartialEq, Eq)]
pub(crate) struct Binding {
    pub(crate) place: String,
    pub(crate) task_id: String,
}

pub(crate) fn binding(tx: &Transaction<'_>, thread: &str) -> rusqlite::Result<Option<Binding>> {
    tx.query_row("SELECT place, task_id FROM thread_places WHERE thread_id = ?1", [thread], |r| {
        Ok(Binding { place: r.get(0)?, task_id: r.get(1)? })
    })
    .optional()
}

pub(crate) fn bind(tx: &Transaction<'_>, thread: &str, place: &str, task_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO thread_places (thread_id, place, task_id) VALUES (?1, ?2, ?3)
         ON CONFLICT (thread_id) DO UPDATE SET place = ?2, task_id = ?3",
        params![thread, place, task_id],
    )?;
    Ok(())
}

// ---- Reading the file -------------------------------------------------------------------------

/// A folder of an entry: canonical where that could be found, else as written.
#[derive(Clone)]
struct Folder {
    path: PathBuf,
    problem: Option<&'static str>,
}

fn read(file: &Path, guards: &Guards) -> Listing {
    let unusable = || Listing { places: Vec::new(), ignored: vec![Ignored { name: None, reason: "file_not_usable" }] };
    // Elsewhere `:` is a valid file name character.
    if !cfg!(windows) {
        return Listing::default();
    }
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Listing::default(),
        Err(_) => return unusable(),
    };
    let Ok(parsed) = serde_json::from_str::<File>(text.trim_start_matches('\u{feff}')) else {
        return unusable();
    };
    let folders: Vec<(Folder, Folder)> = parsed
        .places
        .iter()
        .map(|entry| {
            let path = existing_folder(&entry.path);
            let worktrees = match &entry.worktrees {
                Some(written) => planned_folder(written),
                None => sibling_worktrees(&path),
            };
            (path, worktrees)
        })
        .collect();
    let mut listing = Listing::default();
    for (index, (entry, (path, worktrees))) in parsed.places.iter().zip(&folders).enumerate() {
        let others = || parsed.places.iter().zip(&folders).enumerate().filter(move |(other, _)| *other != index);
        let reason = if !valid_name(&entry.name) {
            Some("name_invalid")
        } else if others().any(|(_, (other, _))| other.name == entry.name) {
            Some("duplicate_name")
        } else if others().any(|(_, (_, (other_path, other_worktrees)))| {
            [path, worktrees]
                .iter()
                .any(|own| [other_path, other_worktrees].iter().any(|theirs| overlaps(&own.path, &theirs.path)))
        }) {
            Some("overlaps_another_entry")
        } else if let Some(problem) = path.problem.or_else(|| guarded(&path.path, guards)) {
            Some(problem)
        } else if let Some(problem) = worktrees.problem.or_else(|| guarded(&worktrees.path, guards)) {
            Some(problem)
        } else if overlaps(&path.path, &worktrees.path) {
            Some("worktrees_overlap_own_path")
        } else {
            None
        };
        match reason {
            Some(reason) => listing.ignored.push(Ignored { name: Some(entry.name.clone()), reason }),
            None => listing.places.push(Place {
                name: entry.name.clone(),
                path: path.path.clone(),
                project_settings: entry.project_settings,
                reference: reference(&entry.name, &path.path, entry.project_settings, &worktrees.path),
                worktrees: worktrees.path.clone(),
            }),
        }
    }
    listing
}

fn valid_name(name: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    name.len() <= 32
        && name.bytes().next().is_some_and(plain)
        && name.bytes().all(|byte| plain(byte) || byte == b'-')
}

/// The binding of an approval: a different name, folder, setting or worktree folder is another grant.
fn reference(name: &str, path: &Path, project_settings: bool, worktrees: &Path) -> String {
    sha256_hex(json!([name, lower(path), project_settings, lower(worktrees)]).to_string().as_bytes())
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Equal, or one holding the other, without case.
fn overlaps(a: &Path, b: &Path) -> bool {
    let (a, b) = (PathBuf::from(lower(a)), PathBuf::from(lower(b)));
    a.starts_with(&b) || b.starts_with(&a)
}

fn guarded(folder: &Path, guards: &Guards) -> Option<&'static str> {
    if folder.parent().is_none() {
        return Some("drive_root");
    }
    let Some(home) = &guards.home else { return Some("home_folder_unknown") };
    if PathBuf::from(lower(&canonical_of(home))).starts_with(lower(folder)) {
        return Some("home_folder");
    }
    guards
        .forbidden
        .iter()
        .find(|(_, forbidden)| overlaps(folder, &canonical_of(forbidden)))
        .map(|(reason, _)| *reason)
}

/// Canonical as far as it exists, without the `\\?\` form.
fn canonical_of(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(canonical) = fs::canonicalize(ancestor) {
            let canonical = without_prefix(&canonical);
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => canonical.join(rest),
                _ => canonical,
            };
        }
    }
    path.to_path_buf()
}

fn without_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

/// The written path with one kind of separator, when it is an absolute path of a local drive.
fn written(text: &str) -> Result<PathBuf, &'static str> {
    let mut text = text.replace('/', "\\");
    if text.starts_with(r"\\") {
        return Err("not_local");
    }
    while text.len() > 3 && text.ends_with('\\') {
        text.pop();
    }
    let path = PathBuf::from(text);
    if database_path::is_local_absolute(&path) { Ok(path) } else { Err("not_absolute") }
}

/// The canonical form of an existing directory, or why what was written cannot be used.
fn canonical_directory(path: &Path) -> Result<PathBuf, &'static str> {
    let metadata = fs::metadata(path).map_err(|_| "path_missing")?;
    if !metadata.is_dir() {
        return Err("not_a_directory");
    }
    let canonical = fs::canonicalize(path).map_err(|_| "path_missing")?;
    if canonical.to_string_lossy().starts_with(r"\\?\UNC\") {
        return Err("not_local");
    }
    let canonical = without_prefix(&canonical);
    if lower(&canonical) != lower(path) {
        return Err("passes_through_a_link");
    }
    Ok(canonical)
}

fn existing_folder(text: &str) -> Folder {
    let path = match written(text) {
        Ok(path) => path,
        Err(problem) => return Folder { path: PathBuf::from(text), problem: Some(problem) },
    };
    match canonical_directory(&path) {
        Ok(path) => Folder { path, problem: None },
        Err(problem) => Folder { path: canonical_of(&path), problem: Some(problem) },
    }
}

/// An existing directory that is where it says it is: no part of the path is a link or junction.
pub(crate) fn is_unlinked_folder(path: &Path) -> bool {
    canonical_directory(path).is_ok()
}

/// A folder that need not exist yet, checked from its nearest existing parent.
fn planned_folder(text: &str) -> Folder {
    let path = match written(text) {
        Ok(path) => path,
        Err(_) => return Folder { path: PathBuf::from(text), problem: Some("worktrees_not_usable") },
    };
    let existing = path.ancestors().find(|ancestor| fs::symlink_metadata(ancestor).is_ok());
    let found = existing.ok_or("worktrees_not_usable").and_then(|existing| {
        let canonical = canonical_directory(existing).map_err(|problem| match problem {
            "passes_through_a_link" => "worktrees_pass_through_a_link",
            "not_a_directory" => "worktrees_not_a_directory",
            _ => "worktrees_not_usable",
        })?;
        Ok(match path.strip_prefix(existing) {
            Ok(rest) if !rest.as_os_str().is_empty() => canonical.join(rest),
            _ => canonical,
        })
    });
    match found {
        Ok(path) => Folder { path, problem: None },
        Err(problem) => Folder { path: canonical_of(&path), problem: Some(problem) },
    }
}

/// `<repository folder>.worktrees` beside the place.
fn sibling_worktrees(place: &Folder) -> Folder {
    match (place.path.parent(), place.path.file_name()) {
        (Some(parent), Some(name)) if place.problem.is_none() => {
            let mut name = name.to_os_string();
            name.push(".worktrees");
            planned_folder(&parent.join(name).to_string_lossy())
        }
        // The place's own problem is what is reported.
        _ => place.clone(),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    struct Sandbox(PathBuf);

    impl Drop for Sandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Sandbox {
        fn new(label: &str) -> Self {
            let base = env::temp_dir().join(format!("grimoire-places-{label}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(&base).unwrap();
            Self(without_prefix(&fs::canonicalize(base).unwrap()))
        }

        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn guards(&self) -> Guards {
            Guards {
                home: Some(self.dir("people/me")),
                forbidden: vec![
                    ("overlaps_vault", self.dir("vault")),
                    ("overlaps_core_data", self.dir("data")),
                    ("overlaps_installation", self.dir("install")),
                    ("overlaps_task_service_data", self.dir("service")),
                    ("overlaps_application_data", self.dir("appdata")),
                ],
            }
        }

        fn read(&self, places: serde_json::Value) -> Listing {
            let file = self.0.join(FILE_NAME);
            fs::write(&file, json!({ "places": places }).to_string()).unwrap();
            read(&file, &self.guards())
        }
    }

    fn junction(link: &Path, target: &Path) {
        // `cmd` reads a forward slash as a switch.
        let plain = |path: &Path| path.to_string_lossy().replace('/', "\\");
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(plain(link))
            .arg(plain(target))
            .output()
            .unwrap()
            .status
            .success());
    }

    fn entry(name: &str, path: &Path) -> serde_json::Value {
        json!({ "name": name, "path": path })
    }

    fn reasons(listing: &Listing) -> Vec<(&str, &str)> {
        listing.ignored.iter().map(|i| (i.name.as_deref().unwrap_or("-"), i.reason)).collect()
    }

    #[test]
    fn only_a_debug_build_that_serves_no_operational_vault_can_be_told_to_run_in_places() {
        assert!(honoured(true, true, false));
        for (debug_build, asked, operational) in [(false, true, false), (true, false, false), (true, true, true)] {
            assert!(!honoured(debug_build, asked, operational), "{debug_build} {asked} {operational}");
        }
    }

    #[test]
    fn a_usable_entry_is_listed_with_its_canonical_path_and_a_reference() {
        let sandbox = Sandbox::new("usable");
        let repo = sandbox.dir("repos/one");
        let written = repo.to_string_lossy().replace('\\', "/").to_uppercase() + "/";
        let listing = sandbox.read(json!([{ "name": "one", "path": written }]));
        assert_eq!(reasons(&listing), []);
        assert_eq!(listing.places[0].path, repo);
        assert!(!listing.places[0].project_settings);
        assert_eq!(listing.places[0].reference.len(), 64);
    }

    #[test]
    fn no_file_means_no_places_and_an_unreadable_one_gives_none() {
        let sandbox = Sandbox::new("file");
        let file = sandbox.0.join(FILE_NAME);
        let listing = read(&file, &sandbox.guards());
        assert!(listing.places.is_empty() && listing.ignored.is_empty());
        let repo = sandbox.dir("repos/one");
        for text in [
            "not json".to_owned(),
            json!({ "places": [{ "name": "one", "path": repo, "trusted": true }] }).to_string(),
            json!({ "places": [], "extra": 1 }).to_string(),
        ] {
            fs::write(&file, &text).unwrap();
            let listing = read(&file, &sandbox.guards());
            assert!(listing.places.is_empty(), "{text}");
            assert_eq!(reasons(&listing), [("-", "file_not_usable")], "{text}");
        }
    }

    #[test]
    fn each_entry_that_may_not_be_used_is_reported_with_its_reason() {
        let sandbox = Sandbox::new("ignored");
        sandbox.guards();
        let good = sandbox.dir("repos/good");
        fs::write(sandbox.0.join("repos/file"), "").unwrap();
        let target = sandbox.dir("targets/real");
        junction(&sandbox.0.join("repos/junction"), &target);
        fs::create_dir_all(target.join("inner")).unwrap();
        let drive = good.ancestors().last().unwrap().to_path_buf();
        let cases = [
            ("Bad", sandbox.dir("repos/bad-name"), "name_invalid"),
            ("-bad", sandbox.dir("repos/bad-dash"), "name_invalid"),
            ("missing", sandbox.0.join("repos/nothing"), "path_missing"),
            ("file", sandbox.0.join("repos/file"), "not_a_directory"),
            ("junction", sandbox.0.join("repos/junction"), "passes_through_a_link"),
            ("relative", PathBuf::from("repos\\good"), "not_absolute"),
            ("unc", PathBuf::from(r"\\server\share\repo"), "not_local"),
            ("home", sandbox.dir("people/me"), "home_folder"),
            ("above-home", sandbox.dir("people"), "home_folder"),
            ("vault", sandbox.dir("vault"), "overlaps_vault"),
            ("in-vault", sandbox.dir("vault/sub"), "overlaps_vault"),
            ("data", sandbox.dir("data/x"), "overlaps_core_data"),
            ("install", sandbox.dir("install/x"), "overlaps_installation"),
            ("service", sandbox.dir("service"), "overlaps_task_service_data"),
            ("appdata", sandbox.dir("appdata/x"), "overlaps_application_data"),
        ];
        // One at a time, so that none is dropped for overlapping another.
        for (name, path, reason) in cases {
            let listing = sandbox.read(json!([entry(name, &path)]));
            assert!(listing.places.is_empty(), "{name}");
            assert_eq!(reasons(&listing), [(name, reason)]);
        }
        let listing = sandbox.read(json!([entry("drive", &drive)]));
        assert_eq!(reasons(&listing), [("drive", "drive_root")]);
    }

    #[test]
    fn a_duplicate_name_and_overlapping_folders_drop_every_entry_involved() {
        let sandbox = Sandbox::new("overlap");
        let (a, b, c) = (sandbox.dir("repos/a"), sandbox.dir("repos/b"), sandbox.dir("repos/c"));
        let listing = sandbox.read(json!([entry("same", &a), entry("same", &b), entry("alone", &c)]));
        assert_eq!(reasons(&listing), [("same", "duplicate_name"), ("same", "duplicate_name")]);
        assert_eq!(listing.places.len(), 1);

        let inside = sandbox.dir("repos/a/inside");
        for other in [a.clone(), inside, a.parent().unwrap().to_path_buf(), sandbox.0.join("repos/a.worktrees")] {
            fs::create_dir_all(&other).unwrap();
            let listing = sandbox.read(json!([entry("one", &a), entry("two", &other)]));
            assert!(listing.places.is_empty(), "{other:?}: {listing:?}");
            assert!(listing.ignored.iter().all(|i| i.reason == "overlaps_another_entry"), "{other:?}");
        }
        // The worktree folder one entry names is a folder of it too.
        let listing = sandbox.read(json!([{ "name": "one", "path": a, "worktrees": b }, entry("two", &b)]));
        assert_eq!(reasons(&listing), [("one", "overlaps_another_entry"), ("two", "overlaps_another_entry")]);
    }

    #[test]
    fn the_worktree_folder_is_checked_like_the_path_and_is_part_of_the_reference() {
        let sandbox = Sandbox::new("worktrees");
        let repo = sandbox.dir("repos/a");
        let target = sandbox.dir("targets/t");
        junction(&sandbox.0.join("repos/linked"), &target);
        fs::write(sandbox.0.join("repos/file"), "").unwrap();
        let with = |worktrees: PathBuf| sandbox.read(json!([{ "name": "a", "path": repo, "worktrees": worktrees }]));
        for (worktrees, reason) in [
            (repo.clone(), "worktrees_overlap_own_path"),
            (repo.join("trees"), "worktrees_overlap_own_path"),
            (sandbox.0.join("repos"), "worktrees_overlap_own_path"),
            (sandbox.0.join("repos/linked/trees"), "worktrees_pass_through_a_link"),
            (sandbox.0.join("repos/file"), "worktrees_not_a_directory"),
            (PathBuf::from("trees"), "worktrees_not_usable"),
            (sandbox.dir("vault").join("trees"), "overlaps_vault"),
        ] {
            assert_eq!(reasons(&with(worktrees.clone())), [("a", reason)], "{worktrees:?}");
        }
        // It need not exist.
        let named = with(sandbox.0.join("elsewhere/trees"));
        assert_eq!(reasons(&named), []);
        let by_default = sandbox.read(json!([entry("a", &repo)]));
        let written_out = with(sandbox.0.join("repos/a.worktrees"));
        assert_eq!(by_default.places[0].reference, written_out.places[0].reference);
        assert_ne!(by_default.places[0].reference, named.places[0].reference);
    }

    #[test]
    fn the_reference_changes_with_the_path_and_the_setting_and_only_with_them() {
        let sandbox = Sandbox::new("reference");
        let (a, b) = (sandbox.dir("repos/a"), sandbox.dir("repos/b"));
        let of = |name: &str, path: &Path, trusted: bool| {
            sandbox.read(json!([{ "name": name, "path": path, "projectSettings": trusted }])).places[0].reference.clone()
        };
        let first = of("a", &a, false);
        assert_eq!(first, of("a", &PathBuf::from(a.to_string_lossy().to_uppercase()), false));
        for other in [of("a", &b, false), of("a", &a, true), of("b", &a, false)] {
            assert_ne!(first, other);
        }
    }

    #[test]
    fn a_rest_that_leaves_the_place_is_refused() {
        let sandbox = Sandbox::new("rest");
        let repo = sandbox.dir("repos/a");
        sandbox.dir("repos/a/packages/web");
        let outside = sandbox.dir("targets/out");
        junction(&repo.join("out"), &outside);
        let place = sandbox.read(json!([entry("a", &repo)])).places.remove(0);
        let at = |rest: &str| Found { place: place.clone(), rest: rest.to_owned(), worktree: None, root: place.path.clone() };
        assert_eq!(at(".").launch().unwrap().working_dir, repo);
        assert_eq!(at("packages/web").launch().unwrap().working_dir, repo.join("packages").join("web"));
        for rest in ["..", "packages/../..", "/packages", "C:/Windows", "", "packages\\web", "out", "out/deeper"] {
            assert!(at(rest).launch().is_none(), "{rest:?}");
            assert!(at(rest).missing().is_none(), "{rest:?} would be made");
        }
        assert!(at("new/folder").launch().is_none());
        assert!(at("new/folder").missing().is_some());
    }
}
