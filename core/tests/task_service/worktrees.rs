//! D19 19.11: a Git worktree per Task, against the real Core binary and real repositories below a
//! temporary folder.

use super::*;
use std::path::Path;

/// Git in `folder`, as a person would run it: with what the repository configures.
fn git(folder: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C").arg(folder)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "core.autocrlf=false",
            "-c", "protocol.file.allow=always"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8_lossy(&output.stdout).trim_end().to_owned()
}

fn commit(folder: &Path, file: &str, text: &str) -> String {
    fs::write(folder.join(file), text).unwrap();
    git(folder, &["add", file]);
    git(folder, &["commit", "-q", "-m", file]);
    git(folder, &["rev-parse", "HEAD"])
}

/// A Core with a repository registered as `repo`.
fn repository(label: &str, extra: &[(&'static str, &str)]) -> Placed {
    let placed = Placed::new(label, extra);
    let repo = placed.outside.0.join("repo");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    fs::write(repo.join(".gitignore"), "ignored/\n*.local\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    commit(&repo, "readme.txt", "one\n");
    placed
}

fn repo_of(placed: &Placed) -> PathBuf {
    placed.outside.0.join("repo")
}

fn ensure_body(placed: &Placed, run: &str, task: &str, predecessors: Value) -> Value {
    json!({ "place": "repo", "placeReference": placed.reference(), "run": run, "task": task,
        "predecessors": predecessors })
}

fn ensure(placed: &Placed, run: &str, task: &str, predecessors: Value) -> (u16, Value) {
    service(placed.core(), "POST", "/a2a/worktrees", ensure_body(placed, run, task, predecessors))
}

fn ensured(placed: &Placed, task: &str) -> Value {
    let (status, answer) = ensure(placed, "r1", task, json!([]));
    assert_eq!(status, 200, "{answer}");
    answer
}

fn refused_ensure(placed: &Placed, task: &str, predecessors: Value) -> String {
    let answer = ensure(placed, "r1", task, predecessors);
    let code = error_code(&answer).1;
    assert!(!code.is_empty(), "ensured: {answer:?}");
    code
}

fn path_of(worktree: &Value) -> PathBuf {
    PathBuf::from(worktree["path"].as_str().unwrap())
}

fn id_of(worktree: &Value) -> String {
    worktree["id"].as_str().unwrap().to_owned()
}

fn remove(placed: &Placed, worktree: &Value) -> Value {
    let body = json!({ "run": worktree["run"], "task": worktree["task"] });
    done(placed.core(), "POST", &format!("/a2a/worktrees/{}/remove", id_of(worktree)), body)
}

/// A removal once the worker process of the last turn has gone.
fn removed(placed: &Placed, worktree: &Value) -> Value {
    let mut answer = Value::Null;
    wait_for("the worker process to be gone", || {
        answer = remove(placed, worktree);
        answer["reason"] != "process_not_gone" && answer["reason"] != "attempt_not_ended"
    });
    answer
}

fn execution_in(placed: &Placed, worktree: &Value, run: &str, task: &str) -> Value {
    let mut execution = placed_in(worktree["folder"].as_str().unwrap(), &placed.reference());
    execution["worktree"] = json!({ "run": run, "task": task });
    execution
}

fn branch_exists(placed: &Placed, branch: &str) -> bool {
    !git(&repo_of(placed), &["branch", "--list", branch]).is_empty()
}

fn worktree_state(placed: &Placed, id: &str) -> String {
    done(placed.core(), "GET", &format!("/a2a/worktrees/{id}"), Value::Null)["state"].as_str().unwrap().to_owned()
}

fn junction(link: &Path, target: &Path) {
    // `cmd` reads a forward slash as a switch.
    let plain = |path: &Path| path.to_string_lossy().replace('/', "\\");
    assert!(Command::new("cmd").args(["/C", "mklink", "/J"]).arg(plain(link)).arg(plain(target))
        .output().unwrap().status.success());
}

#[test]
fn a_task_gets_one_worktree_and_branch_and_only_its_run_and_task_work_there() {
    let mut placed = repository("wt-run", &[]);
    let head = git(&repo_of(&placed), &["rev-parse", "HEAD"]);
    let worktree = ensured(&placed, "t1");
    let id = id_of(&worktree);
    let path = path_of(&worktree);
    assert_eq!(path, placed.outside.0.join("repo.worktrees").join(&id), "{worktree}");
    assert_eq!(worktree["folder"], format!("repo@{id}:."));
    assert_eq!((worktree["branch"].as_str(), worktree["baseCommit"].as_str()), (Some("task/r1/t1"), Some(head.as_str())));
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "one\n");
    assert_eq!(git(&path, &["symbolic-ref", "HEAD"]), "refs/heads/task/r1/t1");
    assert_eq!(id_of(&ensured(&placed, "t1")), id);

    let refused = |key: &str, execution: Value| error_code(&placed.attempt(key, "free", "x", execution, json!({}))).1;
    for (run, task) in [("r1", "t2"), ("r2", "t1")] {
        assert_eq!(refused("no", execution_in(&placed, &worktree, run, task)), "worktree_not_for_this_task");
    }
    let mut unsaid = execution_in(&placed, &worktree, "r1", "t1");
    unsaid.as_object_mut().unwrap().remove("worktree");
    assert_eq!(refused("no", unsaid), "worktree_not_for_this_task");
    let mut unknown = execution_in(&placed, &worktree, "r1", "t1");
    unknown["workingFolder"] = json!("repo@w0000000000000000:.");
    assert_eq!(refused("no", unknown), "working_folder_unavailable");
    let mut plain = execution_in(&placed, &worktree, "r1", "t1");
    plain["workingFolder"] = json!("repo:.");
    assert_eq!(refused("no", plain), "invalid_request");
    assert_eq!(placed.fixture.count("SELECT COUNT(*) FROM a2a_attempts"), 0);

    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let (status, answer) = placed.attempt("r1:s1:1:1", "free", "[launch]", execution, json!({}));
    assert_eq!(status, 200, "{answer}");
    let over = ended(placed.core(), "r1:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    let thread = over["threadId"].as_str().unwrap().to_owned();
    let inside = |said: &str| said.contains(r#"place={"projectSettings":false}"#)
        && said.trim_end().ends_with(&path.display().to_string());
    assert!(inside(&placed.said(&thread)), "{}", placed.said(&thread));
    placed.restart();
    assert_eq!(placed.woken(&thread, "k1")["state"], "completed");
    assert!(inside(&placed.said(&thread)), "{}", placed.said(&thread));

    // Carried on in the place itself, or in another Task's worktree: not from this thread.
    let other = ensured(&placed, "t2");
    for execution in [placed_in("repo:.", &placed.reference()), execution_in(&placed, &other, "r1", "t2")] {
        let answer = placed.attempt("r1:s1:2:2", "free", "x", execution, json!({ "threadId": thread }));
        assert_eq!(error_code(&answer).1, "place_changed", "{answer:?}");
    }
    let chat = turn(placed.core(), &thread, "chat", "hello", json!({}));
    assert_eq!(chat.0, 403, "{chat:?}");
}

#[test]
fn a_worker_that_does_not_declare_worktrees_is_given_no_turn_in_one() {
    let placed = repository("wt-old-worker", &[("GRIMOIRE_TEST_WORKER_WITHOUT_WORKTREES", "1")]);
    let worktree = ensured(&placed, "t1");
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let answer = placed.attempt("no", "free", "x", execution, json!({}));
    assert_eq!(error_code(&answer).1, "place_not_supported", "{answer:?}");
    // The place itself it can still work in.
    let (status, answer) = placed.attempt("yes", "free", "[launch]", placed_in("repo:.", &placed.reference()), json!({}));
    assert_eq!(status, 200, "{answer}");
}

#[test]
fn a_release_build_makes_no_worktree_whatever_the_environment_says() {
    let placed = repository("wt-release", &[("GRIMOIRE_CORE_TEST_AS_RELEASE", "1")]);
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "places_not_enabled");
    assert!(!placed.outside.0.join("repo.worktrees").exists());
    assert!(!branch_exists(&placed, "task/r1/t1"));
    assert_eq!(placed.fixture.count("SELECT COUNT(*) FROM worktrees"), 0);
}

#[test]
fn an_ensure_is_refused_and_makes_nothing_unless_everything_holds() {
    let placed = repository("wt-refused", &[]);
    let mut body = ensure_body(&placed, "r1", "t1", json!([]));
    body["placeReference"] = json!("another");
    assert_eq!(error_code(&service(placed.core(), "POST", "/a2a/worktrees", body)).1, "place_changed");
    for task in ["../x", "a/b", "", "-x", "a.lock"] {
        assert_eq!(refused_ensure(&placed, task, json!([])), "invalid_request", "{task}");
    }
    git(&repo_of(&placed), &["branch", "task/r1/theirs"]);
    assert_eq!(refused_ensure(&placed, "theirs", json!([])), "branch_exists");
    assert_eq!(placed.fixture.count("SELECT COUNT(*) FROM worktrees"), 0);
    assert!(!placed.outside.0.join("repo.worktrees").exists());
    // A place that is a folder of a repository, not the top of one.
    fs::rename(repo_of(&placed).join(".git"), placed.outside.0.join(".git")).unwrap();
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "not_a_repository");
    fs::rename(placed.outside.0.join(".git"), repo_of(&placed).join(".git")).unwrap();
    // A folder that is no repository.
    fs::remove_dir_all(repo_of(&placed).join(".git")).or_else(|_| {
        assert!(Command::new("cmd").args(["/C", "rmdir", "/S", "/Q"]).arg(repo_of(&placed).join(".git"))
            .status().unwrap().success());
        Ok::<_, std::io::Error>(())
    }).unwrap();
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "not_a_repository");
}

#[test]
fn nothing_the_repository_configures_is_run_by_cores_git() {
    let placed = repository("wt-hooks", &[]);
    let repo = repo_of(&placed);
    let marks = placed.outside.0.join("marks");
    fs::create_dir_all(&marks).unwrap();
    let mark = |name: &str| format!("echo ran >> '{}'", marks.join(name).display().to_string().replace('\\', "/"));
    for hook in ["post-checkout", "reference-transaction", "post-index-change"] {
        fs::write(repo.join(".git/hooks").join(hook), format!("#!/bin/sh\n{}\n", mark(hook))).unwrap();
    }
    fs::write(repo.join(".gitattributes"), "*.txt filter=evil\n").unwrap();
    git(&repo, &["add", ".gitattributes"]);
    git(&repo, &["commit", "-q", "-m", "attributes"]);
    // In a file the configuration includes, which is read as the rest is.
    fs::write(repo.join(".git/extra"), format!(
        "[filter \"evil\"]\n\tsmudge = \"{0}; cat\"\n\tclean = \"{0}; cat\"\n\trequired = true\n",
        mark("filter").replace('\\', "/"))).unwrap();
    git(&repo, &["config", "include.path", "extra"]);
    fs::write(repo.join(".git/monitor"), format!("#!/bin/sh\n{}\n", mark("fsmonitor"))).unwrap();
    git(&repo, &["config", "core.fsmonitor", &repo.join(".git/monitor").display().to_string().replace('\\', "/")]);
    let ran = || fs::read_dir(&marks).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>();
    // The set-up does run for a person's Git: otherwise nothing is shown here.
    let control = placed.outside.0.join("control");
    git(&repo, &["worktree", "add", "-q", &control.display().to_string(), "-b", "control"]);
    git(&control, &["status"]);
    for expected in ["post-checkout", "reference-transaction", "filter", "fsmonitor"] {
        assert!(ran().iter().any(|name| name == expected), "{expected} did not run: {:?}", ran());
    }
    fs::remove_dir_all(&marks).unwrap();
    fs::create_dir_all(&marks).unwrap();

    let worktree = ensured(&placed, "t1");
    // With the person's own, such as LFS.
    assert!(worktree["filtersDisabled"].as_array().unwrap().contains(&json!("evil")), "{worktree}");
    let path = path_of(&worktree);
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "one\n");
    // Its time changed, so that `status` looks at the content again.
    std::thread::sleep(Duration::from_millis(1100));
    fs::write(path.join("readme.txt"), "one\n").unwrap();
    assert_eq!(removed(&placed, &worktree)["outcome"], "removed");
    ensured(&placed, "t1");
    assert_eq!(ran(), Vec::<std::ffi::OsString>::new());
}

#[test]
fn a_worktree_that_is_not_clean_or_not_as_recorded_is_kept() {
    let placed = repository("wt-keep", &[]);
    let outside = placed.outside.0.clone();
    type Spoil = Box<dyn Fn(&Path)>;
    let cases: Vec<(&str, &str, Spoil)> = vec![
        ("dirty", "uncommitted_changes", Box::new(|path| fs::write(path.join("readme.txt"), "two\n").unwrap())),
        ("staged", "uncommitted_changes", Box::new(|path| {
            fs::write(path.join("new.txt"), "n").unwrap();
            git(path, &["add", "new.txt"]);
        })),
        ("untracked", "untracked_files", Box::new(|path| {
            git(path, &["config", "status.showUntrackedFiles", "no"]);
            fs::write(path.join("new.txt"), "n").unwrap();
        })),
        ("unwatched", "hidden_changes", Box::new(|path| {
            git(path, &["update-index", "--assume-unchanged", "readme.txt"]);
            fs::write(path.join("readme.txt"), "two\n").unwrap();
        })),
        ("skipped", "hidden_changes", Box::new(|path| {
            git(path, &["update-index", "--skip-worktree", "readme.txt"]);
            fs::write(path.join("readme.txt"), "two\n").unwrap();
        })),
        ("locked", "git_locked", Box::new(move |path| {
            git(path, &["worktree", "lock", &path.display().to_string()]);
        })),
        ("index-lock", "git_locked", Box::new(|path| {
            fs::write(PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])).join("index.lock"), "").unwrap();
        })),
        ("branch", "branch_changed", Box::new(|path| { git(path, &["switch", "-q", "-c", "elsewhere"]); })),
        ("detached", "detached_head", Box::new(|path| { git(path, &["switch", "-q", "--detach"]); })),
        ("submodule", "submodule", Box::new(|path| {
            let head = git(path, &["rev-parse", "HEAD"]);
            git(path, &["update-index", "--add", "--cacheinfo", &format!("160000,{head},module")]);
            git(path, &["commit", "-q", "-m", "module"]);
            fs::create_dir_all(path.join("module")).unwrap();
        })),
        ("no-git", "unreadable", Box::new(|path| fs::remove_file(path.join(".git")).unwrap())),
        ("moved", "not_the_recorded_worktree", Box::new(move |path| {
            let aside = outside.join("aside");
            fs::rename(path, &aside).unwrap();
            junction(path, &aside);
        })),
    ];
    // Git's configuration is shared, so each case has a setting of its own undone by the next.
    for (task, reason, spoil) in cases {
        let worktree = ensured(&placed, task);
        let path = path_of(&worktree);
        spoil(&path);
        let answer = removed(&placed, &worktree);
        assert_eq!((answer["outcome"].as_str(), answer["reason"].as_str()), (Some("kept"), Some(reason)), "{task}: {answer}");
        assert!(path.join("readme.txt").exists(), "{task}");
        assert_eq!(worktree_state(&placed, &id_of(&worktree)), "ready", "{task}");
    }
    let wrong = json!({ "run": "r1", "task": "other" });
    let id: String = placed.fixture.sql(|db| db.query_row("SELECT id FROM worktrees WHERE task = 'dirty'", [], |r| r.get(0)));
    let answer = service(placed.core(), "POST", &format!("/a2a/worktrees/{id}/remove"), wrong);
    assert_eq!(error_code(&answer).1, "worktree_not_for_this_task", "{answer:?}");
}

#[test]
fn a_removal_reports_ignored_files_follows_no_link_and_keeps_the_branch() {
    let placed = repository("wt-remove", &[]);
    let kept = placed.outside.0.join("kept");
    fs::create_dir_all(&kept).unwrap();
    fs::write(kept.join("precious.txt"), "p").unwrap();
    let worktree = ensured(&placed, "t1");
    let neighbour = ensured(&placed, "t2");
    let path = path_of(&worktree);
    let tip = commit(&path, "work.txt", "done\n");
    fs::create_dir_all(path.join("ignored/deeper")).unwrap();
    junction(&path.join("ignored/deeper/link"), &kept);
    junction(&path.join("linked.local"), &kept);
    fs::write(path.join("settings.local"), "s").unwrap();
    let mut readonly = fs::metadata(path.join("settings.local")).unwrap().permissions();
    readonly.set_readonly(true);
    fs::set_permissions(path.join("settings.local"), readonly).unwrap();
    let beside = placed.outside.0.join("beside");
    fs::create_dir_all(&beside).unwrap();
    fs::write(beside.join("only.local"), "o").unwrap();
    junction(&path.join("docs"), &beside);
    // Another worktree whose folder is away is not pruned with this one.
    let away = path_of(&neighbour);
    fs::rename(&away, placed.outside.0.join("away")).unwrap();

    let answer = removed(&placed, &worktree);
    assert_eq!(answer["outcome"], "removed", "{answer}");
    let reported = answer["ignored"]["entries"].to_string();
    for name in ["ignored/", "linked.local", "settings.local"] {
        assert!(reported.contains(name), "{reported}");
    }
    assert!(!path.exists());
    assert_eq!(fs::read_to_string(kept.join("precious.txt")).unwrap(), "p");
    assert_eq!(fs::read_to_string(beside.join("only.local")).unwrap(), "o");
    assert!(branch_exists(&placed, "task/r1/t1"));
    let list = git(&repo_of(&placed), &["worktree", "list", "--porcelain"]);
    assert!(!list.contains(&id_of(&worktree)) && list.contains(&id_of(&neighbour)), "{list}");
    assert_eq!(remove(&placed, &worktree)["outcome"], "removed");

    // Removed, it is not run in; ensured again, it is made from the branch.
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let gone = placed.attempt("no", "free", "x", execution, json!({}));
    assert_eq!(error_code(&gone).1, "working_folder_unavailable", "{gone:?}");
    let again = ensured(&placed, "t1");
    assert_eq!(id_of(&again), id_of(&worktree));
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), tip);
    assert_eq!(fs::read_to_string(path.join("work.txt")).unwrap(), "done\n");
}

#[test]
fn a_removal_and_a_start_exclude_each_other() {
    let (mut placed, pause) = pausable("wt-exclude");
    let repo = repo_of(&placed);
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(&repo, "readme.txt", "one\n");
    let worktree = ensured(&placed, "t1");
    let id = id_of(&worktree);
    let path = path_of(&worktree);

    // A running attempt.
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let (status, answer) = placed.attempt("r1:s1:1:1", "free", "[launch] [slow]", execution.clone(), json!({}));
    assert_eq!(status, 200, "{answer}");
    wait_for("the turn", || placed.fixture.count("SELECT COUNT(*) FROM runs WHERE status = 'running'") == 1);
    let held = remove(&placed, &worktree);
    assert_eq!((held["outcome"].as_str(), held["reason"].as_str()), (Some("kept"), Some("attempt_not_ended")), "{held}");
    done(placed.core(), "POST", "/a2a/attempts/r1:s1:1:1/cancel", json!({}));
    let thread = ended(placed.core(), "r1:s1:1:1")["threadId"].as_str().unwrap().to_owned();

    // An attempt admitted and not yet started.
    placed.fixture.env.push(("GRIMOIRE_CORE_A2A", "0".to_owned()));
    placed.restart();
    let (status, answer) = placed.attempt("r1:s2:1:1", "free", "[launch]", execution.clone(), json!({}));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(remove(&placed, &worktree)["reason"], "attempt_not_ended");
    done(placed.core(), "POST", "/a2a/attempts/r1:s2:1:1/cancel", json!({}));
    placed.fixture.env.retain(|(name, _)| *name != "GRIMOIRE_CORE_A2A");
    placed.restart();

    // A worker process that is still there: this test's own.
    let pid = std::process::id();
    let created = created_time(pid);
    placed.fixture.sql(|db| db.execute(
        "INSERT INTO worktree_processes (worktree_id, pid, created) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, pid, created]));
    wait_for("the attempts to be over", || remove_reason(&placed, &worktree) != "attempt_not_ended");
    assert_eq!(remove_reason(&placed, &worktree), "process_not_gone");
    placed.fixture.sql(|db| db.execute("DELETE FROM worktree_processes", []));
    assert!(path.exists());

    // While it is marked, every start in it is refused; a wake under way when it was marked too.
    let runs = all_runs(&placed.fixture, &thread);
    fs::write(pause.join("hold"), "").unwrap();
    wake(placed.core(), &thread, "k1", "[launch]");
    wait_for("the wake to be held", || pause.join("reached").exists());
    fs::write(pause.join("hold-remove"), "").unwrap();
    let address = placed.core().address;
    let url = format!("/a2a/worktrees/{id}/remove");
    let removal = std::thread::spawn(move || {
        http(address, "POST", &url, CORE_TOKEN_OF_SERVICE, Some(json!({ "run": "r1", "task": "t1" })))
    });
    wait_for("the removal to be held", || pause.join("hold-remove-reached").exists());
    assert_eq!(worktree_state(&placed, &id), "removing");
    let answer = placed.attempt("no", "free", "x", execution.clone(), json!({}));
    assert_eq!(error_code(&answer).1, "worktree_removing", "{answer:?}");
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_removing");
    fs::remove_file(pause.join("hold")).unwrap();
    wait_for_wake(placed.core(), &thread, "k1", "failed");
    assert_eq!(wake_of(placed.core(), &thread, "k1")["reason"], "worktree_removing");
    assert_eq!(all_runs(&placed.fixture, &thread), runs);
    fs::remove_file(pause.join("hold-remove")).unwrap();
    assert_eq!(removal.join().unwrap().1["outcome"], "removed");
    let _ = fs::remove_dir_all(&pause);
}

fn remove_reason(placed: &Placed, worktree: &Value) -> String {
    remove(placed, worktree)["reason"].as_str().unwrap_or_default().to_owned()
}

fn created_time(pid: u32) -> i64 {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        let [created, ended, kernel, user] = &mut times;
        assert_ne!(GetProcessTimes(process, created, ended, kernel, user), 0);
        CloseHandle(process);
    }
    ((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime)) as i64
}

#[test]
fn a_removal_cut_off_stays_pending_and_is_checked_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let mut placed = repository("wt-pending", &[]);
    let worktree = ensured(&placed, "t1");
    let (id, path) = (id_of(&worktree), path_of(&worktree));
    fs::write(path.join("held.local"), "h").unwrap();
    // No sharing: it cannot be deleted while this is open.
    let held = fs::OpenOptions::new().read(true).share_mode(0).open(path.join("held.local")).unwrap();

    let answer = remove(&placed, &worktree);
    assert_eq!((answer["outcome"].as_str(), answer["reason"].as_str()), (Some("pending"), Some("delete_failed")), "{answer}");
    let refused = placed.attempt("no", "free", "x", execution_in(&placed, &worktree, "r1", "t1"), json!({}));
    assert_eq!(error_code(&refused).1, "worktree_removing", "{refused:?}");
    placed.restart();
    assert_eq!(worktree_state(&placed, &id), "removing");
    assert!(path.join(".git").is_file(), "`.git` goes last");

    // Changed since: not deleted, and still not handed back.
    fs::write(path.join("new.txt"), "n").unwrap();
    let answer = remove(&placed, &worktree);
    assert_eq!((answer["outcome"].as_str(), answer["reason"].as_str()), (Some("pending"), Some("untracked_files")), "{answer}");
    assert!(path.join("new.txt").exists());
    fs::remove_file(path.join("new.txt")).unwrap();
    // A file the cut off removal had already taken is not a change.
    let _ = fs::remove_file(path.join("readme.txt"));

    // Once nothing holds it, the next Core finishes without being asked.
    drop(held);
    placed.restart();
    wait_for("the removal to be taken up", || worktree_state(&placed, &id) == "removed");
    assert!(!path.exists());
    assert!(branch_exists(&placed, "task/r1/t1"));
}

#[test]
fn operations_on_one_repository_run_one_at_a_time() {
    let (placed, pause) = pausable("wt-serial");
    let repo = repo_of(&placed);
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(&repo, "readme.txt", "one\n");
    let reference = placed.reference();
    let address = placed.core().address;
    let start = move |task: &'static str| {
        let body = json!({ "place": "repo", "placeReference": reference, "run": "r1", "task": task });
        std::thread::spawn(move || http(address, "POST", "/a2a/worktrees", CORE_TOKEN_OF_SERVICE, Some(body)))
    };
    fs::write(pause.join("hold-git"), "").unwrap();
    let first = start("t1");
    wait_for("the first to be held", || pause.join("hold-git-reached").exists());
    // Only the first is held: the second would finish if the first did not hold the repository.
    fs::remove_file(pause.join("hold-git-reached")).unwrap();
    let second = start("t2");
    std::thread::sleep(Duration::from_secs(2));
    assert!(!second.is_finished());
    assert!(!pause.join("hold-git-reached").exists(), "the second got into the repository");
    fs::remove_file(pause.join("hold-git")).unwrap();
    for answer in [first, second] {
        let (status, answer) = answer.join().unwrap();
        assert_eq!(status, 200, "{answer}");
    }
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_dependent_task_starts_from_a_commit_with_every_predecessors_work() {
    let placed = repository("wt-base", &[]);
    let repo = repo_of(&placed);
    let main = git(&repo, &["rev-parse", "HEAD"]);
    let after = |task: &str| json!([{ "run": "r1", "task": task }]);
    let both = json!([{ "run": "r1", "task": "a" }, { "run": "r1", "task": "b" }]);

    assert_eq!(refused_ensure(&placed, "c", after("never")), "predecessor_unknown");
    let a = ensured(&placed, "a");
    let b = ensured(&placed, "b");
    fs::write(path_of(&a).join("a.txt"), "a").unwrap();
    assert_eq!(refused_ensure(&placed, "c", after("a")), "predecessor_uncommitted");
    let a_tip = commit(&path_of(&a), "a.txt", "a");

    // One unmerged: from its branch.
    let c = ensure(&placed, "r1", "c", after("a")).1;
    assert_eq!(c["baseCommit"], a_tip.as_str(), "{c}");
    assert!(path_of(&c).join("a.txt").exists());
    // Its plan waits for the merge: not from the branch.
    let waits = json!([{ "run": "r1", "task": "a", "merged": true }]);
    assert_eq!(refused_ensure(&placed, "d", waits.clone()), "base_missing_predecessor");

    // Two unmerged on different branches: a person's.
    commit(&path_of(&b), "b.txt", "b");
    assert_eq!(refused_ensure(&placed, "d", both.clone()), "base_missing_predecessor");
    // Made before `b` had that commit, `c` lacks it and is not handed to the next attempt.
    assert_eq!(refused_ensure(&placed, "c", both.clone()), "base_missing_predecessor");

    // A squash merge is told by its record only.
    git(&repo, &["merge", "-q", "--squash", "task/r1/a"]);
    git(&repo, &["commit", "-q", "-m", "squashed a"]);
    let squashed = git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(squashed, main);
    assert_eq!(refused_ensure(&placed, "d", waits), "base_missing_predecessor");
    let recorded = json!([{ "run": "r1", "task": "a", "mergeCommit": squashed, "merged": true }]);
    let d = ensure(&placed, "r1", "d", recorded).1;
    assert_eq!(d["baseCommit"], squashed.as_str(), "{d}");

    // Merged: from the default branch.
    git(&repo, &["merge", "-q", "--no-ff", "-m", "b", "task/r1/b"]);
    let merged = git(&repo, &["rev-parse", "HEAD"]);
    let e = ensure(&placed, "r1", "e", json!([
        { "run": "r1", "task": "a", "mergeCommit": squashed }, { "run": "r1", "task": "b" },
    ])).1;
    assert_eq!(e["baseCommit"], merged.as_str(), "{e}");
    // A replace ref does not make a commit look contained.
    let lone = commit(&path_of(&a), "more.txt", "more");
    git(&repo, &["replace", "--graft", &merged, &squashed, &lone]);
    assert_eq!(refused_ensure(&placed, "f", json!([{ "run": "r1", "task": "a", "merged": true }])),
        "base_missing_predecessor");

    // Still running: its commit is not final.
    let execution = execution_in(&placed, &b, "r1", "b");
    let (status, answer) = placed.attempt("r1:b:1:1", "free", "[launch] [slow]", execution, json!({}));
    assert_eq!(status, 200, "{answer}");
    assert_eq!(refused_ensure(&placed, "g", after("b")), "predecessor_not_ended");
    done(placed.core(), "POST", "/a2a/attempts/r1:b:1:1/cancel", json!({}));
}

#[test]
fn a_wake_or_a_background_task_keeps_its_worktree() {
    let placed = repository("wt-wake", &[]);
    let worktree = ensured(&placed, "t1");
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let (status, answer) = placed.attempt("r1:s1:1:1", "free", "[launch]", execution, json!({}));
    assert_eq!(status, 200, "{answer}");
    let thread = ended(placed.core(), "r1:s1:1:1")["threadId"].as_str().unwrap().to_owned();
    let kept = || {
        let answer = remove(&placed, &worktree);
        assert_eq!((answer["outcome"].as_str(), answer["reason"].as_str()), (Some("kept"), Some("attempt_not_ended")), "{answer}");
    };
    // A turn under way, even if its session's record says otherwise.
    wake(placed.core(), &thread, "k1", "[launch] [slow]");
    wait_for("the woken turn", || placed.fixture.count("SELECT COUNT(*) FROM runs WHERE status = 'running'") == 1);
    let live: String = placed.fixture.sql(|db| db.query_row(
        "SELECT id FROM provider_sessions WHERE state != 'closed'", [], |r| r.get(0)));
    let session = |state: &str| placed.fixture.sql(|db| db.execute(
        "UPDATE provider_sessions SET state = ?2 WHERE id = ?1", [live.as_str(), state]));
    session("closed");
    kept();
    session("active");
    stop_live_run(&placed.fixture, placed.core(), &thread);
    // A process kept for a task it started.
    wake(placed.core(), &thread, "k2", "[task]");
    wait_for_wake(placed.core(), &thread, "k2", "completed");
    wait_for("the session to wait", || {
        placed.fixture.count("SELECT COUNT(*) FROM provider_sessions WHERE state = 'waiting'") == 1
    });
    placed.fixture.sql(|db| db.execute("DELETE FROM worktree_processes", []));
    kept();
}

#[test]
fn a_process_started_after_the_mark_is_given_no_turn() {
    let (placed, pause) = pausable("wt-late-process");
    let repo = repo_of(&placed);
    git(&repo, &["init", "-q", "-b", "main"]);
    commit(&repo, "readme.txt", "one\n");
    let worktree = ensured(&placed, "t1");
    fs::write(pause.join("hold-spawn"), "").unwrap();
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let (status, answer) = placed.attempt("r1:s1:1:1", "free", "[launch]", execution, json!({}));
    assert_eq!(status, 200, "{answer}");
    wait_for("the process to be started", || pause.join("hold-spawn-reached").exists());
    placed.fixture.sql(|db| db.execute("UPDATE worktrees SET state = 'removing'", []));
    fs::remove_file(pause.join("hold-spawn")).unwrap();
    let over = ended(placed.core(), "r1:s1:1:1");
    assert_eq!(over["state"], "TASK_STATE_FAILED", "{over}");
    assert!(!placed.said(over["threadId"].as_str().unwrap()).contains("cwd="), "{over}");
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_changed_place_or_worktree_is_neither_removed_nor_handed_out() {
    let placed = repository("wt-changed", &[]);
    let worktree = ensured(&placed, "t1");
    let path = path_of(&worktree);
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    placed.register(true);
    let answer = remove(&placed, &worktree);
    assert_eq!((answer["outcome"].as_str(), answer["reason"].as_str()), (Some("kept"), Some("place_changed")), "{answer}");
    assert!(path.exists());
    // Approved again, the old approval still does not run there.
    let mut old = execution.clone();
    old["placeReference"] = json!(placed.reference());
    let refused = placed.attempt("no", "free", "x", old, json!({}));
    assert_eq!(error_code(&refused).1, "place_changed", "{refused:?}");
    // Ensured under the new approval, it is the Task's again.
    assert_eq!(id_of(&ensured(&placed, "t1")), id_of(&worktree));
    git(&path, &["switch", "-q", "-c", "elsewhere"]);
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_not_as_recorded");
    // A link put where the worktree was is not run in.
    git(&path, &["switch", "-q", "task/r1/t1"]);
    let aside = placed.outside.0.join("aside");
    fs::rename(&path, &aside).unwrap();
    junction(&path, &aside);
    let mut linked = execution.clone();
    linked["placeReference"] = json!(placed.reference());
    let refused = placed.attempt("no", "free", "x", linked, json!({}));
    assert_eq!(error_code(&refused).1, "working_folder_unavailable", "{refused:?}");
}

#[test]
fn an_ensure_hands_out_nothing_it_cannot_tell_is_the_tasks() {
    let placed = repository("wt-doubt", &[]);
    let repo = repo_of(&placed);
    let worktree = ensured(&placed, "t1");
    let (id, path) = (id_of(&worktree), path_of(&worktree));

    // A predecessor's merge commit that is not one, or not in the repository.
    for (merge, code) in [("main", "invalid_request"), (&"0".repeat(40), "predecessor_unknown")] {
        let named = json!([{ "run": "r1", "task": "t1", "mergeCommit": merge }]);
        assert_eq!(refused_ensure(&placed, "t2", named), code, "{merge}");
    }

    // Cut off while it was made: it is not run in, nor removed, until an ensure has finished it.
    placed.fixture.sql(|db| db.execute("UPDATE worktrees SET state = 'creating', made = 0", []));
    fs::write(path.join("readme.txt"), "someone's\n").unwrap();
    let execution = execution_in(&placed, &worktree, "r1", "t1");
    let refused = placed.attempt("no", "free", "x", execution, json!({}));
    assert_eq!(error_code(&refused).1, "working_folder_unavailable", "{refused:?}");
    assert_eq!(remove(&placed, &worktree)["reason"], "incomplete");
    assert_eq!(worktree_state(&placed, &id), "creating");
    assert_eq!(refused_ensure(&placed, "t2", json!([{ "run": "r1", "task": "t1" }])), "predecessor_unknown");
    // Something written there is not written over; with nothing in it yet, it is filled.
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_not_as_recorded");
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "someone's\n");
    for file in ["readme.txt", ".gitignore"] {
        fs::remove_file(path.join(file)).unwrap();
    }
    assert_eq!(ensured(&placed, "t1")["state"], "ready");
    assert!(path.join("readme.txt").exists());

    // The place's worktrees are elsewhere now.
    let file = placed.fixture.db.parent().unwrap().join("work-places.json");
    let moved = json!({ "places": [{ "name": "repo", "path": repo, "worktrees": placed.outside.0.join("trees") }] });
    fs::write(&file, moved.to_string()).unwrap();
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_not_as_recorded");
    placed.register(false);

    // Removed, then something else is where it was, or its branch is gone.
    assert_eq!(removed(&placed, &worktree)["outcome"], "removed");
    git(&repo, &["worktree", "add", "-q", &path.display().to_string(), "task/r1/t1"]);
    // Core removed it, so even a clean one made since is not taken over.
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_not_as_recorded");
    fs::write(path.join("readme.txt"), "a person's\n").unwrap();
    // Twice: the first refusal leaves nothing that the second could take on.
    for _ in 0..2 {
        assert_eq!(refused_ensure(&placed, "t1", json!([])), "worktree_not_as_recorded");
    }
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "a person's\n");
    git(&repo, &["worktree", "remove", "--force", &path.display().to_string()]);
    git(&repo, &["branch", "-q", "-D", "task/r1/t1"]);
    assert_eq!(refused_ensure(&placed, "t1", json!([])), "branch_missing");

    // No branch that can be called the default.
    git(&repo, &["branch", "-q", "-m", "trunk"]);
    assert_eq!(refused_ensure(&placed, "t3", json!([])), "no_default_branch");
}

/// A pausable Core with a repository and one worktree.
fn held(label: &str) -> (Placed, PathBuf, Value) {
    let (placed, pause) = pausable(label);
    let repo = repo_of(&placed);
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), "*.local\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    commit(&repo, "readme.txt", "one\n");
    let worktree = ensured(&placed, "t1");
    (placed, pause, worktree)
}

/// A removal of t1's worktree on a thread of its own.
fn removing(placed: &Placed, worktree: &Value) -> std::thread::JoinHandle<(u16, Value)> {
    let address = placed.core().address;
    let url = format!("/a2a/worktrees/{}/remove", id_of(worktree));
    std::thread::spawn(move || {
        http(address, "POST", &url, CORE_TOKEN_OF_SERVICE, Some(json!({ "run": "r1", "task": "t1" })))
    })
}

/// Holds the removal at `point`, does `meanwhile`, lets it go on and gives its answer.
fn while_removing(placed: &Placed, pause: &Path, worktree: &Value, point: &str, meanwhile: impl FnOnce()) -> Value {
    let reached = pause.join(format!("{point}-reached"));
    let _ = fs::remove_file(&reached);
    fs::write(pause.join(point), "").unwrap();
    let removal = removing(placed, worktree);
    wait_for("the removal to be held or to answer", || reached.exists() || removal.is_finished());
    if !reached.exists() {
        panic!("never held at {point}: {:?}", removal.join().unwrap());
    }
    meanwhile();
    fs::remove_file(pause.join(point)).unwrap();
    removal.join().unwrap().1
}

fn ended_as(answer: &Value) -> (&str, &str) {
    (answer["outcome"].as_str().unwrap_or_default(), answer["reason"].as_str().unwrap_or_default())
}

#[test]
fn a_registration_changed_while_a_removal_waits_keeps_the_worktree_unmarked() {
    let (placed, pause, worktree) = held("wt-waiting");
    // Another Task's ensure holds the repository.
    let body = ensure_body(&placed, "r1", "t2", json!([]));
    let address = placed.core().address;
    fs::write(pause.join("hold-git"), "").unwrap();
    let other = std::thread::spawn(move || http(address, "POST", "/a2a/worktrees", CORE_TOKEN_OF_SERVICE, Some(body)));
    wait_for("the ensure to be held", || pause.join("hold-git-reached").exists());
    fs::write(pause.join("hold-remove"), "").unwrap();
    let removal = removing(&placed, &worktree);
    std::thread::sleep(Duration::from_secs(1));
    placed.register(true);
    fs::remove_file(pause.join("hold-git")).unwrap();
    wait_for("the removal to answer or mark", || removal.is_finished() || pause.join("hold-remove-reached").exists());
    let marked = pause.join("hold-remove-reached").exists();
    fs::remove_file(pause.join("hold-remove")).unwrap();
    let answer = removal.join().unwrap().1;
    other.join().unwrap();
    assert!(!marked, "marked under an approval that no longer held");
    assert_eq!(ended_as(&answer), ("kept", "place_changed"), "{answer}");
    assert!(path_of(&worktree).join("readme.txt").exists());
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_registration_or_repository_changed_after_the_look_keeps_the_worktree() {
    let (placed, pause, worktree) = held("wt-before-delete");
    let path = path_of(&worktree);
    let repo = repo_of(&placed);
    let answer = while_removing(&placed, &pause, &worktree, "hold-delete", || placed.register(true));
    assert_eq!(ended_as(&answer), ("kept", "place_changed"), "{answer}");
    placed.register(false);
    // Withdrawn.
    let file = placed.fixture.db.parent().unwrap().join("work-places.json");
    let answer = while_removing(&placed, &pause, &worktree, "hold-delete",
        || fs::write(&file, json!({ "places": [] }).to_string()).unwrap());
    assert_eq!(ended_as(&answer), ("kept", "working_folder_unavailable"), "{answer}");
    placed.register(false);
    // Another repository at the same path.
    let aside = placed.outside.0.join("git-aside");
    let answer = while_removing(&placed, &pause, &worktree, "hold-delete", || {
        fs::rename(repo.join(".git"), &aside).unwrap();
        git(&placed.outside.0, &["init", "-q", "--separate-git-dir", "other-git", "repo"]);
    });
    assert_eq!(ended_as(&answer), ("kept", "unreadable"), "{answer}");
    assert!(path.join("readme.txt").exists());
    assert_eq!(worktree_state(&placed, &id_of(&worktree)), "ready");
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_registration_changed_before_the_last_of_a_cut_off_removal_keeps_it_pending() {
    let (placed, pause, worktree) = held("wt-emptied");
    let path = path_of(&worktree);
    for gone in [false, true] {
        // As a removal cut off after its last file, or after the folder.
        placed.fixture.sql(|db| db.execute("UPDATE worktrees SET state = 'removing', deleting = 1", []));
        for entry in fs::read_dir(&path).into_iter().flatten() {
            fs::remove_file(entry.unwrap().path()).unwrap();
        }
        if gone {
            fs::remove_dir(&path).unwrap();
        }
        let answer = while_removing(&placed, &pause, &worktree, "hold-remove", || placed.register(true));
        assert_eq!(ended_as(&answer), ("pending", "place_changed"), "{gone}: {answer}");
        assert_eq!(path.exists(), !gone);
        placed.register(false);
    }
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn what_appears_or_changes_after_the_look_is_not_deleted() {
    let (placed, pause, worktree) = held("wt-late-files");
    let path = path_of(&worktree);
    let id = id_of(&worktree);
    fs::create_dir_all(path.join("kept.local")).unwrap();
    fs::write(path.join("kept.local/old"), "o").unwrap();

    // Before the first file goes: nothing goes.
    let answer = while_removing(&placed, &pause, &worktree, "hold-delete",
        || fs::write(path.join("new.txt"), "n").unwrap());
    assert_eq!(ended_as(&answer), ("pending", "changed_during_removal"), "{answer}");
    for file in ["new.txt", "readme.txt", "kept.local/old"] {
        assert!(path.join(file).exists(), "{file}");
    }
    assert_eq!(worktree_state(&placed, &id), "removing");
    fs::remove_file(path.join("new.txt")).unwrap();

    // While files go: a new one stays, at the top and in a folder that was looked at.
    for late in ["late.txt", "kept.local/late"] {
        fs::create_dir_all(path.join("kept.local")).unwrap();
        let answer = while_removing(&placed, &pause, &worktree, "hold-deleting",
            || fs::write(path.join(late), "n").unwrap());
        assert_eq!(ended_as(&answer), ("pending", "changed_during_removal"), "{late}: {answer}");
        assert_eq!(fs::read_to_string(path.join(late)).unwrap(), "n");
        assert!(path.join(".git").is_file(), "{late}");
        fs::remove_file(path.join(late)).unwrap();
    }

    // And one that was changed.
    git(&path, &["checkout", "--quiet", "--", "readme.txt"]);
    let answer = while_removing(&placed, &pause, &worktree, "hold-deleting",
        || fs::write(path.join("readme.txt"), "written meanwhile\n").unwrap());
    assert_eq!(ended_as(&answer), ("pending", "changed_during_removal"), "{answer}");
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "written meanwhile\n");
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_folder_replaced_by_a_junction_during_removal_is_not_followed() {
    // A folder inside the worktree, and the worktree itself.
    for (label, replaced) in [("wt-junction-parent", "kept.local"), ("wt-junction-root", "")] {
        let (placed, pause, worktree) = held(label);
        let path = path_of(&worktree);
        fs::create_dir_all(path.join("kept.local")).unwrap();
        fs::write(path.join("kept.local/same"), "s").unwrap();
        let folder = if replaced.is_empty() { path.clone() } else { path.join(replaced) };
        let file = if replaced.is_empty() { "kept.local/same" } else { "same" };
        // Outside, a file that looks exactly like the one that was examined.
        let outside = placed.outside.0.join("elsewhere-kept");
        let twin = outside.join(file);
        fs::create_dir_all(twin.parent().unwrap()).unwrap();
        fs::write(&twin, "s").unwrap();
        let modified = fs::metadata(folder.join(file)).unwrap().modified().unwrap();
        fs::File::options().write(true).open(&twin).unwrap().set_modified(modified).unwrap();

        let answer = while_removing(&placed, &pause, &worktree, "hold-deleting", || {
            fs::rename(&folder, placed.outside.0.join("moved-away")).unwrap();
            junction(&folder, &outside);
        });
        assert_eq!(ended_as(&answer), ("pending", "changed_during_removal"), "{label}: {answer}");
        assert!(twin.is_file(), "{label}");
        fs::remove_dir(&folder).unwrap();
        let _ = fs::remove_dir_all(&pause);
    }
}

#[test]
fn what_is_written_before_the_checkout_is_not_written_over() {
    let (placed, pause, _) = held("wt-before-reset");
    let body = ensure_body(&placed, "r1", "t2", json!([]));
    let address = placed.core().address;
    fs::write(pause.join("hold-reset"), "").unwrap();
    let ensure = std::thread::spawn(move || http(address, "POST", "/a2a/worktrees", CORE_TOKEN_OF_SERVICE, Some(body)));
    wait_for("the checkout to be held", || pause.join("hold-reset-reached").exists());
    let path = PathBuf::from(placed.fixture.sql(|db| db.query_row(
        "SELECT path FROM worktrees WHERE task = 't2'", [], |r| r.get::<_, String>(0))));
    fs::write(path.join("readme.txt"), "someone's\n").unwrap();
    fs::remove_file(pause.join("hold-reset")).unwrap();
    let answer = ensure.join().unwrap();
    assert_eq!(error_code(&answer).1, "worktree_not_as_recorded", "{answer:?}");
    assert_eq!(fs::read_to_string(path.join("readme.txt")).unwrap(), "someone's\n");
    let _ = fs::remove_dir_all(&pause);
}

#[test]
fn a_predecessor_whose_work_may_be_hidden_is_no_base() {
    let placed = repository("wt-hidden-base", &[]);
    let after = |task: &str| json!([{ "run": "r1", "task": task }]);
    let spoiled = |task: &str, spoil: &dyn Fn(&Path)| {
        let worktree = ensured(&placed, task);
        spoil(&path_of(&worktree));
        refused_ensure(&placed, "next", after(task))
    };
    for (task, flag) in [("assumed", "--assume-unchanged"), ("skipped", "--skip-worktree")] {
        let code = spoiled(task, &|path| {
            git(path, &["update-index", flag, "readme.txt"]);
            fs::write(path.join("readme.txt"), "two\n").unwrap();
        });
        assert_eq!(code, "predecessor_uncommitted", "{flag}");
    }
    let code = spoiled("module", &|path| {
        let head = git(path, &["rev-parse", "HEAD"]);
        git(path, &["update-index", "--add", "--cacheinfo", &format!("160000,{head},module")]);
        git(path, &["commit", "-q", "-m", "module"]);
        fs::create_dir_all(path.join("module")).unwrap();
    });
    assert_eq!(code, "predecessor_uncommitted");
    let code = spoiled("locked", &|path| {
        fs::write(PathBuf::from(git(path, &["rev-parse", "--absolute-git-dir"])).join("index.lock"), "").unwrap();
    });
    assert_eq!(code, "predecessor_unknown");
}

#[test]
fn a_predecessor_that_was_to_be_merged_is_in_the_base_as_the_merge() {
    let placed = repository("wt-merge-result", &[]);
    let repo = repo_of(&placed);
    let a = ensured(&placed, "a");
    commit(&path_of(&a), "a.txt", "a");
    // `b` starts from `a`'s branch, and so has its commit but not the merge made later.
    let b = ensure(&placed, "r1", "b", json!([{ "run": "r1", "task": "a" }])).1;
    commit(&path_of(&b), "b.txt", "b");
    git(&repo, &["merge", "-q", "--squash", "task/r1/a"]);
    git(&repo, &["commit", "-q", "-m", "squashed a"]);
    let squashed = git(&repo, &["rev-parse", "HEAD"]);
    let both = json!([
        { "run": "r1", "task": "a", "mergeCommit": squashed, "merged": true }, { "run": "r1", "task": "b" },
    ]);
    assert_eq!(refused_ensure(&placed, "c", both), "base_missing_predecessor");
}
