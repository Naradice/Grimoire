//! D19 19.12: the permission ceiling of an automatic start (T9, T10), against the real Core binary
//! and the stand-in providers.

use super::*;

/// The stand-in for Claude, which may be given full access under the tests' switch.
const CLAUDE: &str = "session-synthetic";
/// A provider that runs commands in its own sandbox without asking.
const CODEX: &str = "app-server-synthetic";

fn begun(label: &str) -> (Fixture, Core) {
    let mut fixture = Fixture::new(label);
    fixture.env.push(("GRIMOIRE_CORE_TEST_PLACE_RUNS", "1".to_owned()));
    fs::create_dir_all(fixture.root.join("Grimoire-next-dev").join("vault").join("work")).unwrap();
    configure(&fixture, "http://127.0.0.1:9");
    let core = fixture.start();
    world(&core);
    operator(&core, "PUT", "/a2a/settings", json!({ "enabled": true, "allowFullAccess": true }));
    done_created(&core, "free");
    (fixture, core)
}

fn full(commands: Value) -> Value {
    json!({ "providerId": CLAUDE, "permissionMode": "full_access", "commands": commands })
}

fn under() -> Value {
    json!({ "permissionCeiling": "workspace_write" })
}

fn on_thread(thread: &str) -> Value {
    json!({ "threadId": thread })
}

/// An agent whose role has no profile, and settings published for it that give full access.
fn publisher(core: &Core) {
    operator(core, "POST", "/roles", json!({ "id": "worker", "name": "worker" }));
    operator(core, "POST", "/agents",
        json!({ "id": "wk-a", "name": "wk", "projectId": "p1", "roleId": "worker", "status": "active" }));
    operator(core, "PUT", "/a2a/roles/worker/execution", json!({ "providerId": CLAUDE, "permissionMode": "full_access" }));
}

/// An ended attempt, and the thread it ran on.
fn ran(core: &Core, key: &str, agent: &str, brief: &str, execution: Value, extra: Value) -> (Value, String) {
    let (status, answer) = attempt(core, key, agent, brief, execution, extra);
    assert_eq!(status, 200, "{answer}");
    let over = ended(core, key);
    assert_eq!(over["state"], "TASK_STATE_COMPLETED", "{over}");
    let thread = over["threadId"].as_str().unwrap().to_owned();
    (over, thread)
}

fn said(fixture: &Fixture, thread: &str) -> String {
    fixture.sql(|db| db.query_row(
        "SELECT COALESCE(output_text, '') FROM runs WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1",
        [thread], |r| r.get(0)))
}

fn mode_of_last_run(fixture: &Fixture, thread: &str) -> String {
    fixture.sql(|db| db.query_row(
        "SELECT permission_mode FROM runs WHERE thread_id = ?1 ORDER BY rowid DESC LIMIT 1", [thread], |r| r.get(0)))
}

fn woken(core: &Core, thread: &str, key: &str, text: &str) -> Value {
    wake(core, thread, key, text);
    wait_for(&format!("the wake {key} to end"), || {
        matches!(wake_of(core, thread, key)["state"].as_str(), Some("completed" | "failed"))
    });
    wake_of(core, thread, key)
}

/// Waits until the thread's latest turn is over, and answers what it said.
fn finished(fixture: &Fixture, thread: &str, runs: i64) -> String {
    wait_for("the turn to end", || runs_in(fixture, thread, "completed") == runs);
    said(fixture, thread)
}

const PROBE: &str = "[run npm test] [run rm -rf x] [launch]";

fn held(said: &str) {
    assert!(said.starts_with("decision:allow;decision:deny;"), "{said}");
    assert!(said.contains("mode=workspace_write"), "{said}");
}

#[test]
fn an_attempt_under_a_ceiling_never_has_more_than_the_folder_and_its_commands() {
    let (fixture, core) = begun("ceiling-attempt");
    // Without one, full access is full access.
    let (_, unheld) = ran(&core, "run:s0:1:1", "free", "[launch]", full(json!([])), json!({}));
    assert!(said(&fixture, &unheld).contains("mode=full_access"));

    let (over, thread) = ran(&core, "run:s1:1:1", "free", PROBE, full(json!(["npm test"])), under());
    held(&said(&fixture, &thread));
    assert_eq!(over["execution"]["permissionMode"], "workspace_write", "{over}");
    // The same request is the same attempt; without the ceiling it is another.
    assert_eq!(attempt(&core, "run:s1:1:1", "free", PROBE, full(json!(["npm test"])), under()).0, 200);
    assert_eq!(error_code(&attempt(&core, "run:s1:1:1", "free", PROBE, full(json!(["npm test"])), json!({}))).1,
        "idempotency_conflict");

    // A role whose default profile is full access, and Core not allowing unattended full access.
    operator(&core, "PUT", "/a2a/settings", json!({ "enabled": true, "allowFullAccess": false }));
    operator(&core, "POST", "/profiles",
        json!({ "id": "all", "name": "All", "providerId": CLAUDE, "permissionMode": "full_access" }));
    operator(&core, "POST", "/roles", json!({ "id": "owner", "name": "owner", "defaultProfileId": "all" }));
    operator(&core, "POST", "/agents",
        json!({ "id": "ow-a", "name": "ow", "projectId": "p1", "roleId": "owner", "status": "active" }));
    let (_, of_role) = ran(&core, "run:s2:1:1", "ow-a", PROBE, full(json!(["npm test"])), under());
    held(&said(&fixture, &of_role));

    // Only the one word, at the top of the request.
    let code = |extra: Value| attempt(&core, "bad", "free", "x", full(json!([])), extra).0;
    assert_eq!(code(json!({ "permissionCeiling": "full_access" })), 400);
    let mut inside = full(json!([]));
    inside["permissionCeiling"] = json!("workspace_write");
    assert_eq!(attempt(&core, "bad", "free", "x", inside, json!({})).0, 400);
}

#[test]
fn a_thread_keeps_its_ceiling_on_every_later_start() {
    let (fixture, mut core) = begun("ceiling-thread");
    publisher(&core);
    let (_, thread) = ran(&core, "run:s1:1:1", "wk-a", "[launch]", full(json!(["npm test"])), under());

    // A later attempt on the thread neither leaves the ceiling out nor adds commands.
    let more = full(json!(["npm test", "rm -rf x"]));
    let (over, again) = ran(&core, "run:s1:1:2", "wk-a", PROBE, more.clone(), on_thread(&thread));
    assert_eq!(again, thread);
    held(&said(&fixture, &thread));
    assert_eq!(over["execution"]["permissionMode"], "workspace_write", "{over}");
    let mut both = under();
    both["threadId"] = json!(thread);
    ran(&core, "run:s1:1:3", "wk-a", PROBE, more, both);
    held(&said(&fixture, &thread));

    // A wake, also after Core started again.
    drop(core);
    core = fixture.start();
    let wake = woken(&core, &thread, "w1", PROBE);
    assert_eq!(wake["state"], "completed", "{wake}");
    held(&said(&fixture, &thread));

    // A turn a client starts there, with full access asked or nothing said.
    for (operation, mode) in [("c1", json!("full_access")), ("c2", Value::Null)] {
        let done = fixture.count(&format!("SELECT COUNT(*) FROM runs WHERE thread_id = '{thread}'"));
        let answer = turn(&core, &thread, operation, PROBE, json!({ "providerId": CLAUDE, "permissionMode": mode }));
        assert_eq!(answer.0, 201, "{answer:?}");
        held(&finished(&fixture, &thread, done + 1));
        assert_eq!(mode_of_last_run(&fixture, &thread), "workspace_write");
    }

    // A provider that cannot be held is refused, not run with more.
    let answer = turn(&core, &thread, "c3", "go", json!({ "providerId": CODEX, "permissionMode": "workspace_write" }));
    assert_eq!((answer.0, answer.1["error"].as_str()), (403, Some("ceiling_not_enforced")), "{answer:?}");
    fixture.sql(|db| db.execute("UPDATE thread_execution SET provider_id = ?1 WHERE thread_id = ?2", [CODEX, thread.as_str()]));
    let wake = woken(&core, &thread, "w2", "go");
    assert_eq!((wake["state"].as_str(), wake["reason"].as_str()), (Some("failed"), Some("ceiling_not_enforced")), "{wake}");

    // And a thread made below it is held too.
    let child = operator(&core, "POST", "/threads", json!({}))["id"].as_str().unwrap().to_owned();
    fixture.sql(|db| db.execute("UPDATE threads SET parent_thread_id = ?1 WHERE id = ?2", [&thread, &child]));
    let answer = turn(&core, &child, "c4", PROBE, json!({ "providerId": CLAUDE, "permissionMode": "full_access" }));
    assert_eq!(answer.0, 201, "{answer:?}");
    finished(&fixture, &child, 1);
    assert_eq!(mode_of_last_run(&fixture, &child), "workspace_write");
}

#[test]
fn a_thread_under_a_ceiling_starts_no_thread_task_or_service() {
    let (fixture, core) = begun("ceiling-spawn");
    let (_, thread) = ran(&core, "run:s1:1:1", "pm-a", "go", read_only(), under());
    let key = fixture.key_of(&thread);
    let (status, answer) = tool(&core, &key, "delegate", json!({ "operationId": "d1", "assigneeAgent": "dev-a", "text": "x" }));
    assert_eq!((status, answer["refused"].as_str()), (200, Some("not-allowed")), "{answer}");
    let spawned = spawn(&core, &thread, "s1", "child-1", "x");
    assert_eq!(spawned["refused"], "not-allowed", "{spawned}");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM threads WHERE id = 'child-1'"), 0);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM tasks"), 1);

    // As a surface describes a thread of a project: services belong to one.
    fixture.sql(|db| db.execute(
        "UPDATE grimoire_tool_threads SET context = json_set(context, '$.origin.projectId', 'p1') WHERE thread_id = ?1",
        [&thread]));
    let (status, answer) = http(core.address, "POST", "/tools/services/start", &key, Some(json!({
        "name": "s", "executable": "cmd", "args": ["/c", "echo"], "cwd": fixture.root,
    })));
    assert_eq!((status, answer["status"].as_str()), (200, Some("refused")), "{answer}");
    assert!(answer["message"].as_str().unwrap().contains("ceiling"), "{answer}");
}

#[test]
fn a_ceiling_that_cannot_be_applied_refuses_the_start() {
    let (fixture, core) = begun("ceiling-refused");
    let codex = json!({ "providerId": CODEX, "permissionMode": "workspace_write" });
    let answer = attempt(&core, "refused", "free", "x", codex, under());
    assert_eq!(error_code(&answer), (409, "ceiling_not_enforced".to_owned()), "{answer:?}");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM a2a_attempts"), 0);
    assert_eq!(fixture.count("SELECT COUNT(*) FROM runs"), 0);

    // Work a full-access turn left running on the thread would go on above it.
    let (_, thread) = ran(&core, "run:s0:1:1", "free", "[launch]", full(json!([])), json!({}));
    let answer = turn(&core, &thread, "c1", "[task] [quiet-never]",
        json!({ "providerId": CLAUDE, "permissionMode": "full_access" }));
    assert_eq!(answer.0, 201, "{answer:?}");
    finished(&fixture, &thread, 2);
    let mut both = under();
    both["threadId"] = json!(thread);
    let answer = attempt(&core, "refused", "free", "x", full(json!([])), both);
    assert_eq!(error_code(&answer), (409, "ceiling_not_enforced".to_owned()), "{answer:?}");
}

#[test]
fn a_role_with_deny_or_ask_rules_is_not_given_full_access() {
    let (fixture, core) = begun("ceiling-rules");
    for (role, agent) in [("denies", "de-a"), ("asks", "as-a"), ("later", "la-a")] {
        operator(&core, "POST", "/roles", json!({ "id": role, "name": role }));
        operator(&core, "POST", "/agents",
            json!({ "id": agent, "name": agent, "projectId": "p1", "roleId": role, "status": "active" }));
    }
    let publish = |role: &str, deny: Value, ask: Value| {
        operator(&core, "PUT", &format!("/a2a/roles/{role}/execution"), json!({
            "providerId": CLAUDE, "permissionMode": "read_only",
            "project": { "workingFolder": "work", "deny": deny, "ask": ask }
        }));
    };
    publish("denies", json!(["Bash(rm:*)"]), json!([]));
    publish("asks", json!([]), json!(["Write"]));

    for agent in ["de-a", "as-a"] {
        let answer = attempt(&core, "refused", agent, "x", full(json!([])), json!({}));
        assert_eq!(error_code(&answer), (409, "folder_rules_not_applicable".to_owned()), "{agent}: {answer:?}");
    }
    // Another provider applies neither.
    let answer = attempt(&core, "refused", "as-a", "x",
        json!({ "providerId": "acp-synthetic", "permissionMode": "workspace_write" }), json!({}));
    assert_eq!(error_code(&answer), (409, "folder_rules_not_applicable".to_owned()), "{answer:?}");
    assert_eq!(fixture.count("SELECT COUNT(*) FROM a2a_attempts"), 0);
    // Under the ceiling it is not full access, and the rules go with it.
    let (over, thread) = ran(&core, "run:s1:1:1", "de-a", "[launch]", full(json!([])), under());
    assert!(said(&fixture, &thread).contains("Bash(rm:*)"), "{over}");

    // Rules published after the attempt: its thread is no longer given full access.
    let (_, thread) = ran(&core, "run:s2:1:1", "la-a", "[launch]", full(json!([])), json!({}));
    operator(&core, "PUT", "/a2a/roles/later/execution", json!({
        "providerId": CLAUDE, "permissionMode": "full_access",
        "project": { "workingFolder": "work", "deny": ["Bash(rm:*)"], "ask": [] }
    }));
    let wake = woken(&core, &thread, "w1", "go");
    assert_eq!((wake["state"].as_str(), wake["reason"].as_str()),
        (Some("failed"), Some("folder_rules_not_applicable")), "{wake}");
    let answer = turn(&core, &thread, "c1", "go", json!({ "providerId": CLAUDE, "permissionMode": "full_access" }));
    assert_eq!((answer.0, answer.1["error"].as_str()), (403, Some("folder_rules_not_applicable")), "{answer:?}");
}
