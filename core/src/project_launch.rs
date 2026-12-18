//! Where a run of a project's thread works, inside the folder Core serves, and
//! what the vault root still forbids there.

use crate::database_path;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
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
}

impl ProjectLaunch {
    /// The fields the Claude worker reads from a turn.
    pub(crate) fn add_to_frame(&self, frame: &mut Value) {
        frame["vaultRoot"] = json!(self.root);
        frame["additionalDirectories"] = json!(self.additional_dirs);
        frame["permissionRules"] = json!({ "deny": self.deny, "ask": self.ask });
    }
}

/// `None` when anything asked for cannot be given: a run is never moved to the
/// root in silence.
pub(crate) fn resolve(input: &ProjectInput, root: &Path) -> Option<ProjectLaunch> {
    let plain = |text: &String| {
        !text.is_empty() && text.len() <= MAX_TEXT && !text.chars().any(char::is_control)
    };
    if input.additional_folders.len() > MAX_FOLDERS
        || input.deny.len() + input.ask.len() > MAX_RULES
        || !input.deny.iter().chain(&input.ask).all(plain)
        || !input.root_marker.iter().all(|marker| {
            plain(marker) && database_path::is_valid_relative_component(marker)
        })
    {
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
    })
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
}
