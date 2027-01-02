//! Managed services: processes a thread asks Core to start and that outlive its run.
//! Core starts them itself, so no run's job holds them. See `core/docs/managed-services.md`.

use crate::inbox_tools::{now, random_hex, register_notice};
use crate::AppState;
use crate::process_ownership::{service_alive, spawn_service, stop_service};
use crate::runs::Runs;
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// Under the 30 seconds the tool script waits for Core.
const LISTEN_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RUNNING_PER_PROJECT: i64 = 16;
const MAX_TAIL_LINES: usize = 500;
/// The end of a log is read, never the whole file.
const MAX_TAIL_BYTES: u64 = 256 * 1024;
const RECENT_ENDED: i64 = 20;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartRequest {
    pub name: String,
    pub executable: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub ports: Vec<u16>,
    #[serde(default)]
    pub replace: bool,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    initialize_table(tx)?;
    for (column, ddl) in [
        ("notify", "ALTER TABLE managed_services ADD COLUMN notify TEXT"),
        ("notified", "ALTER TABLE managed_services ADD COLUMN notified INTEGER NOT NULL DEFAULT 0"),
    ] {
        let exists = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('managed_services') WHERE name = ?1)",
            [column], |row| row.get::<_, bool>(0),
        )?;
        if !exists {
            tx.execute(ddl, [])?;
        }
    }
    Ok(())
}

fn initialize_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS managed_services (
            id TEXT PRIMARY KEY NOT NULL,
            project TEXT NOT NULL,
            name TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            executable TEXT NOT NULL,
            pid INTEGER,
            created INTEGER,
            state TEXT NOT NULL CHECK (state IN ('starting', 'running', 'exited', 'stopped', 'lost')),
            started_at INTEGER NOT NULL,
            ended_at INTEGER,
            exit_code INTEGER,
            stop_reason TEXT,
            notify TEXT,
            notified INTEGER NOT NULL DEFAULT 0
        );
        CREATE UNIQUE INDEX IF NOT EXISTS managed_services_live_name
            ON managed_services (project, name) WHERE state IN ('starting', 'running');",
    )
}

struct Row {
    id: String,
    name: String,
    pid: Option<u32>,
    created: u64,
    state: String,
    started_at: i64,
    ended_at: Option<i64>,
    exit_code: Option<i64>,
    stop_reason: Option<String>,
}

const ROW: &str = "SELECT id, name, pid, created, state, started_at, ended_at, exit_code, stop_reason \
                   FROM managed_services";

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: row.get(0)?,
        name: row.get(1)?,
        pid: row.get(2)?,
        created: row.get::<_, Option<i64>>(3)?.unwrap_or(0) as u64,
        state: row.get(4)?,
        started_at: row.get(5)?,
        ended_at: row.get(6)?,
        exit_code: row.get(7)?,
        stop_reason: row.get(8)?,
    })
}

impl Row {
    fn json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "pid": self.pid, "state": self.state,
            "startedAt": self.started_at, "endedAt": self.ended_at,
            "exitCode": self.exit_code, "stopReason": self.stop_reason,
        })
    }

    fn job_name(&self) -> String {
        job_name(&self.id)
    }
}

fn job_name(id: &str) -> String {
    format!("Grimoire-service-{id}")
}

pub(crate) struct Services {
    dir: PathBuf,
    /// Exit codes the waiting threads saw, by service id, until a refresh records them.
    exits: Arc<Mutex<HashMap<String, u32>>>,
    /// One start or stop at a time, so a name is never started twice.
    changing: Mutex<()>,
}

impl Services {
    pub(crate) fn new(dir: PathBuf) -> Self {
        Self { dir, exits: Arc::default(), changing: Mutex::default() }
    }

    /// A start that Core did not finish leaves no process to find again.
    pub(crate) fn reconcile(&self, runs: &Runs) -> rusqlite::Result<()> {
        runs.services_db().execute(
            "UPDATE managed_services SET state = 'lost', ended_at = ?1, stop_reason = 'core stopped while starting'
             WHERE state = 'starting'",
            [now()],
        )?;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    fn log_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.log"))
    }

    /// Records the end of every service of the project whose process has gone.
    fn refresh(&self, runs: &Runs, project: &str) -> rusqlite::Result<()> {
        let db = runs.services_db();
        let live: Vec<Row> = db
            .prepare(&format!("{ROW} WHERE project = ?1 AND state = 'running'"))?
            .query_map([project], row)?
            .collect::<Result<_, _>>()?;
        for service in live {
            let alive = service.pid.is_some_and(|pid| service_alive(pid, service.created));
            if alive {
                continue;
            }
            // The thread that waits on the process may still be recording its exit code.
            let mut code = None;
            for _ in 0..20 {
                code = self.exits.lock().unwrap_or_else(|poison| poison.into_inner()).remove(&service.id);
                if code.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let (state, reason) = match code {
                Some(_) => ("exited", "exited"),
                None => ("lost", "process not found"),
            };
            db.execute(
                "UPDATE managed_services SET state = ?2, ended_at = ?3, exit_code = ?4, stop_reason = ?5
                 WHERE id = ?1 AND state = 'running'",
                params![service.id, state, now(), code, reason],
            )?;
        }
        Ok(())
    }

    /// Notices every service whose process has gone, and tells whoever answers for it about
    /// an end nobody asked for: the parent of the thread that started it, or that thread itself.
    pub(crate) fn sweep(&self, state: &AppState) -> rusqlite::Result<()> {
        let projects: Vec<String> = {
            let db = state.runs.services_db();
            db.prepare("SELECT DISTINCT project FROM managed_services WHERE state = 'running'")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?
        };
        for project in projects {
            let _changing = self.lock();
            self.refresh(&state.runs, &project)?;
        }
        let unannounced: Vec<(Row, String, Option<String>)> = {
            let db = state.runs.services_db();
            db.prepare(&format!(
                "{ROW}, thread_id, notify FROM managed_services WHERE notified = 0
                 AND state IN ('exited', 'lost') AND stop_reason IN ('exited', 'process not found')"
            ).replacen(" FROM managed_services", "", 1))?
                .query_map([], |source| Ok((row(source)?, source.get(9)?, source.get(10)?)))?
                .collect::<Result<_, _>>()?
        };
        for (service, thread, notify) in unannounced {
            let notify: Value = notify.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or(Value::Null);
            let logs = read_tail(&self.log_path(&service.id), 5).unwrap_or_default();
            if self.announce(state, &service, &thread, &notify, &logs)? {
                state.runs.services_db().execute(
                    "UPDATE managed_services SET notified = 1 WHERE id = ?1", [&service.id],
                )?;
            }
        }
        Ok(())
    }

    fn announce(&self, state: &AppState, service: &Row, thread: &str, notify: &Value, logs: &[String]) -> rusqlite::Result<bool> {
        let starter = notify["conversationId"].as_str().unwrap_or_default();
        let parent = notify["parentConversationId"].as_str().filter(|parent| !parent.is_empty());
        let target_conversation = parent.unwrap_or(starter);
        if target_conversation.is_empty() {
            // Nobody to tell; there is nothing to retry either.
            return Ok(true);
        }
        let mut target = serde_json::Map::new();
        target.insert("conversationId".to_owned(), json!(target_conversation));
        // A parent's provider is not known here; only the starter's is.
        if parent.is_none() && let Some(provider) = notify["providerId"].as_str() {
            target.insert("providerId".to_owned(), json!(provider));
        }
        if let Some(vault) = notify["vaultName"].as_str() {
            target.insert("vaultName".to_owned(), json!(vault));
        }
        if let Some(vault) = notify["vaultId"].as_str() {
            target.insert("vaultId".to_owned(), json!(vault));
        }
        let key = format!("grimoire:{target_conversation}:service-{}", service.id);
        let how = match service.exit_code {
            Some(code) => format!("exited with code {code}"),
            None => "is gone, and Core did not see how it ended".to_owned(),
        };
        let mut request = json!({
            "source": {
                "system": "grimoire",
                "key": key,
                "displayName": notify["threadTitle"].as_str().unwrap_or("A thread").chars().take(200).collect::<String>(),
                "ref": target,
            },
            "deliverTo": {
                "mode": "adapter", "adapter": "grimoire", "target": target, "idempotencyGuarantee": "guaranteed",
            },
            "dangerLevel": "normal",
            "type": "task",
            "title": format!("Service {} stopped", service.name),
            "question": format!("The service {} {how}. Nobody asked it to stop.", service.name),
            "detail": if logs.is_empty() { "It wrote no output.".to_owned() } else { format!("Last output:\n{}", logs.join("\n")) },
        });
        if let Some(parent) = parent.filter(|_| !starter.is_empty()) {
            request["source"]["parentRef"] = json!(parent);
        }
        let noticed = register_notice(state, thread, None, &format!("service-exit-{}", service.id), &key, &request)?;
        Ok(!matches!(noticed, crate::inbox_tools::Noticed::NoInbox))
    }

    fn live(&self, runs: &Runs, project: &str, name: &str) -> rusqlite::Result<Option<Row>> {
        runs.services_db()
            .query_row(
                &format!("{ROW} WHERE project = ?1 AND name = ?2 AND state IN ('starting', 'running')"),
                [project, name],
                row,
            )
            .optional()
    }

    pub(crate) fn start(
        &self, runs: &Runs, project: &str, thread: &str, notify: &Value, request: StartRequest,
    ) -> rusqlite::Result<Value> {
        let refuse = |message: &str| Ok(json!({ "status": "refused", "message": message }));
        if !valid_name(&request.name) {
            return refuse("The name must be 1-64 characters: letters, digits, '-', '_' or '.'.");
        }
        let cwd = Path::new(&request.cwd);
        if !cwd.is_absolute() || !cwd.is_dir() {
            return refuse("cwd must be an absolute path to an existing directory.");
        }
        let Some(executable) = resolve_executable(&request.executable) else {
            return refuse("executable must be an absolute path, or the name of a program on PATH.");
        };
        if request.ports.contains(&0) || request.ports.len() > 8 {
            return refuse("ports must be at most 8 numbers between 1 and 65535.");
        }

        // A service is any command, run by Core with nobody asked: above a ceiling. Asked here so that
        // nothing is stopped for a `replace`, and again in the transaction that records the service.
        const CEILED: &str = "This thread runs under a permission ceiling, so it starts no service.";
        let ceiled = |tx: &rusqlite::Transaction<'_>| -> rusqlite::Result<bool> {
            Ok(crate::ceiling::of(tx, thread)?.is_some() || crate::a2a_serve::limit::holds_thread(tx, thread)?)
        };
        if runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((ceiled(tx)?, Vec::new())))? {
            return refuse(CEILED);
        }

        // What a developer left running after its grant stopped covering it starts nothing either.
        const LEFT: &str = "The secretary's authorization no longer covers this thread's work, so it starts no service.";
        if runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((crate::a2a_serve::secretary::cleanup::left_behind(tx, thread)?, Vec::new()))
        })? {
            return refuse(LEFT);
        }

        let _changing = self.lock();
        self.refresh(runs, project)?;
        if let Some(old) = self.live(runs, project, &request.name)? {
            if !request.replace {
                return refuse(&format!(
                    "{} is already running; pass replace to stop it and start again.", request.name,
                ));
            }
            self.stop_row(runs, &old, "replaced");
        }
        let running: i64 = runs.services_db().query_row(
            "SELECT COUNT(*) FROM managed_services WHERE project = ?1 AND state = 'running'",
            [project], |row| row.get(0),
        )?;
        if running >= MAX_RUNNING_PER_PROJECT {
            return refuse(&format!("This project already runs {MAX_RUNNING_PER_PROJECT} services; stop one first."));
        }

        let id = random_hex(8).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        crate::work_places::test_pause_at("hold-service");
        // With the check, so that a ceiling is given to the thread before this or not at all: a thread
        // with a service is not new.
        let refused = runs.with_transaction(|tx| {
            if ceiled(tx)? {
                return Ok((true, Vec::new()));
            }
            tx.execute(
                "INSERT INTO managed_services (id, project, name, thread_id, executable, state, started_at, notify)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'starting', ?6, ?7)",
                params![id, project, request.name, thread, executable.to_string_lossy(), now(), notify.to_string()],
            )?;
            Ok::<_, rusqlite::Error>((false, Vec::new()))
        })?;
        if refused {
            return refuse(CEILED);
        }
        let spawned = fs::create_dir_all(&self.dir).and_then(|()| {
            let exits = self.exits.clone();
            let key = id.clone();
            spawn_service(&executable, &request.args, cwd, &job_name(&id), &self.log_path(&id), move |code| {
                exits.lock().unwrap_or_else(|poison| poison.into_inner()).insert(key, code);
            })
        });
        let process = match spawned {
            Ok(process) => process,
            Err(error) => {
                runs.services_db().execute(
                    "UPDATE managed_services SET state = 'exited', ended_at = ?2, stop_reason = ?3 WHERE id = ?1",
                    params![id, now(), "could not start"],
                )?;
                return Ok(json!({ "status": "failed", "id": id, "message": format!("Could not start: {error}") }));
            }
        };
        runs.services_db().execute(
            "UPDATE managed_services SET state = 'running', pid = ?2, created = ?3 WHERE id = ?1",
            params![id, process.pid, process.created as i64],
        )?;

        let mut status = "running";
        let deadline = Instant::now() + LISTEN_TIMEOUT;
        'wait: for port in &request.ports {
            let address = SocketAddr::from(([127, 0, 0, 1], *port));
            loop {
                if !service_alive(process.pid, process.created) {
                    status = "exited";
                    break 'wait;
                }
                if TcpStream::connect_timeout(&address, Duration::from_millis(250)).is_ok() {
                    break;
                }
                if Instant::now() >= deadline {
                    status = "failed_to_listen";
                    break 'wait;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        if status == "exited" {
            self.refresh(runs, project)?;
        }
        Ok(json!({ "status": status, "id": id, "pid": process.pid, "state": self.state_of(runs, &id)? }))
    }

    fn state_of(&self, runs: &Runs, id: &str) -> rusqlite::Result<String> {
        runs.services_db().query_row("SELECT state FROM managed_services WHERE id = ?1", [id], |row| row.get(0))
    }

    /// Stops the row's process and records it. Callers hold the changing lock.
    fn stop_row(&self, runs: &Runs, service: &Row, reason: &str) -> bool {
        let gone = match service.pid {
            Some(pid) => stop_service(pid, service.created, &service.job_name(), STOP_TIMEOUT),
            None => true,
        };
        if gone {
            self.exits.lock().unwrap_or_else(|poison| poison.into_inner()).remove(&service.id);
            let _ = runs.services_db().execute(
                "UPDATE managed_services SET state = 'stopped', ended_at = ?2, stop_reason = ?3
                 WHERE id = ?1 AND state IN ('starting', 'running')",
                params![service.id, now(), reason],
            );
        }
        gone
    }

    pub(crate) fn stop(&self, runs: &Runs, project: &str, name: &str) -> rusqlite::Result<Value> {
        self.stop_as(runs, project, name, "stopped by a thread")
    }

    pub(crate) fn stop_as(&self, runs: &Runs, project: &str, name: &str, reason: &str) -> rusqlite::Result<Value> {
        let _changing = self.lock();
        self.refresh(runs, project)?;
        let Some(service) = self.live(runs, project, name)? else {
            return Ok(json!({ "status": "not_running", "message": format!("{name} is not running.") }));
        };
        if !self.stop_row(runs, &service, reason) {
            return Ok(json!({ "status": "failed", "id": service.id, "message": "The process did not stop in time." }));
        }
        Ok(json!({ "status": "stopped", "id": service.id, "state": self.state_of(runs, &service.id)? }))
    }

    pub(crate) fn status(&self, runs: &Runs, project: &str, name: Option<&str>) -> rusqlite::Result<Value> {
        self.refresh(runs, project)?;
        let db = runs.services_db();
        let mut statement = db.prepare(&format!(
            "{ROW} WHERE project = ?1 AND (?2 IS NULL OR name = ?2)
             ORDER BY (state IN ('starting', 'running')) DESC, started_at DESC LIMIT ?3"
        ))?;
        let rows: Vec<Value> = statement
            .query_map(params![project, name, MAX_RUNNING_PER_PROJECT + RECENT_ENDED], row)?
            .map(|row| row.map(|row| row.json()))
            .collect::<Result<_, _>>()?;
        Ok(json!({ "status": "ok", "services": rows }))
    }

    pub(crate) fn logs(&self, runs: &Runs, project: &str, name: &str, tail: usize) -> rusqlite::Result<Value> {
        let id: Option<String> = runs.services_db()
            .query_row(
                "SELECT id FROM managed_services WHERE project = ?1 AND name = ?2 ORDER BY started_at DESC LIMIT 1",
                [project, name], |row| row.get(0),
            )
            .optional()?;
        let Some(id) = id else {
            return Ok(json!({ "status": "not_found", "message": format!("No service named {name}.") }));
        };
        let lines = read_tail(&self.log_path(&id), tail.clamp(1, MAX_TAIL_LINES)).unwrap_or_default();
        Ok(json!({ "status": "ok", "id": id, "lines": lines }))
    }
}

impl Runs {
    #[track_caller]
    pub(crate) fn services_db(&self) -> crate::slow::TimedGuard<'_, rusqlite::Connection> {
        self.connection.lock().unwrap_or_else(|poison| poison.into_inner())
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// An absolute path as given, or a bare program name found on PATH. Never a relative path.
fn resolve_executable(executable: &str) -> Option<PathBuf> {
    let path = Path::new(executable);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_owned());
    }
    if executable.is_empty() || executable.contains(['/', '\\', ':']) {
        return None;
    }
    let names = [executable.to_owned(), format!("{executable}.exe")];
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| candidate.is_file())
}

fn read_tail(path: &Path, lines: usize) -> std::io::Result<Vec<String>> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let start = length.saturating_sub(MAX_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(MAX_TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut all: Vec<&str> = text.lines().collect();
    if start > 0 && !all.is_empty() {
        // The first line is cut by the read.
        all.remove(0);
    }
    let skip = all.len().saturating_sub(lines);
    Ok(all[skip..].iter().map(|line| (*line).to_owned()).collect())
}
