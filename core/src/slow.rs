//! Records where Core was slow: a request that took long, a long wait for or hold of the
//! database connection, and the async runtime not getting to run. Lines go to standard
//! error and to `slow.log` beside the database, because the launcher keeps no error output.
//! A line names a route template or a source line, never a path, a query or a body.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::sync::{LockResult, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;

const SLOW_REQUEST: Duration = Duration::from_secs(2);
const SLOW_LOCK: Duration = Duration::from_secs(1);
const SLOW_TICK: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(500);
/// The file is moved to `slow.log.old` beyond this, so the two stay small.
const MAX_BYTES: u64 = 1 << 20;

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Sets where the lines are kept. Nothing is created until something is slow.
pub(crate) fn init(database: &Path) {
    let _ = FILE.set(database.with_file_name("slow.log"));
}

fn note(line: &str) {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis());
    eprintln!("slow: {line}");
    if let Some(path) = FILE.get() {
        append(path, &format!("{at} {line}\n"));
    }
}

fn append(path: &Path, line: &str) {
    if fs::metadata(path).is_ok_and(|file| file.len() >= MAX_BYTES) {
        let _ = fs::rename(path, path.with_extension("log.old"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

/// Times one request, also one whose caller leaves before the answer.
struct Timed {
    method: String,
    route: String,
    started: Instant,
    answered: Option<u16>,
}

impl Drop for Timed {
    fn drop(&mut self) {
        let took = self.started.elapsed();
        if took < SLOW_REQUEST {
            return;
        }
        let end = self.answered.map_or_else(|| "caller left".to_owned(), |status| status.to_string());
        note(&format!("request {} {} took {} ms ({end})", self.method, self.route, took.as_millis()));
    }
}

pub(crate) async fn time_requests(request: Request, next: Next) -> Response {
    let mut timed = Timed {
        method: request.method().to_string(),
        route: request
            .extensions()
            .get::<MatchedPath>()
            .map_or_else(|| "(no route)".to_owned(), |path| path.as_str().to_owned()),
        started: Instant::now(),
        answered: None,
    };
    let response = next.run(request).await;
    timed.answered = Some(response.status().as_u16());
    response
}

/// Every request is served on one thread, so anything that blocks it delays them all.
pub(crate) async fn watch_runtime() {
    loop {
        let started = Instant::now();
        tokio::time::sleep(TICK).await;
        let late = started.elapsed().saturating_sub(TICK);
        if late >= SLOW_TICK {
            note(&format!("the async runtime could not run for {} ms", late.as_millis()));
        }
    }
}

/// A mutex that says who waited long for it and who held it long.
pub(crate) struct TimedMutex<T>(Mutex<T>);

pub(crate) struct TimedGuard<'a, T> {
    // Taken out in `drop`, so that the line is written after the lock is let go.
    guard: Option<MutexGuard<'a, T>>,
    taken: Instant,
    by: &'static Location<'static>,
}

impl<T> TimedMutex<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(Mutex::new(value))
    }

    /// As `Mutex::lock`.
    #[track_caller]
    pub(crate) fn lock(&self) -> LockResult<TimedGuard<'_, T>> {
        let by = Location::caller();
        let asked = Instant::now();
        let held = self.0.lock();
        let waited = asked.elapsed();
        if waited >= SLOW_LOCK {
            note(&format!("{}:{} waited {} ms for the database", by.file(), by.line(), waited.as_millis()));
        }
        let wrap = |guard| TimedGuard { guard: Some(guard), taken: Instant::now(), by };
        match held {
            Ok(guard) => Ok(wrap(guard)),
            Err(poisoned) => Err(PoisonError::new(wrap(poisoned.into_inner()))),
        }
    }
}

impl<T> Deref for TimedGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.guard.as_ref().expect("held until dropped")
    }
}

impl<T> DerefMut for TimedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.guard.as_mut().expect("held until dropped")
    }
}

impl<T> Drop for TimedGuard<'_, T> {
    fn drop(&mut self) {
        let held = self.taken.elapsed();
        drop(self.guard.take());
        if held >= SLOW_LOCK {
            note(&format!("{}:{} held the database for {} ms", self.by.file(), self.by.line(), held.as_millis()));
        }
    }
}
