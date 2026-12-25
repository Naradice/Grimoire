//! Where a run of a project's thread works, inside the folder Core serves, and
//! what the vault root still forbids there.

use crate::database_path;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const MAX_FOLDERS: usize = 32;
const MAX_RULES: usize = 512;
const MAX_TEXT: usize = 1024;

/// What a client asks for. Folders are relative to the root, with forward slashes.
#[derive(Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProjectInput {
    pub working_folder: String,
    #[serde(default)]
    pub additional_folders: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    /// What marks the root for a CLI that stops looking upwards at such an entry.
    pub root_marker: Option<String>,
}

#[derive(Clone, Debug, Hash)]
pub(crate) struct ProjectLaunch {
    pub root: PathBuf,
    pub working_dir: PathBuf,
    pub additional_dirs: Vec<PathBuf>,
    pub deny: Vec<String>,
    pub ask: Vec<String>,
    pub root_marker: Option<String>,
    /// Set for a run in a work place, whose `root` is the place (`work_places`).
    pub place: Option<PlaceRun>,
}

/// The work place a run is in, and what the person approved of it.
#[derive(Clone, Debug, Hash)]
pub(crate) struct PlaceRun {
    pub name: String,
    pub reference: String,
    pub project_settings: bool,
    /// The worktree of the place the run is in, which is then its root.
    pub worktree: Option<String>,
}

impl PlaceRun {
    /// The place as a folder of it is written before the `:`.
    pub(crate) fn written(&self) -> String {
        match &self.worktree {
            Some(id) => format!("{}@{id}", self.name),
            None => self.name.clone(),
        }
    }
}

impl ProjectLaunch {
    /// The fields the Claude worker reads from a turn.
    pub(crate) fn add_to_frame(&self, frame: &mut Value) {
        // A place adds nothing of the vault: no root to read instructions from and no rules.
        if let Some(place) = &self.place {
            frame["place"] = json!({ "projectSettings": place.project_settings });
            return;
        }
        frame["vaultRoot"] = json!(self.root);
        frame["additionalDirectories"] = json!(self.additional_dirs);
        frame["permissionRules"] = json!({ "deny": self.deny, "ask": self.ask });
    }
}

/// `None` when anything asked for cannot be given: a run is never moved to the
/// root in silence.
pub(crate) fn resolve(input: &ProjectInput, root: &Path) -> Option<ProjectLaunch> {
    if !usable(input) {
        return None;
    }
    let additional_dirs = input
        .additional_folders
        .iter()
        .map(|folder| folder_inside(root, folder))
        .collect::<Option<Vec<_>>>()?;
    Some(ProjectLaunch {
        root: root.to_path_buf(),
        working_dir: folder_inside(root, &input.working_folder)?,
        additional_dirs,
        deny: input.deny.clone(),
        ask: input.ask.clone(),
        root_marker: input.root_marker.clone(),
        place: None,
    })
}

/// Everything about the request that does not depend on the disk.
fn usable(input: &ProjectInput) -> bool {
    let plain = |text: &String| {
        !text.is_empty() && text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
    };
    !(input.additional_folders.len() > MAX_FOLDERS
        || input.deny.len() + input.ask.len() > MAX_RULES
        || !input.deny.iter().chain(&input.ask).all(plain)
        || !input.root_marker.iter().all(|marker| {
            plain(marker) && database_path::is_valid_relative_component(marker)
        }))
}

/// Whether the working folder of `input` is missing and may be made: see [`create_working_folder`].
pub(crate) fn can_create_working_folder(input: &ProjectInput, root: &Path) -> bool {
    usable(input) && input.additional_folders.is_empty() && missing(root, &input.working_folder).is_some()
}

/// Makes what is missing of the working folder, one level at a time so that no level is made through a link
/// that was not looked at. Only below `root`, never over a file, and never in or below a folder whose name
/// starts with `.`, where the vault keeps what Grimoire, Obsidian and the providers act on.
pub(crate) fn create_working_folder(input: &ProjectInput, root: &Path) -> bool {
    if !can_create_working_folder(input, root) {
        return false;
    }
    let Some((mut folder, names)) = missing(root, &input.working_folder) else {
        return false;
    };
    for name in names {
        folder.push(name);
        if fs::create_dir(&folder).is_err() && !folder.is_dir() {
            return false;
        }
    }
    folder_inside(root, &input.working_folder).is_some()
}

/// The part of `relative` that exists and the names still to make, when they may be made. What exists is
/// judged where it really is, after links are followed.
fn missing<'a>(root: &Path, relative: &'a str) -> Option<(PathBuf, Vec<&'a str>)> {
    if relative.len() > MAX_TEXT {
        return None;
    }
    let names: Vec<&str> = relative.split('/').collect();
    if names.iter().any(|name| {
        name.starts_with('.') || name.contains('\\') || !database_path::is_valid_relative_component(name)
    }) {
        return None;
    }
    let mut folder = root.to_path_buf();
    let mut existing = 0;
    for name in &names {
        let next = folder.join(name);
        match fs::symlink_metadata(&next) {
            Ok(_) => folder = next,
            Err(error) if error.kind() == ErrorKind::NotFound => break,
            Err(_) => return None,
        }
        existing += 1;
    }
    // A link that leads nowhere does not resolve, and is not made into a folder.
    let canonical = fs::canonicalize(&folder).ok()?;
    let canonical_root = fs::canonicalize(root).ok()?;
    let below = canonical.strip_prefix(&canonical_root).ok()?;
    let hidden = below.components().any(|part| part.as_os_str().to_string_lossy().starts_with('.'));
    (canonical.is_dir() && !hidden).then(|| (folder, names[existing..].to_vec()))
}

/// An existing folder below `root`, also after links are followed. Its attributes
/// are not inspected: a synchronised folder can hold reparse points.
fn folder_inside(root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.len() > MAX_TEXT {
        return None;
    }
    let mut folder = root.to_path_buf();
    for component in relative.split('/') {
        if component == ".." || component.contains('\\') || !database_path::is_valid_relative_component(component) {
            return None;
        }
        folder.push(component);
    }
    let canonical = fs::canonicalize(&folder).ok()?;
    let canonical_root = fs::canonicalize(root).ok()?;
    (canonical.is_dir() && canonical.starts_with(&canonical_root)).then_some(folder)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(folder: &str) -> ProjectInput {
        ProjectInput {
            working_folder: folder.to_owned(),
            additional_folders: Vec::new(),
            deny: Vec::new(),
            ask: Vec::new(),
            root_marker: None,
        }
    }

    #[test]
    fn a_folder_below_the_root_is_the_working_directory() {
        let root = std::env::temp_dir().join(format!("grimoire-project-{}", std::process::id()));
        fs::create_dir_all(root.join("Development").join("finance")).unwrap();
        fs::write(root.join("note.md"), "").unwrap();

        let launch = resolve(&input("Development/finance"), &root).unwrap();
        assert_eq!(launch.working_dir, root.join("Development").join("finance"));

        for refused in ["", ".", "..", "Development/..", "../x", "/Development", "Development\\finance",
            "Development/missing", "note.md", "C:/Windows"]
        {
            assert!(resolve(&input(refused), &root).is_none(), "{refused:?} was accepted");
        }
        let mut wider = input("Development");
        wider.additional_folders = vec!["..".to_owned()];
        assert!(resolve(&wider, &root).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    fn link(link: &Path, target: &Path) {
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success());
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn a_missing_working_folder_is_made_below_the_root_and_nowhere_else() {
        let base = std::env::temp_dir().join(format!("grimoire-make-folder-{}", std::process::id()));
        let (root, outside) = (base.join("vault"), base.join("outside"));
        for folder in [root.join("Development"), root.join(".grimoire"), outside.clone(), base.join("gone")] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(root.join("note.md"), "").unwrap();
        link(&root.join("out"), &outside);
        link(&root.join("hidden"), &root.join(".grimoire"));
        link(&root.join("dangling"), &base.join("gone"));
        fs::remove_dir(base.join("gone")).unwrap();
        link(&root.join("alias"), &root.join("Development"));

        for folder in ["Development/new/deeper", "alias/through", "新しい/フォルダ"] {
            assert!(create_working_folder(&input(folder), &root), "{folder:?} was not made");
            assert!(resolve(&input(folder), &root).is_some());
        }
        assert!(root.join("Development").join("through").is_dir());

        let absolute = outside.join("abs").to_string_lossy().replace('\\', "/");
        for refused in ["", ".", "..", "../outside/x", "Development/../../outside/x", "new/../x", "/x", absolute.as_str(),
            "x\\y", "note.md", "note.md/x", "out", "out/x", "out/x/y", "hidden/x", "dangling", "dangling/x",
            ".grimoire/x", ".obsidian", "Development/.git/x", "a//b"]
        {
            assert!(!create_working_folder(&input(refused), &root), "{refused:?} was accepted");
        }
        let entries = |folder: &Path| fs::read_dir(folder).unwrap().count();
        assert_eq!(entries(&outside), 0);
        assert_eq!(entries(&root.join(".grimoire")), 0);
        for escaped in [base.join("gone"), base.join("x"), root.join("x"), root.join("new"), root.join("a"),
            root.join(".obsidian"), root.join("Development").join(".git")]
        {
            assert!(!escaped.exists(), "{escaped:?} was made");
        }
        // The links are removed as links, before what they lead to.
        for name in ["out", "hidden", "dangling", "alias"] {
            fs::remove_dir(root.join(name)).or_else(|_| fs::remove_file(root.join(name))).unwrap();
        }
        fs::remove_dir_all(&base).unwrap();
    }
}
