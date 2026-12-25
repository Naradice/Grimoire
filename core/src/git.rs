//! Core's own Git commands in a registered repository (`docs/task-platform/19-work-places-design.md`,
//! 19.11). A repository is content that others, agents included, can write, so what in it would make
//! Git run a program is switched off for every command:
//!
//! * hooks: `core.hooksPath` leads to a reserved device name, where no hook can be;
//! * `core.fsmonitor`: off;
//! * filter drivers (`filter.<name>.smudge`, `clean`, `process`), which a checkout and `status` run:
//!   every one the command would see is emptied, the person's own (such as LFS) too, and their names
//!   are reported;
//! * lazy fetching of a partial clone, which would run `ssh` or a remote helper: no protocol is allowed;
//! * submodules are not recursed into;
//! * replace refs, grafts and the commit graph, which could make `merge-base` answer for another
//!   history, are not read.
//!
//! The overrides go in the environment, which wins over every configuration file and is inherited by
//! any Git that Git starts. A configuration written between the look for filters and the command
//! itself is not seen: like the rest of a place, this is not a sandbox.

use std::env;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(600);
/// A reserved device name, so nothing can be put there; `hooksPath` is relative to the working tree.
const NO_HOOKS: &str = "NUL";

const OVERRIDES: &[(&str, &str)] = &[
    ("core.hooksPath", NO_HOOKS),
    ("core.fsmonitor", "false"),
    ("core.untrackedCache", "false"),
    ("core.ignoreStat", "false"),
    ("core.commitGraph", "false"),
    ("core.protectNTFS", "true"),
    ("core.longpaths", "true"),
    ("submodule.recurse", "false"),
    // Or the variable that turns the graft file off is answered with a warning on every command.
    ("advice.graftFileDeprecated", "false"),
];

#[derive(Debug)]
pub(crate) struct Output {
    pub(crate) success: bool,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: String,
}

/// Git in one folder, with what that folder's configuration would run switched off.
pub(crate) struct Git {
    folder: PathBuf,
    /// The names of the filter drivers that are emptied.
    pub(crate) filters: Vec<String>,
}

impl Git {
    /// `None` when Git cannot be run in the folder or its configuration cannot be read.
    pub(crate) fn in_folder(folder: &Path) -> Option<Self> {
        let mut git = Self { folder: folder.to_path_buf(), filters: Vec::new() };
        // Reading the configuration runs nothing of it.
        let listed = git.run(&["config", "--includes", "--null", "--name-only", "--list"])?;
        if !listed.success {
            return None;
        }
        for key in listed.stdout.split(|byte| *byte == 0) {
            let key = String::from_utf8_lossy(key);
            let Some(rest) = key.strip_prefix("filter.") else { continue };
            if let Some((name, _)) = rest.rsplit_once('.')
                && !git.filters.iter().any(|known| known == name)
            {
                git.filters.push(name.to_owned());
            }
        }
        git.filters.sort();
        Some(git)
    }

    fn command(&self) -> Command {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.folder).arg("--no-pager");
        // Nothing of the caller's Git setup redirects a command, and no secret of Core's goes with it.
        for (name, _) in env::vars_os() {
            let upper = name.to_string_lossy().to_uppercase();
            if upper.starts_with("GIT_") || upper.starts_with("GRIMOIRE_") {
                command.env_remove(name);
            }
        }
        let mut overrides: Vec<(String, String)> =
            OVERRIDES.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect();
        for name in &self.filters {
            for part in ["smudge", "clean", "process"] {
                overrides.push((format!("filter.{name}.{part}"), String::new()));
            }
            overrides.push((format!("filter.{name}.required"), "false".to_owned()));
        }
        command.env("GIT_CONFIG_COUNT", overrides.len().to_string());
        for (index, (key, value)) in overrides.iter().enumerate() {
            command.env(format!("GIT_CONFIG_KEY_{index}"), key);
            command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }
        command
            .env("GIT_ALLOW_PROTOCOL", "none")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", "NUL")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// `None` when Git could not be run to its end.
    pub(crate) fn run(&self, args: &[&str]) -> Option<Output> {
        let mut child = self.command().args(args).spawn().ok()?;
        let drain = |mut pipe: Box<dyn Read + Send>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                pipe.read_to_end(&mut bytes).map(|_| bytes)
            })
        };
        let stdout = drain(Box::new(child.stdout.take()?));
        let stderr = drain(Box::new(child.stderr.take()?));
        let deadline = Instant::now() + TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        Some(Output {
            success: status.success(),
            stdout: stdout.join().ok()?.ok()?,
            stderr: String::from_utf8_lossy(&stderr.join().ok()?.ok()?).into_owned(),
        })
    }

    /// The output of a command that succeeded, without its last line end.
    pub(crate) fn text(&self, args: &[&str]) -> Option<String> {
        let output = self.run(args)?;
        output.success.then(|| String::from_utf8_lossy(&output.stdout).trim_end_matches(['\r', '\n']).to_owned())
    }

    /// The commit a name stands for.
    pub(crate) fn commit(&self, name: &str) -> Option<String> {
        self.text(&["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{name}^{{commit}}")])
    }

    /// `None` when it cannot be told.
    pub(crate) fn contains(&self, commit: &str, ancestor: &str) -> Option<bool> {
        let output = self.run(&["merge-base", "--is-ancestor", ancestor, commit])?;
        match (output.success, output.stderr.is_empty()) {
            (true, _) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }
}
