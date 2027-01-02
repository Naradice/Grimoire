mod a2a;
mod a2a_choice;
mod a2a_follow;
mod a2a_handoff;
mod a2a_http;
mod a2a_remote;
mod a2a_serve;
mod unattended;
mod a2a_inbox;
mod a2a_service;
mod a2a_spawn;
mod agents;
mod agents_http;
mod attempts;
mod ceiling;
mod database_path;
mod delivery;
mod events;
mod git;
mod inbox_tools;
mod knowledge;
mod knowledge_http;
mod migration;
#[cfg(windows)]
mod process_descendants;
mod process_ownership;
mod project_launch;
mod profiles;
mod profiles_http;
mod provider;
mod provider_acp;
mod provider_acp_session;
mod provider_app_server;
mod provider_cli_ndjson;
mod provider_codex_session;
mod provider_http;
mod provider_sdk_worker;
mod provider_session;
mod provider_usage;
mod plan_limits;
mod sessions;
mod slow;
mod thread_execution;
mod turn_images;
mod work_places;
mod worktrees;
mod services;
mod services_http;
mod task_service;
mod task_waits;
mod triggers;
mod sessions_http;
mod runs;
mod workflow;
mod workflow_http;

use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Serialize;
use std::convert::Infallible;
use std::env;
use std::hint::black_box;
use std::io;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::watch;

use events::CatchUp;
use process_ownership::{CancelledProcess, HandleDiagnostics, ProcessRegistry, SpawnedProcess};
use runs::{RunState, Runs, Snapshot, ThreadRun};

struct AppState {
    token: String,
    runs: Runs,
    knowledge: knowledge::KnowledgeStore,
    processes: ProcessRegistry,
    sessions: provider_session::LiveSessions,
    usage: Arc<provider_usage::ProviderUsage>,
    providers: provider::ProviderRegistry,
    run_cancels: provider_http::ActiveRunCancels,
    delivery_backend: &'static str,
    /// Whether this Core runs the workers that start tasks and wakes: `GRIMOIRE_CORE_A2A` is not `0`.
    scheduler: bool,
    launch_secrets: thread_execution::LaunchSecrets,
    inbox_tools: inbox_tools::InboxTools,
    services: services::Services,
    task_service: task_service::TaskService,
    triggers_file: std::path::PathBuf,
    places: work_places::Places,
    repositories: worktrees::Repositories,
    shutdown: watch::Sender<bool>,
}

/// Raised when a change to the HTTP API would break the plugin that speaks it.
const API_VERSION: u32 = 1;
/// Collaboration between agents' tasks: groups, dependencies, routing and budgets (Phase 3).
const CAPABILITIES: &[&str] = &["tasks.v3"];

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Version {
    api_version: u32,
    version: &'static str,
    /// What this Core can do beyond what `api_version` promises; a plugin looks for what it needs.
    capabilities: &'static [&'static str],
    tool_server: inbox_tools::ToolServer,
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

fn main() -> ExitCode {
    if let Some(code) = process_ownership::maybe_run_synthetic_mode() {
        return code;
    }
    if let Some(code) = provider_acp::maybe_run_synthetic_acp_provider() {
        return code;
    }
    if let Some(code) = provider_cli_ndjson::maybe_run_synthetic_cli_ndjson_provider() {
        return code;
    }
    if let Some(code) = provider_app_server::maybe_run_synthetic_app_server_provider() {
        return code;
    }
    if let Some(code) = provider_sdk_worker::maybe_run_synthetic_sdk_worker() {
        return code;
    }
    if let Some(code) = provider_codex_session::maybe_run_synthetic_codex_session() {
        return code;
    }
    if let Some(code) = provider_acp_session::maybe_run_synthetic_acp_session() {
        return code;
    }
    if let Some(code) = provider_usage::maybe_run_synthetic_usage() {
        return code;
    }
    if let Some(code) = provider_session::maybe_run_synthetic_session_provider() {
        return code;
    }
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        eprintln!("Could not initialize the Core runtime.");
        return ExitCode::FAILURE;
    };
    match runtime.block_on(serve()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

async fn serve() -> Result<(), &'static str> {
    const ADDRESS_ERROR: &str =
        "Provide an explicit loopback address and port (127.0.0.1 or [::1]).";
    let mut args = env::args_os().skip(1);
    let address: SocketAddr = args
        .next()
        .and_then(|arg| arg.into_string().ok())
        .filter(|arg| {
            matches!(arg.rsplit_once(':'), Some(("127.0.0.1" | "[::1]", _)))
        })
        .and_then(|arg| arg.parse().ok())
        .ok_or(ADDRESS_ERROR)?;
    if args.next().is_some() {
        return Err(ADDRESS_ERROR);
    }

    let token = env::var("GRIMOIRE_CORE_TOKEN")
        .ok()
        .filter(|token| token.len() == 64 && token.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("Set GRIMOIRE_CORE_TOKEN to a 64-digit hexadecimal token.")?;
    let retention = match env::var("GRIMOIRE_CORE_EVENT_RETENTION") {
        Err(env::VarError::NotPresent) => Some(1024),
        value => value
            .ok()
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|value| *value > 0),
    }
    .ok_or("Set GRIMOIRE_CORE_EVENT_RETENTION to a positive integer.")?;
    let backend_mode = optional_env("GRIMOIRE_CORE_FIXTURE_DELIVERY_BACKEND")?;
    let delivery_faults = optional_env("GRIMOIRE_CORE_FIXTURE_DELIVERY_FAULTS")?;
    let backends = delivery::Backends::configure(backend_mode.as_deref(), delivery_faults.as_deref())
        .ok_or("Invalid fixture delivery backend configuration.")?;
    let db_path = database_path::fixture_path().ok_or(
        "Set GRIMOIRE_CORE_DB_PATH to a safe absolute file path directly in LOCALAPPDATA/Grimoire-next-dev/db (Grimoire-ops/db for an operational vault).",
    )?;
    // One database has one writer: a second Core would reconcile the first one's
    // live runs as orphans. Held until this process ends.
    let _writer_lock = lock_database(&db_path)?;
    slow::init(&db_path);
    let providers = provider::ProviderRegistry::from_env()?;
    let inbox_tools = inbox_tools::InboxTools::from_env()?;
    let listener = bind_loopback(address)
        .await
        .map_err(|_| "Could not bind the loopback listener.")?;
    let external_listener = external_listener().await?;
    let runs = Runs::open(&db_path, retention).map_err(|_| "Could not initialize the fixture database.")?;
    runs.reconcile_orphan_provider_runs()
        .map_err(|_| "Could not reconcile orphan provider runs.")?;
    a2a::recover_at_startup(&runs).map_err(|_| "Could not recover A2A actions and waits.")?;
    runs.reconcile_orphan_sessions(backends.selected())
        .map_err(|_| "Could not reconcile orphan provider sessions.")?;
    inbox_tools.restore(&runs);
    task_waits::recover_at_startup(&runs).map_err(|_| "Could not recover queued wakes.")?;
    let task_service = task_service::TaskService::new(db_path.parent().unwrap_or(std::path::Path::new("")));
    let triggers_file = db_path.with_file_name(triggers::FILE_NAME);
    let places = work_places::Places::new(db_path.parent().unwrap_or(std::path::Path::new("")));
    let services = services::Services::new(
        db_path.parent().map_or_else(|| "services".into(), |dir| dir.join("services")),
    );
    services.reconcile(&runs).map_err(|_| "Could not reconcile managed services.")?;
    let (shutdown_signal, mut shutdown_listener) = watch::channel(false);
    let state = Arc::new(AppState {
        token,
        runs,
        knowledge: knowledge::KnowledgeStore::new(),
        processes: ProcessRegistry::new(),
        sessions: provider_session::LiveSessions::default(),
        usage: Arc::new(provider_usage::ProviderUsage::new(db_path.with_file_name("usage.json"))),
        providers,
        run_cancels: provider_http::ActiveRunCancels::new(),
        delivery_backend: backends.selected(),
        scheduler: env::var_os("GRIMOIRE_CORE_A2A").is_none_or(|v| v != "0"),
        launch_secrets: Default::default(),
        inbox_tools,
        services,
        task_service,
        triggers_file,
        places,
        repositories: Default::default(),
        shutdown: shutdown_signal,
    });
    let unfinished = state.clone();
    std::thread::spawn(move || worktrees::resume_removals(&unfinished));
    let app = Router::new()
        .route(
            "/health/live",
            get(|| async { Json(Health { status: "live" }) }),
        )
        .route(
            "/health/ready",
            get(|| async { Json(Health { status: "ready" }) }),
        )
        .route(
            "/version",
            get(|State(state): State<Arc<AppState>>| async move {
                let tool_server = tokio::task::spawn_blocking(move || state.inbox_tools.tool_server()).await;
                tool_server.map(|tool_server| {
                    Json(Version {
                        api_version: API_VERSION,
                        version: env!("CARGO_PKG_VERSION"),
                        capabilities: CAPABILITIES,
                        tool_server,
                    })
                })
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
            }),
        )
        .route("/fixtures/thread-run", post(create_thread_run))
        .route("/fixtures/runs/{id}/advance", post(advance_run))
        .route("/fixtures/processes", post(spawn_synthetic_process))
        .route(
            "/fixtures/processes/{id}/cancel",
            post(cancel_synthetic_process),
        )
        .route("/fixtures/diagnostics/handles", get(handle_diagnostics))
        .route("/runs/{id}", get(read_run))
        .route("/snapshot", get(snapshot))
        .route("/events", get(catch_up))
        .route("/events/stream", get(stream_events))
        .route("/admin/shutdown", post(shutdown))
        .merge(provider_http::routes())
        .merge(sessions_http::routes())
        .merge(provider_usage::routes())
        .merge(profiles_http::routes())
        .merge(agents_http::routes())
        .merge(workflow_http::routes())
        .merge(knowledge_http::routes())
        .merge(migration::routes())
        .merge(inbox_tools::routes())
        .merge(services_http::routes())
        .merge(triggers::routes())
        .merge(a2a_http::routes())
        .merge(a2a_remote::http::routes())
        .merge(a2a_serve::operator::routes())
        .merge(a2a_serve::secretary::http::operator_routes())
        .layer(middleware::from_fn_with_state(state.clone(), authenticate))
        // Added after the layer: a thread's key opens these, not Core's token.
        .merge(inbox_tools::tool_routes())
        .merge(services_http::tool_routes())
        .merge(a2a_http::tool_routes())
        .merge(task_service::tool_routes())
        // A registered secretary's own token opens these.
        .merge(a2a_serve::secretary::http::routes())
        // The Task service's own credential opens these, and nothing else.
        .merge(task_waits::routes(state.clone()))
        // Outermost, so that every route is timed.
        .layer(middleware::from_fn(slow::time_requests))
        .with_state(state.clone());

    let bound = listener
        .local_addr()
        .map_err(|_| "Could not read the listener address.")?;
    println!("{bound}");
    provider_usage::start(&state.usage);
    // Not awaited: it ends with the runtime.
    tokio::spawn(slow::watch_runtime());
    let worker = tokio::spawn(reconcile_deliveries(state.clone(), backends));
    let retries = tokio::spawn(inbox_tools::keep_retrying(state.clone()));
    let watching = tokio::spawn(services_http::keep_watching(state.clone()));
    // The one scheduler worker. `GRIMOIRE_CORE_A2A=0` keeps tasks recorded, wakes nobody, and has new
    // delegated work refused (`a2a_spawn::scheduler_refusal`).
    let scheduling = state.scheduler
        .then(|| tokio::spawn(a2a_service::run_worker(state.clone())));
    let waking = scheduling.is_some().then(|| tokio::spawn(task_waits::run_worker(state.clone())));
    let external = scheduling.is_some().then(|| tokio::spawn(a2a_remote::sync::run_worker(state.clone())));
    // What a trigger registers is work to be started, so it follows the scheduler.
    let triggering = scheduling.is_some().then(|| tokio::spawn(triggers::run_worker(state.clone())));
    // External A2A clients, on a listener of their own, only where the person asked for it.
    let serving = match external_listener {
        Some((listener, base)) => {
            let router = a2a_serve::protocol::router(state.clone(), base);
            let mut stopping = state.shutdown.subscribe();
            Some(tokio::spawn(async move {
                let stop = async move {
                    let _ = stopping.wait_for(|stopping| *stopping).await;
                };
                if axum::serve(listener, router).with_graceful_shutdown(stop).await.is_err() {
                    eprintln!("The A2A listener stopped.");
                }
            }))
        }
        None => None,
    };
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = shutdown_listener.wait_for(|stopping| *stopping).await;
        })
        .await;
    state.shutdown.send_replace(true);
    let worker_result = worker.await;
    let _ = retries.await;
    let _ = watching.await;
    if let Some(scheduling) = scheduling {
        let _ = scheduling.await;
    }
    if let Some(waking) = waking {
        let _ = waking.await;
    }
    if let Some(serving) = serving {
        let _ = serving.await;
    }
    if let Some(external) = external {
        let _ = external.await;
    }
    if let Some(triggering) = triggering {
        let _ = triggering.await;
    }
    let shutdown_state = state.clone();
    let _ = tokio::task::spawn_blocking(move || {
        sessions_http::end_all(&shutdown_state);
        shutdown_state.processes.shutdown_all();
    }).await;
    worker_result.map_err(|_| "Core delivery worker failed.")??;
    result.map_err(|_| "Core listener failed.")
}

fn lock_database(db_path: &std::path::Path) -> Result<std::fs::File, &'static str> {
    let mut name = db_path.as_os_str().to_owned();
    name.push(".lock");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).write(true);
    // Exclusive, and removed by Windows however the process ends.
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options.share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    const IN_USE: &str = "Another Grimoire Core is already using this database.";
    let file = options.open(name).map_err(|_| IN_USE)?;
    #[cfg(not(windows))]
    file.try_lock().map_err(|_| IN_USE)?;
    Ok(file)
}

fn optional_env(name: &str) -> Result<Option<String>, &'static str> {
    match env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err("Invalid fixture delivery backend configuration."),
    }
}

async fn reconcile_deliveries(
    state: Arc<AppState>,
    mut backends: delivery::Backends,
) -> Result<(), &'static str> {
    let mut stopping = state.shutdown.subscribe();
    let mut interval = tokio::time::interval(Duration::from_millis(250));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stopping.wait_for(|stopping| *stopping) => return Ok(()),
            _ = interval.tick() => {}
        }
        let worker_state = state.clone();
        let result = tokio::task::spawn_blocking(move || {
            let outcome = worker_state.runs.reconcile(&mut backends);
            (backends, outcome)
        }).await;
        let Ok((returned, outcome)) = result else {
            state.shutdown.send_replace(true);
            return Err("Core delivery worker failed.");
        };
        backends = returned;
        if outcome.is_err() {
            eprintln!("Could not reconcile fixture deliveries. Retrying.");
        }
    }
}

/// `GRIMOIRE_CORE_A2A_LISTEN` names the address external A2A clients are served on, and the address
/// the cards give unless `GRIMOIRE_CORE_A2A_PUBLIC_URL` does. It is always an address of this
/// computer: reaching it from elsewhere, with TLS, is a proxy's or a tunnel's work.
async fn external_listener() -> Result<Option<(TcpListener, String)>, &'static str> {
    let Ok(wanted) = env::var("GRIMOIRE_CORE_A2A_LISTEN") else { return Ok(None) };
    let address: SocketAddr = wanted
        .parse()
        .ok()
        .filter(|address: &SocketAddr| address.ip().is_loopback())
        .ok_or("GRIMOIRE_CORE_A2A_LISTEN must be a loopback address and port.")?;
    let listener = bind_loopback(address).await.map_err(|_| "Could not bind the A2A listener.")?;
    let bound = listener.local_addr().map_err(|_| "Could not read the A2A listener address.")?;
    let base = match env::var("GRIMOIRE_CORE_A2A_PUBLIC_URL") {
        Ok(url) => a2a_remote::client::checked_url(&url, false)
            .map_err(|_| "GRIMOIRE_CORE_A2A_PUBLIC_URL must be https, or http to this computer.")?
            .to_string(),
        Err(_) => format!("http://{bound}"),
    };
    Ok(Some((listener, base)))
}

async fn bind_loopback(address: SocketAddr) -> io::Result<TcpListener> {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use tokio::net::TcpSocket;
        use windows_sys::Win32::Networking::WinSock::{
            SO_EXCLUSIVEADDRUSE, SOCKET_ERROR, SOL_SOCKET, WSAGetLastError, setsockopt,
        };

        let socket = if address.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        let enabled = 1i32;
        // Windows permits overlapping binds with address reuse unless this socket is exclusive.
        // The socket and the integer option value stay live for the duration of setsockopt.
        let result = unsafe {
            setsockopt(
                socket.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&enabled as *const i32).cast(),
                size_of::<i32>() as i32,
            )
        };
        if result == SOCKET_ERROR {
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        socket.bind(address)?;
        socket.listen(1024)
    }
    #[cfg(not(windows))]
    TcpListener::bind(address).await
}

async fn shutdown(State(state): State<Arc<AppState>>) -> Json<Health> {
    state.shutdown.send_replace(true);
    Json(Health {
        status: "shutting_down",
    })
}

async fn authenticate(
    State(state): State<Arc<AppState>>,
    request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if !has_token(request.headers(), &state.token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

fn has_token(headers: &HeaderMap, expected: &str) -> bool {
    let values = headers.get_all(header::AUTHORIZATION);
    let mut values = values.iter();
    let Some((scheme, token)) = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
    else {
        return false;
    };
    if values.next().is_some()
        || !scheme.eq_ignore_ascii_case("Bearer")
        || token.len() != expected.len()
    {
        return false;
    }
    // Compare all bytes of a same-length token before deciding whether it matches.
    let mut difference = 0;
    for (actual, expected) in token.bytes().zip(expected.bytes()) {
        difference |= black_box(actual ^ expected);
    }
    difference == 0
}

async fn create_thread_run(
    State(state): State<Arc<AppState>>,
) -> Result<(StatusCode, Json<ThreadRun>), StatusCode> {
    let (created, fixture) = database_call(move || state.runs.create_fixture()).await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(fixture)))
}

async fn read_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<ThreadRun>, StatusCode> {
    // `?after=<seq>`: only the events the reader has not seen.
    let after = query
        .as_deref()
        .and_then(|query| query.split('&').find_map(|pair| pair.strip_prefix("after=")))
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    database_call(move || state.runs.get_with_events(&id, after))
        .await?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn advance_run(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<RunState>, StatusCode> {
    database_call(move || state.runs.advance(&id))
        .await?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn spawn_synthetic_process(
    State(state): State<Arc<AppState>>,
) -> Result<(StatusCode, Json<SpawnedProcess>), StatusCode> {
    let spawned = tokio::task::spawn_blocking(move || state.processes.spawn_synthetic())
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((StatusCode::CREATED, Json(spawned)))
}

async fn cancel_synthetic_process(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<CancelledProcess>, StatusCode> {
    tokio::task::spawn_blocking(move || state.processes.cancel(&id))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn handle_diagnostics(
    State(state): State<Arc<AppState>>,
) -> Result<Json<HandleDiagnostics>, StatusCode> {
    let sessions = state.sessions.len();
    state
        .processes
        .diagnostics()
        .map(|mut diagnostics| {
            diagnostics.active_jobs += sessions;
            Json(diagnostics)
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn snapshot(
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
) -> Result<Json<Snapshot>, StatusCode> {
    let project_id = agents_http::parse_optional_query_param(query.as_deref(), "projectId")
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Some(ref pid) = project_id {
        if pid.is_empty()
            || pid.len() > 128
            || pid.contains(&state.token)
            || !pid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    database_call(move || state.runs.snapshot(project_id.as_deref()))
        .await
        .map(Json)
}

async fn catch_up(
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
) -> Result<Json<CatchUp>, Response> {
    let cursor = query_cursor(query.as_deref()).map_err(IntoResponse::into_response)?;
    replay(state, cursor).await.map(Json)
}

async fn stream_events(
    State(state): State<Arc<AppState>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    // Browsers keep the original URL on reconnect and send their newer cursor as a header.
    let cursor = match headers.get("last-event-id") {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse().ok())
            .ok_or(StatusCode::BAD_REQUEST),
        None => query_cursor(query.as_deref()),
    }
    .map_err(IntoResponse::into_response)?;

    // Register first, so commits concurrent with the replay query are visible in one or both sources.
    let live = state.runs.subscribe();
    let stopping = state.shutdown.subscribe();
    let replay = replay(state, cursor).await?.events.into_iter();
    let stream = futures_util::stream::unfold(
        (replay, live, stopping, cursor),
        |(mut replay, mut live, mut stopping, last_sent_seq)| async move {
            let event = match replay.next() {
                Some(event) => event,
                None => loop {
                    let event = tokio::select! {
                        biased;
                        _ = stopping.wait_for(|stopping| *stopping) => return None,
                        event = live.recv() => event.ok()?,
                    };
                    if event.seq > last_sent_seq {
                        break event;
                    }
                },
            };
            let frame = Event::default()
                .id(event.seq.to_string())
                .event(&event.event_type)
                .json_data(&event)
                .ok()?;
            Some((Ok::<_, Infallible>(frame), (replay, live, stopping, event.seq)))
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

fn query_cursor(query: Option<&str>) -> Result<u64, StatusCode> {
    let mut cursors = query.unwrap_or_default().split('&').filter_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        (key == "cursor").then_some(value)
    });
    let cursor = cursors.next().unwrap_or("0");
    if cursors.next().is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    cursor.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

async fn replay(state: Arc<AppState>, cursor: u64) -> Result<CatchUp, Response> {
    database_call(move || state.runs.catch_up(cursor))
        .await
        .map_err(IntoResponse::into_response)?
        .map_err(|error| (StatusCode::GONE, Json(error)).into_response())
}

async fn database_call<T: Send + 'static>(
    call: impl FnOnce() -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, StatusCode> {
    tokio::task::spawn_blocking(call)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
