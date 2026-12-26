//! Records where Core was slow: a request that took long, a long wait for or hold of the
//! database connection, and the async runtime not getting to run. Lines go to standard
//! error and to `slow.log` beside the database, because the launcher keeps no error output.
//! A line names a route template or a source line, never a path, a query or a body.
//!
//! Recording must not add to what it records: a line is handed to a thread of its own, and
//! is dropped, and counted, when that thread cannot keep up.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::ops::{Deref, DerefMut};
use std::panic::Location;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, LockResult, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{MatchedPath, Request};
use axum::middleware::Next;
use axum::response::Response;

const SLOW_REQUEST: Duration = Duration::from_secs(2);
const SLOW_LOCK: Duration = Duration::from_secs(1);
const SLOW_TICK: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(500);
/// The file is moved to `slow.log.old` before it would pass this, so the two stay small.
const MAX_BYTES: u64 = 1 << 20;
/// Lines waiting to be written. More than this many are dropped.
const WAITING: usize = 256;

static LOG: OnceLock<Writer> = OnceLock::new();

/// Sets where the lines are kept. Nothing is created until something is slow.
pub(crate) fn init(database: &Path) {
    let path = database.with_file_name("slow.log");
    let _ = LOG.set(Writer::start(WAITING, move |line| {
        eprint!("slow: {line}");
        append(&path, &line, MAX_BYTES);
    }));
}

/// The one thread that writes, so that no two rotate or append at once.
struct Writer {
    lines: SyncSender<String>,
    dropped: Arc<AtomicU64>,
}

impl Writer {
    fn start(waiting: usize, mut write: impl FnMut(String) + Send + 'static) -> Self {
        let (lines, received) = sync_channel::<String>(waiting);
        let dropped = Arc::new(AtomicU64::new(0));
        let missed = dropped.clone();
        std::thread::spawn(move || {
            for line in received {
                let count = missed.swap(0, Ordering::Relaxed);
                if count > 0 {
                    write(stamped(&format!("{count} lines were dropped")));
                }
                write(line);
            }
        });
        Self { lines, dropped }
    }

    /// Never waits.
    fn send(&self, line: &str) {
        if self.lines.try_send(stamped(line)).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn stamped(line: &str) -> String {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis());
    format!("{at} {line}\n")
}

fn note(line: &str) {
    if let Some(log) = LOG.get() {
        log.send(line);
    }
}

/// Appends within `max` bytes. Where the full file cannot be moved aside, the line is left
/// out rather than letting the file grow.
fn append(path: &Path, line: &str, max: u64) {
    let size = fs::metadata(path).map_or(0, |file| file.len());
    if size > 0 && size + line.len() as u64 > max && fs::rename(path, path.with_extension("log.old")).is_err() {
        return;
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn scratch(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("grimoire-core-slow-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_stuck_writer_holds_up_nobody_and_says_what_it_lost() {
        let (release, held) = channel::<()>();
        let (written, lines) = channel::<String>();
        let writer = Writer::start(2, move |line| {
            let _ = held.recv_timeout(Duration::from_secs(20));
            let _ = written.send(line);
        });
        let started = Instant::now();
        for _ in 0..1000 {
            writer.send("x");
        }
        assert!(started.elapsed() < Duration::from_secs(5), "sending waited for the writer");
        drop(release);
        drop(writer);
        let lines: Vec<String> = lines.iter().collect();
        assert!(lines.len() < 10, "{}", lines.len());
        assert!(lines.iter().any(|line| line.contains("lines were dropped")), "{lines:?}");
    }

    #[test]
    fn neither_file_passes_the_limit() {
        let folder = scratch("rotate");
        let path = folder.join("slow.log");
        for index in 0..100 {
            append(&path, &format!("line {index:03}\n"), 64);
        }
        for file in [&path, &path.with_extension("log.old")] {
            assert!(fs::metadata(file).unwrap().len() <= 64, "{}", file.display());
        }
        assert!(fs::read_to_string(&path).unwrap().contains("line 099"));
        let _ = fs::remove_dir_all(folder);
    }

    #[test]
    fn a_file_that_cannot_be_moved_aside_stops_growing() {
        let folder = scratch("stuck");
        let path = folder.join("slow.log");
        fs::create_dir(path.with_extension("log.old")).unwrap();
        for _ in 0..100 {
            append(&path, "a line\n", 64);
        }
        assert!(fs::metadata(&path).unwrap().len() <= 64);
        let _ = fs::remove_dir_all(folder);
    }
}
