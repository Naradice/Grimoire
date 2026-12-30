//! The history of an attempt as the service reads it, against the real Core binary and the stand-in
//! providers: what a page holds and leaves out, its cursor, and every way it is refused.

use super::*;
use rusqlite::params;

fn history(core: &Core, key: &str, query: &str) -> (u16, Value) {
    service(
        core,
        "GET",
        &format!("/a2a/attempts/{key}/history{query}"),
        Value::Null,
    )
}

fn read_page(core: &Core, key: &str, after: Option<&str>, limit: usize) -> Value {
    let after = after.map_or_else(String::new, |cursor| format!("&after={cursor}"));
    let (status, answer) = history(core, key, &format!("?limit={limit}{after}"));
    assert_eq!(status, 200, "{answer}");
    assert!(
        answer["entries"].as_array().unwrap().len() <= limit,
        "{answer}"
    );
    answer
}

/// Every entry from `after` on, a page of `limit` at a time, and the cursor at the end.
fn read_all(core: &Core, key: &str, after: Option<String>, limit: usize) -> (Vec<Value>, String) {
    let (mut entries, mut cursor) = (Vec::new(), after);
    for _ in 0..1_000 {
        let page = read_page(core, key, cursor.as_deref(), limit);
        entries.extend(page["entries"].as_array().unwrap().clone());
        cursor = page["cursor"].as_str().map(str::to_owned);
        if page["more"] == false {
            return (entries, cursor.unwrap());
        }
    }
    panic!("the history never ends");
}

/// The text of the entries, each checked to start where the one before it ended.
fn text_of(entries: &[Value], run: &str) -> String {
    let mut said = String::new();
    for entry in entries
        .iter()
        .filter(|e| e["kind"] == "text" && e["run"] == run)
    {
        assert_eq!(
            entry["offset"],
            said.encode_utf16().count(),
            "a gap or a repeat: {entry}"
        );
        said.push_str(entry["text"].as_str().unwrap());
    }
    said
}

fn seqs(entries: &[Value], run: &str) -> Vec<i64> {
    entries
        .iter()
        .filter(|e| e["run"] == run && e["kind"] != "text")
        .map(|e| e["seq"].as_i64().unwrap())
        .collect()
}

fn keep_event(fixture: &Fixture, run: &str, seq: i64, payload: Value) {
    fixture.sql(|db| {
        db.execute(
            "INSERT INTO run_events (run_id, seq, output_at, payload) VALUES (?1, ?2, 0, ?3)",
            params![run, seq, payload.to_string()],
        )
    });
}

fn say(fixture: &Fixture, run: &str, text: &str) {
    fixture.sql(|db| {
        db.execute(
            "UPDATE runs SET output_text = ?2 WHERE id = ?1",
            params![run, text],
        )
    });
}

fn run_of(answer: &Value) -> String {
    answer["runs"][0]["id"].as_str().unwrap().to_owned()
}

/// Everything a tool was given or answered carries this, and no answer may.
const PRIVATE: &str = "PRIVATE-TOOL-DATA";

#[test]
fn a_history_is_the_runs_their_progress_and_their_words_and_reads_the_same_after_a_restart() {
    let (fixture, core) = started("history-pages");
    made(
        &core,
        "run:s1:1:1",
        "dev-a",
        "[tokens] build it",
        read_only(),
    );
    let over = ended(&core, "run:s1:1:1");
    let (run, thread) = (run_of(&over), over["threadId"].as_str().unwrap().to_owned());

    let vault = fixture
        .root
        .join("Grimoire-next-dev")
        .join("vault")
        .join("My Notes.md");
    let vault = vault.to_str().unwrap();
    let secrets = [
        TOKEN,
        CORE_TOKEN_OF_SERVICE,
        TOOL_TOKEN,
        &thread,
        vault,
        r"C:\Users\someone\secret.txt",
    ];
    let mut words = String::new();
    let mut shown = String::new();
    for secret in secrets {
        words.push_str(&format!("see {secret}\n"));
        // A path goes on to its end, also past a space in a folder Core knows.
        let hidden = if secret == vault {
            &secret[..secret.len() - " Notes.md".len()]
        } else {
            secret
        };
        shown.push_str(&format!(
            "see {}{}\n",
            "*".repeat(hidden.len()),
            &secret[hidden.len()..]
        ));
    }
    // Longer than a page, with characters of one and two UTF-16 units.
    let long = "ab😀あ ".repeat(12_000);
    words.push_str(&long);
    shown.push_str(&long);
    say(&fixture, &run, &words);

    keep_event(
        &fixture,
        &run,
        1,
        json!({ "kind": "thinking", "content": PRIVATE }),
    );
    keep_event(
        &fixture,
        &run,
        2,
        json!({ "kind": "tool_use", "id": PRIVATE, "name": "Read",
        "input": { "file_path": PRIVATE } }),
    );
    keep_event(
        &fixture,
        &run,
        3,
        json!({ "kind": "tool_result", "id": PRIVATE, "content": PRIVATE, "isError": true }),
    );
    keep_event(
        &fixture,
        &run,
        4,
        json!({ "kind": "something_else", "content": PRIVATE }),
    );
    keep_event(
        &fixture,
        &run,
        5,
        json!({ "kind": "tool_use", "name": r"C:\Users\someone\tool", "input": PRIVATE }),
    );
    keep_event(
        &fixture,
        &run,
        6,
        json!({ "kind": "tool_use", "name": CORE_TOKEN_OF_SERVICE }),
    );
    keep_event(
        &fixture,
        &run,
        7,
        json!({ "kind": "tool_use", "truncated": true }),
    );

    let (entries, end) = read_all(&core, "run:s1:1:1", None, 200);
    assert_eq!(text_of(&entries, &run), shown);
    let progress: Vec<&Value> = entries.iter().filter(|e| e["kind"] != "text").collect();
    let at = |kind: &str, seq: i64| json!({ "run": run, "kind": kind, "seq": seq, "outputAt": 0 });
    let mut call = at("tool_use", 2);
    call["tool"] = json!("Read");
    let mut answered = at("tool_result", 3);
    answered["isError"] = json!(true);
    let expected = [
        at("thinking", 1),
        call,
        answered,
        at("tool_use", 5),
        at("tool_use", 6),
        at("tool_use", 7),
    ];
    assert_eq!(progress, expected.iter().collect::<Vec<_>>());

    // Only the fields that are built, and nothing of what must not leave.
    let page = read_page(&core, "run:s1:1:1", None, 200);
    let fields: Vec<&str> = page
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        [
            "cancelled",
            "cursor",
            "ended",
            "entries",
            "key",
            "more",
            "runs",
            "state"
        ]
    );
    assert_eq!(
        page["runs"],
        json!([{ "id": run, "status": "completed", "interrupted": false }])
    );
    assert_eq!(
        (page["more"].clone(), page["ended"].clone()),
        (json!(true), json!(true)),
        "a page holds no more text"
    );
    for entry in page["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "text")
    {
        assert!(entry["text"].as_str().unwrap().encode_utf16().count() <= 8_000);
    }
    let answer = serde_json::to_string(&entries).unwrap() + &page.to_string();
    for private in [
        PRIVATE,
        TOKEN,
        CORE_TOKEN_OF_SERVICE,
        TOOL_TOKEN,
        &thread,
        "someone",
        "Grimoire-next-dev",
    ] {
        assert!(!answer.contains(private), "{private}");
    }

    // Any page size reads the same, without a gap or a repeat.
    for limit in [1, 3, 7] {
        let (again, last) = read_all(&core, "run:s1:1:1", None, limit);
        assert_eq!(text_of(&again, &run), shown, "{limit}");
        assert_eq!(seqs(&again, &run), [1, 2, 3, 5, 6, 7], "{limit}");
        assert_eq!(last, end);
    }
    assert_eq!(
        read_page(&core, "run:s1:1:1", Some(&end), 200)["entries"],
        json!([])
    );
    // More than the most a page may hold is that most.
    assert_eq!(history(&core, "run:s1:1:1", "?limit=100000").0, 200);
    let middle = read_page(&core, "run:s1:1:1", None, 4);
    let cursor = middle["cursor"].as_str().unwrap().to_owned();
    let rest = read_page(&core, "run:s1:1:1", Some(&cursor), 200);

    drop(core);
    let core = fixture.start();
    assert_eq!(read_page(&core, "run:s1:1:1", Some(&cursor), 200), rest);
    let (again, last) = read_all(&core, "run:s1:1:1", None, 5);
    assert_eq!((text_of(&again, &run), last), (shown, end));
}

#[test]
fn a_run_still_going_shows_its_progress_and_keeps_its_words_until_they_are_final() {
    let (fixture, core) = started("history-live");
    made(&core, "run:s1:1:1", "dev-a", "[slow-cancel]", read_only());
    wait_for("the turn", || {
        attempt_of(&core, "run:s1:1:1")["runs"][0]["status"] == "running"
    });
    let run = run_of(&attempt_of(&core, "run:s1:1:1"));
    // The stand-in says one thing of its own first: what is put here must not be added to.
    wait_for("what the turn says", || {
        fixture.count("SELECT COUNT(*) FROM runs WHERE output_text LIKE 'pids:%'") == 1
    });
    say(&fixture, &run, "half a wo");
    keep_event(
        &fixture,
        &run,
        1,
        json!({ "kind": "tool_use", "name": "Bash" }),
    );

    let first = read_page(&core, "run:s1:1:1", None, 100);
    assert_eq!(first["runs"][0]["status"], "running", "{first}");
    assert_eq!(
        (
            seqs(first["entries"].as_array().unwrap(), &run),
            first["more"].clone()
        ),
        (vec![1], json!(false))
    );
    assert_eq!(text_of(first["entries"].as_array().unwrap(), &run), "");
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    assert_eq!(
        read_page(&core, "run:s1:1:1", Some(&cursor), 100)["entries"],
        json!([])
    );

    keep_event(
        &fixture,
        &run,
        2,
        json!({ "kind": "tool_result", "isError": false }),
    );
    // Core stops in the middle of the run, and the reader goes on from where it was.
    drop(core);
    let core = fixture.start();
    ended(&core, "run:s1:1:1");
    let next = read_page(&core, "run:s1:1:1", Some(&cursor), 100);
    assert_eq!(
        next["runs"][0],
        json!({ "id": run, "status": "failed", "interrupted": true }),
        "{next}"
    );
    assert_eq!(seqs(next["entries"].as_array().unwrap(), &run), [2]);
    assert_eq!(
        text_of(next["entries"].as_array().unwrap(), &run),
        "half a wo"
    );
}

#[test]
fn an_attempt_reads_its_own_runs_and_a_cursor_is_good_for_it_alone() {
    let (fixture, core) = started("history-own");
    made(&core, "run:s1:1:1", "dev-a", "first-words", read_only());
    let first = ended(&core, "run:s1:1:1");
    // A later attempt carries on in the same thread.
    let (status, answer) = attempt(
        &core,
        "run:s1:2:2",
        "dev-a",
        "second-words",
        read_only(),
        json!({ "threadId": first["threadId"] }),
    );
    assert_eq!(status, 200, "{answer}");
    let second = ended(&core, "run:s1:2:2");
    // And a person's turn there belongs to neither.
    let thread = first["threadId"].as_str().unwrap();
    assert_eq!(
        turn(&core, thread, "person", "a-persons-own-words", json!({})).0,
        201
    );
    wait_for("the turn", || runs_in(&fixture, thread, "completed") == 3);

    for (key, own, run) in [
        ("run:s1:1:1", "first-words", run_of(&first)),
        ("run:s1:2:2", "second-words", run_of(&second)),
    ] {
        let (entries, _) = read_all(&core, key, None, 100);
        assert!(
            entries.iter().all(|e| e["run"] == run.as_str()),
            "{entries:?}"
        );
        assert!(text_of(&entries, &run).contains(own));
        assert!(
            !serde_json::to_string(&entries)
                .unwrap()
                .contains("a-persons-own-words")
        );
    }

    let cursor = read_all(&core, "run:s1:1:1", None, 100).1;
    let refused = |query: String| error_code(&history(&core, "run:s1:2:2", &query));
    let invalid = (400, "invalid_cursor".to_owned());
    assert_eq!(refused(format!("?after={cursor}")), invalid);
    // Its own mark with a run that is another's, or with a place that is not there.
    let own = read_all(&core, "run:s1:2:2", None, 100).1;
    let parts: Vec<&str> = own.split('.').collect();
    let other = run_of(&first);
    for bad in [
        format!("{}.{other}.0.0", parts[0]),
        format!("{}.run-unknown.0.0", parts[0]),
        format!("{}..3.0", parts[0]),
        // Another attempt's mark with a place that would otherwise be the start.
        format!("{}..0.0", cursor.split('.').next().unwrap()),
        format!("{}.{}.0.999999", parts[0], parts[1]),
        format!("{}.{}.-1.0", parts[0], parts[1]),
        format!("{own}.0"),
        "x".to_owned(),
        String::new(),
    ] {
        assert_eq!(refused(format!("?after={bad}")), invalid, "{bad}");
    }
    for bad in ["?limit=0", "?limit=x", "?limit=1&limit=1", "?threadId=a"] {
        assert_eq!(
            refused(bad.to_owned()),
            (400, "invalid_request".to_owned()),
            "{bad}"
        );
    }
}

#[test]
fn a_history_takes_in_the_turns_background_work_woke() {
    let (_fixture, core) = started("history-background");
    done_created(&core, "free");
    let execution =
        json!({ "providerId": "session-synthetic", "permissionMode": "workspace_write" });
    made(&core, "run:s1:1:1", "free", "[task] [wake]", execution);
    let over = ended(&core, "run:s1:1:1");
    let page = read_page(&core, "run:s1:1:1", None, 100);
    let ids = |answer: &Value| {
        answer["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&page).len(), 2, "{page}");
    assert_eq!(ids(&page), ids(&over));
    let (entries, _) = read_all(&core, "run:s1:1:1", None, 1);
    let (all, _) = read_all(&core, "run:s1:1:1", None, 200);
    assert_eq!(entries, all);
}

#[test]
fn a_page_says_there_is_more_only_when_the_next_one_has_an_entry() {
    let (fixture, core) = started("history-more");
    made(&core, "run:s1:1:1", "dev-a", "work", read_only());
    let run = run_of(&ended(&core, "run:s1:1:1"));
    fixture.sql(|db| db.execute("DELETE FROM run_events WHERE run_id = ?1", [&run]));
    say(&fixture, &run, "");
    keep_event(&fixture, &run, 1, json!({ "kind": "thinking" }));
    keep_event(&fixture, &run, 2, json!({ "kind": "something_else" }));

    // What is left is of a kind that is never given.
    let first = read_page(&core, "run:s1:1:1", None, 1);
    assert_eq!(first["entries"].as_array().unwrap().len(), 1, "{first}");
    assert_eq!(first["more"], false, "{first}");
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    let next = read_page(&core, "run:s1:1:1", Some(&cursor), 1);
    assert_eq!(
        (next["entries"].clone(), next["more"].clone()),
        (json!([]), json!(false))
    );
    assert_eq!(next["cursor"], first["cursor"]);

    // With an entry behind it, or words, there is more, and the next page has them.
    keep_event(&fixture, &run, 3, json!({ "kind": "tool_use" }));
    let first = read_page(&core, "run:s1:1:1", None, 1);
    assert_eq!(first["more"], true, "{first}");
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    let next = read_page(&core, "run:s1:1:1", Some(&cursor), 1);
    assert_eq!(seqs(next["entries"].as_array().unwrap(), &run), [3]);
    assert_eq!(next["more"], false, "{next}");
    fixture.sql(|db| {
        db.execute(
            "DELETE FROM run_events WHERE run_id = ?1 AND seq = 3",
            [&run],
        )
    });
    say(&fixture, &run, "words");
    let first = read_page(&core, "run:s1:1:1", None, 1);
    assert_eq!(first["more"], true, "{first}");
    let cursor = first["cursor"].as_str().unwrap().to_owned();
    let next = read_page(&core, "run:s1:1:1", Some(&cursor), 1);
    assert_eq!(
        text_of(next["entries"].as_array().unwrap(), &run),
        "words",
        "{next}"
    );
    assert_eq!(next["more"], false, "{next}");
}

#[test]
fn a_page_holds_no_more_entries_and_text_than_its_limits() {
    let (fixture, core) = started("history-limits");
    made(&core, "run:s1:1:1", "dev-a", "work", read_only());
    let run = run_of(&ended(&core, "run:s1:1:1"));
    fixture.sql(|db| db.execute("DELETE FROM run_events WHERE run_id = ?1", [&run]));
    for seq in 1..=205 {
        keep_event(&fixture, &run, seq, json!({ "kind": "thinking" }));
    }
    let words = "a".repeat(41_019);
    say(&fixture, &run, &words);

    // 100 entries unless asked, and never more than 200.
    for (query, entries) in [
        ("", 100),
        ("?limit=200", 200),
        ("?limit=201", 200),
        ("?limit=100000", 200),
    ] {
        let (status, page) = history(&core, "run:s1:1:1", query);
        assert_eq!(status, 200, "{page}");
        assert_eq!(
            page["entries"].as_array().unwrap().len(),
            entries,
            "{query}"
        );
        assert_eq!(page["more"], true, "{query}");
    }

    // The text of a page, over all its entries.
    let (mut entries, mut cursor, mut most) = (Vec::new(), None::<String>, 0);
    for limit in [1, 200, 3, 200, 1, 2].into_iter().cycle().take(100) {
        let page = read_page(&core, "run:s1:1:1", cursor.as_deref(), limit);
        let read = page["entries"].as_array().unwrap();
        let units: usize = read
            .iter()
            .filter_map(|entry| entry["text"].as_str())
            .map(|text| text.encode_utf16().count())
            .sum();
        assert!(units <= 32_000, "{units} units in one page");
        most = most.max(units);
        entries.extend(read.clone());
        cursor = page["cursor"].as_str().map(str::to_owned);
        if page["more"] == false {
            break;
        }
    }
    assert_eq!(most, 32_000);
    assert_eq!(text_of(&entries, &run), words);
    assert_eq!(seqs(&entries, &run), (1..=205).collect::<Vec<i64>>());
}

#[test]
fn a_history_is_refused_to_everyone_but_the_service_and_for_everything_but_an_attempt() {
    let fixture = Fixture::new("history-refused");
    let core = fixture.start();
    world(&core);
    let path = "/a2a/attempts/run:s1:1:1/history";
    // No service set up: not there, whoever asks.
    for bearer in [TOKEN, CORE_TOKEN_OF_SERVICE] {
        assert_eq!(http(core.address, "GET", path, bearer, None).0, 404);
    }
    drop(core);
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();

    let (task, pm_thread, pm_key) = delegated(
        &fixture,
        &core,
        "op-1",
        "a task that is no attempt [slow-cancel]",
    );
    made(&core, "run:s1:1:1", "qa-a", "work", read_only());
    let over = ended(&core, "run:s1:1:1");
    let thread = over["threadId"].as_str().unwrap().to_owned();
    assert_eq!(history(&core, "run:s1:1:1", "").0, 200);

    // Another credential learns nothing, not even whether there is such an attempt.
    let key = fixture.key_of(&thread);
    for bearer in [TOKEN, TOOL_TOKEN, &key, &pm_key, "", "wrong"] {
        for path in [path, "/a2a/attempts/unknown/history"] {
            assert_eq!(
                http(core.address, "GET", path, bearer, None),
                (401, Value::Null),
                "{bearer}"
            );
        }
    }
    let missing = (404, "attempt_not_found".to_owned());
    for other in [
        "unknown",
        &thread,
        &pm_thread,
        &task,
        over["taskId"].as_str().unwrap(),
        &run_of(&over),
    ] {
        assert_eq!(error_code(&history(&core, other, "")), missing, "{other}");
    }
    assert_eq!(service(&core, "POST", path, json!({})).0, 405);
    assert_eq!(
        service(
            &core,
            "GET",
            &format!("/runs/{}", run_of(&over)),
            Value::Null
        )
        .0,
        401
    );

    // Cancelled before it was made: an attempt, with nothing to read.
    done(&core, "POST", "/a2a/attempts/early/cancel", json!({}));
    let early = read_page(&core, "early", None, 10);
    assert_eq!(
        (
            early["entries"].clone(),
            early["runs"].clone(),
            early["ended"].clone()
        ),
        (json!([]), json!([]), json!(true))
    );

    // An archived conversation is still read; a deleted one is not.
    done_retired(&core, &thread, "archived");
    assert_eq!(history(&core, "run:s1:1:1", "").0, 200);
    fixture.sql(|db| {
        db.execute(
            "UPDATE retired_threads SET reason = 'deleted' WHERE thread_id = ?1",
            [&thread],
        )
    });
    assert_eq!(error_code(&history(&core, "run:s1:1:1", "")), missing);

    // A lapsed credential: the file names another, read afresh with no restart.
    let config = json!({ "url": "http://127.0.0.1:9", "toolToken": TOOL_TOKEN, "coreToken": "service-new-token" });
    fs::write(
        fixture.db.parent().unwrap().join("task-service.json"),
        config.to_string(),
    )
    .unwrap();
    assert_eq!(history(&core, "early", "").0, 401);
    assert_eq!(
        http(
            core.address,
            "GET",
            "/a2a/attempts/early/history",
            "service-new-token",
            None
        )
        .0,
        200
    );
}

fn done_retired(core: &Core, thread: &str, reason: &str) {
    let path = format!("/a2a/threads/{thread}/retired");
    assert_eq!(
        http(
            core.address,
            "PUT",
            &path,
            TOKEN,
            Some(json!({ "reason": reason }))
        )
        .0,
        204
    );
}

/// One Windows folder as the shells of a person's machine write it.
fn written_as(path: &str) -> [String; 5] {
    let slashed = path.replace('\\', "/");
    let (drive, rest) = slashed.split_once(":/").unwrap();
    let drive = drive.to_ascii_lowercase();
    [
        path.to_owned(),
        format!("/{drive}/{rest}"),
        format!("/mnt/{drive}/{rest}"),
        path.replace('\\', r"\\"),
        path.to_ascii_uppercase().replace('\\', "//"),
    ]
}

/// The same folder with each space escaped, as Git Bash, WSL, PowerShell and cmd have it.
fn escaped(path: &str) -> [String; 4] {
    let [_, bash, wsl, ..] = written_as(path);
    [
        bash.replace(' ', r"\ "),
        wsl.replace(' ', r"\ "),
        path.replace(' ', "` "),
        path.replace(' ', "^ "),
    ]
}

#[test]
fn the_folders_and_secrets_core_knows_stay_unread_however_they_are_written() {
    let mut placed = Placed::new("history-hidden", &[]);
    // Folders with a space in their names, which only Core's own list can hide past it.
    let place = placed.outside.0.join("Taro Example").join("notes");
    let trees = placed.outside.0.join("wt dir").join("trees");
    let other = placed.outside.0.join("Hanako Sato").join("My Place");
    // Named by the file, though no run can use it: there is no such folder.
    let unusable = placed.outside.0.join("Gone Away").join("Old Notes");
    // Listed no more; only the record of a worktree made there tells of it.
    let removed = placed.outside.0.join("Past Work");
    let removed_trees = placed.outside.0.join("Past Work.worktrees");
    // And one whose worktree folder had a name of its own.
    let own_trees = placed.outside.0.join("Past Trees Kept Here");
    fs::create_dir_all(&place).unwrap();
    fs::create_dir_all(&other).unwrap();
    let file = placed.fixture.db.parent().unwrap().join("work-places.json");
    let places = json!({ "places": [
        { "name": "spaced", "path": place, "worktrees": trees },
        { "name": "second", "path": other },
        { "name": "gone", "path": unusable },
    ] });
    fs::write(file, places.to_string()).unwrap();
    placed.restart();
    let listed = done(placed.core(), "GET", "/a2a/agents", Value::Null);
    assert_eq!(listed["places"].as_array().unwrap().len(), 2, "{listed}");

    made(placed.core(), "run:s1:1:1", "dev-a", "work", read_only());
    let over = ended(placed.core(), "run:s1:1:1");
    let (run, thread) = (run_of(&over), over["threadId"].as_str().unwrap().to_owned());
    let key = placed.fixture.key_of(&thread);
    let session = "provider-session-5f0c9a";
    placed.fixture.sql(|db| {
        db.execute(
            "UPDATE runs SET session_id = ?2 WHERE id = ?1",
            params![run, session],
        )
    });

    let native = "native-session-8b41d7";
    placed.fixture.sql(|db| {
        db.execute(
            "INSERT INTO provider_sessions
               (id, thread_id, provider_id, native_session_id, settings, state, last_run_id, opened_at_ms)
             VALUES ('past-session', ?1, 'session-synthetic', ?2, '{}', 'closed', ?3, 0)",
            params![thread, native, run],
        )
    });
    for (id, trees) in [("w1", &removed_trees), ("w2", &own_trees)] {
        let worktree = trees.join(id);
        placed.fixture.sql(|db| {
            db.execute(
                "INSERT INTO worktrees
                   (id, place, reference, run, task, path, branch, base_commit, state)
                 VALUES (?1, 'past', 'r', ?1, 'task', ?2, 'b', 'c', 'removed')",
                params![id, worktree.to_str().unwrap()],
            )
        });
    }

    let mut secrets = vec![key, session.to_owned(), native.to_owned()];
    for folder in [
        &place,
        &trees,
        &other,
        &unusable,
        &removed,
        &removed_trees,
        &own_trees,
    ] {
        let file = folder.join("f.md");
        let file = file.to_str().unwrap();
        secrets.extend(written_as(file));
        secrets.extend(escaped(file));
    }
    // A drive after a word or an escape, as quoted text and compiler arguments have it.
    let glued = [
        (r"a\n", r"C:\Users\hanako\x"),
        ("-I", r"C:\Users\hanako\inc"),
    ];
    let mut words = String::new();
    let mut shown = String::new();
    for (before, secret) in secrets
        .iter()
        .map(|secret| ("", secret.as_str()))
        .chain(glued)
    {
        words.push_str(&format!("see {before}{secret} end\n"));
        shown.push_str(&format!(
            "see {before}{} end\n",
            "*".repeat(secret.encode_utf16().count())
        ));
    }
    say(&placed.fixture, &run, &words);
    let (entries, _) = read_all(placed.core(), "run:s1:1:1", None, 200);
    assert_eq!(text_of(&entries, &run), shown);
}

/// The most of one run's text a history gives, in UTF-16 units.
const MOST: usize = 262_144;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The run's text as read to the end, the entries marked as cut, and the cursor there.
fn read_run(core: &Core, run: &str) -> (String, usize, String) {
    let (entries, end) = read_all(core, "run:s1:1:1", None, 200);
    let marked: Vec<usize> = (0..entries.len())
        .filter(|&at| entries[at].get("truncated").is_some())
        .collect();
    if !marked.is_empty() {
        assert_eq!(marked, [entries.len() - 1], "only the last one is marked");
        assert_eq!(entries[marked[0]]["truncated"], true);
    }
    (text_of(&entries, run), marked.len(), end)
}

#[test]
fn a_history_gives_the_start_of_a_long_text_and_says_that_it_was_cut() {
    let (fixture, core) = started("history-cut");
    made(&core, "run:s1:1:1", "dev-a", "work", read_only());
    let run = run_of(&ended(&core, "run:s1:1:1"));
    fixture.sql(|db| db.execute("DELETE FROM run_events WHERE run_id = ?1", [&run]));

    // Exactly the most is whole; one more is cut, also between the units of one character.
    for (words, given, cut) in [
        ("a".repeat(MOST), "a".repeat(MOST), 0),
        ("a".repeat(MOST + 1), "a".repeat(MOST), 1),
        ("あ".repeat(MOST), "あ".repeat(MOST), 0),
        ("あ".repeat(MOST + 1), "あ".repeat(MOST), 1),
        ("😀".repeat(MOST / 2), "😀".repeat(MOST / 2), 0),
        (
            format!("a{}", "😀".repeat(MOST / 2)),
            format!("a{}", "😀".repeat(MOST / 2 - 1)),
            1,
        ),
        ("語".repeat(600_000), "語".repeat(MOST), 1),
    ] {
        say(&fixture, &run, &words);
        let (read, marked, end) = read_run(&core, &run);
        assert_eq!(
            (units(&read), marked),
            (units(&given), cut),
            "{}",
            units(&words)
        );
        assert!(read == given);
        // There is nothing after the cut, and no cursor leads there.
        let after = read_page(&core, "run:s1:1:1", Some(&end), 200);
        assert_eq!(
            (after["entries"].clone(), after["more"].clone()),
            (json!([]), json!(false))
        );
        let start = end.rsplit_once('.').unwrap().0;
        for past in [units(&given) + 1, units(&words) + 1] {
            let query = format!("?after={start}.{past}");
            assert_eq!(
                error_code(&history(&core, "run:s1:1:1", &query)),
                (400, "invalid_cursor".to_owned())
            );
        }
    }

    // What begins before the cut and ends after it is hidden as far as it is given.
    let thread = attempt_of(&core, "run:s1:1:1")["threadId"]
        .as_str()
        .unwrap()
        .to_owned();
    for secret in [TOKEN, &thread, r"C:\Users\someone\secret.txt"] {
        for before in [1, secret.len() / 2, secret.len() - 1] {
            let head = format!("{} ", "a".repeat(MOST - before - 1));
            say(&fixture, &run, &format!("{head}{secret} tail"));
            let (read, marked, _) = read_run(&core, &run);
            assert_eq!(marked, 1);
            assert!(
                read == format!("{head}{}", "*".repeat(before)),
                "{secret} {before}"
            );
        }
    }
}

#[test]
fn a_page_looks_at_a_bounded_number_of_kept_events_and_loses_none() {
    let (fixture, core) = started("history-rows");
    made(&core, "run:s1:1:1", "dev-a", "work", read_only());
    let run = run_of(&ended(&core, "run:s1:1:1"));
    fixture.sql(|db| db.execute("DELETE FROM run_events WHERE run_id = ?1", [&run]));
    say(&fixture, &run, "words");
    fixture.sql(|db| {
        db.execute(
            "WITH RECURSIVE n(seq) AS (SELECT 1 UNION ALL SELECT seq + 1 FROM n WHERE seq < 900)
             INSERT INTO run_events (run_id, seq, output_at, payload)
             SELECT ?1, seq, 0, '{\"kind\":\"something_else\"}' FROM n",
            [&run],
        )
    });
    keep_event(&fixture, &run, 901, json!({ "kind": "thinking" }));
    let first = read_page(&core, "run:s1:1:1", None, 200);
    assert_eq!(
        (first["entries"].clone(), first["more"].clone()),
        (json!([]), json!(true))
    );
    let (entries, _) = read_all(&core, "run:s1:1:1", None, 200);
    assert_eq!(seqs(&entries, &run), [901]);
    assert_eq!(text_of(&entries, &run), "words");
}

/// Far above what an ordinary request takes, also in a debug build on a busy machine.
const ANSWERS_WITHIN: Duration = Duration::from_secs(3);

#[test]
fn core_keeps_answering_while_long_histories_are_read_at_once() {
    let (fixture, core) = started("history-busy");
    made(&core, "run:s1:1:1", "dev-a", "work", read_only());
    let run = run_of(&ended(&core, "run:s1:1:1"));
    // 8 MiB, of which much looks like something to hide.
    let line = "see /home/a/b and C:\\Users\\a\\b or words 語😀\n";
    say(&fixture, &run, &line.repeat((8 << 20) / line.len()));

    let stop = std::sync::atomic::AtomicBool::new(false);
    let pages = std::sync::atomic::AtomicUsize::new(0);
    let order = std::sync::atomic::Ordering::SeqCst;
    let mut slowest = Duration::ZERO;
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let mut cursor = None::<String>;
                while !stop.load(order) {
                    let page = read_page(&core, "run:s1:1:1", cursor.as_deref(), 200);
                    cursor =
                        (page["more"] == true).then(|| page["cursor"].as_str().unwrap().to_owned());
                    pages.fetch_add(1, order);
                }
            });
        }
        // Stops the readers also when something here fails.
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _stop = Stop(&stop);
        let began = Instant::now();
        let mut asked = 0;
        while asked < 40 || pages.load(order) < 12 {
            assert!(
                began.elapsed() < Duration::from_secs(60),
                "{} pages",
                pages.load(order)
            );
            // One that reads and one that writes.
            let one = Instant::now();
            attempt_of(&core, "run:s1:1:1");
            slowest = slowest.max(one.elapsed());
            let one = Instant::now();
            thread(&core, "qa-a");
            slowest = slowest.max(one.elapsed());
            asked += 1;
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    println!(
        "slowest ordinary request: {slowest:?}, history pages: {}",
        pages.load(order)
    );
    assert!(slowest < ANSWERS_WITHIN, "{slowest:?}");
}
