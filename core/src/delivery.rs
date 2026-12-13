use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug)]
enum Fault {
    ReadTimeout,
    Timeout,
    ServerError,
    DropAfterWrite,
    Conflict,
}

pub(crate) struct Backends {
    faults: VecDeque<Fault>,
    synthetic: bool,
}

impl Backends {
    pub(crate) fn configure(mode: Option<&str>, faults: Option<&str>) -> Option<Self> {
        let synthetic = match mode {
            None | Some("local") => false,
            Some("synthetic") => true,
            _ => return None,
        };
        let faults = match faults {
            None => VecDeque::new(),
            Some(list) if synthetic => list
                .split(',')
                .map(|fault| match fault {
                    "read_timeout" => Some(Fault::ReadTimeout),
                    "timeout" => Some(Fault::Timeout),
                    "500" => Some(Fault::ServerError),
                    "network_drop_after_write" => Some(Fault::DropAfterWrite),
                    "conflict" => Some(Fault::Conflict),
                    _ => None,
                })
                .collect::<Option<_>>()?,
            Some(_) => return None,
        };
        Some(Self { faults, synthetic })
    }

    pub(crate) fn selected(&self) -> &'static str {
        if self.synthetic { "synthetic" } else { "local" }
    }

    pub(crate) fn for_intent(&mut self, intent: &Intent) -> impl Backend + '_ {
        ReceiptBackend {
            faults: (intent.backend == "synthetic").then_some(&mut self.faults),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Intent {
    pub id: i64,
    pub thread_id: String,
    pub kind: String,
    pub subject_id: String,
    pub backend: String,
    pub status: String,
    pub attempts: i64,
    pub last_result: Option<String>,
}

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS delivery_journal (
            id INTEGER PRIMARY KEY,
            thread_id TEXT NOT NULL REFERENCES threads(id),
            kind TEXT NOT NULL CHECK (kind IN ('child_completed', 'inbox_answered')),
            subject_id TEXT NOT NULL,
            backend TEXT NOT NULL CHECK (backend IN ('local', 'synthetic')),
            status TEXT NOT NULL DEFAULT 'pending'
                CHECK (status IN ('pending', 'delivered', 'unknown', 'failed')),
            attempts INTEGER NOT NULL DEFAULT 0,
            last_result TEXT,
            UNIQUE (kind, subject_id)
        );
        CREATE INDEX IF NOT EXISTS delivery_by_thread ON delivery_journal (thread_id, id);
        CREATE INDEX IF NOT EXISTS delivery_unresolved ON delivery_journal (id)
            WHERE status IN ('pending', 'unknown');
        CREATE TABLE IF NOT EXISTS delivery_receipts (
            intent_id INTEGER PRIMARY KEY REFERENCES delivery_journal(id),
            queryable INTEGER NOT NULL CHECK (queryable IN (0, 1))
        );",
    )
}

pub(crate) fn enqueue(
    tx: &Transaction<'_>,
    thread_id: &str,
    kind: &str,
    subject_id: &str,
    backend: &str,
) -> rusqlite::Result<i64> {
    tx.query_row(
        "INSERT INTO delivery_journal (thread_id, kind, subject_id, backend)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (kind, subject_id) DO UPDATE SET subject_id = excluded.subject_id
         WHERE delivery_journal.thread_id = excluded.thread_id
         RETURNING id",
        params![thread_id, kind, subject_id, backend],
        |row| row.get(0),
    )
}

const SELECT: &str = "SELECT id, thread_id, kind, subject_id, backend, status, attempts, last_result
    FROM delivery_journal";

fn read_intent(row: &rusqlite::Row<'_>) -> rusqlite::Result<Intent> {
    Ok(Intent {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        kind: row.get(2)?,
        subject_id: row.get(3)?,
        backend: row.get(4)?,
        status: row.get(5)?,
        attempts: row.get(6)?,
        last_result: row.get(7)?,
    })
}

pub(crate) fn for_scope(db: &Connection, thread_id: Option<&str>) -> rusqlite::Result<Vec<Intent>> {
    let mut statement = match thread_id {
        Some(_) => db.prepare(&format!("{SELECT} WHERE thread_id = ?1 ORDER BY id"))?,
        None => db.prepare(&format!("{SELECT} WHERE ?1 IS NULL ORDER BY id"))?,
    };
    statement.query_map([thread_id], read_intent)?
        .collect()
}

pub(crate) fn unresolved(db: &Connection) -> rusqlite::Result<Vec<Intent>> {
    db.prepare(&format!("{SELECT} WHERE status IN ('pending', 'unknown') ORDER BY id"))?
        .query_map([], read_intent)?
        .collect()
}

pub(crate) fn claim(db: &Connection, id: i64) -> rusqlite::Result<bool> {
    // Commit before the side effect. A crash anywhere after this point permits lookup only.
    Ok(db.execute(
        "UPDATE delivery_journal
         SET status = 'unknown', attempts = attempts + 1, last_result = 'in_flight'
         WHERE id = ?1 AND status = 'pending'",
        [id],
    )? == 1)
}

pub(crate) fn record(
    tx: &Transaction<'_>,
    intent: &Intent,
    status: &str,
    result: &str,
) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE delivery_journal SET status = ?1, last_result = ?2
         WHERE id = ?3 AND status = 'unknown' AND attempts = ?4",
        params![status, result, intent.id, intent.attempts],
    )? == 1)
}

pub(crate) enum Lookup {
    Delivered,
    Unconfirmed,
    Retry,
}

pub(crate) enum SendResult {
    Delivered,
    // Only backends that can guarantee a repeat is safe may return Retry.
    Retry(&'static str),
    Unknown,
    Conflict,
}

pub(crate) trait Backend {
    fn lookup(&mut self, db: &Connection, intent: &Intent) -> rusqlite::Result<Lookup>;
    fn send(&mut self, db: &Connection, intent: &Intent) -> rusqlite::Result<SendResult>;
}

// The Local receiver records a durable receipt. The synthetic receiver uses the
// same contract and a separately committed write to simulate an external effect.
struct ReceiptBackend<'a> {
    faults: Option<&'a mut VecDeque<Fault>>,
}

impl Backend for ReceiptBackend<'_> {
    fn lookup(&mut self, db: &Connection, intent: &Intent) -> rusqlite::Result<Lookup> {
        if let Some(faults) = &mut self.faults
            && matches!(faults.front(), Some(Fault::ReadTimeout))
        {
            faults.pop_front();
            return Ok(Lookup::Retry);
        }
        let found: bool = db.query_row(
            "SELECT queryable FROM delivery_receipts WHERE intent_id = ?1",
            [intent.id],
            |row| row.get(0),
        ).optional()?.unwrap_or(false);
        Ok(if found { Lookup::Delivered } else { Lookup::Unconfirmed })
    }

    fn send(&mut self, db: &Connection, intent: &Intent) -> rusqlite::Result<SendResult> {
        let fault = self.faults.as_mut().and_then(|faults| match faults.front() {
            Some(Fault::ReadTimeout) => None,
            _ => faults.pop_front(),
        });
        let queryable = match fault {
            Some(Fault::Timeout) => return Ok(SendResult::Retry("timeout_before_write")),
            Some(Fault::ServerError) => return Ok(SendResult::Retry("500_before_write")),
            Some(Fault::Conflict) => return Ok(SendResult::Conflict),
            Some(Fault::DropAfterWrite) => false,
            Some(Fault::ReadTimeout) | None => true,
        };
        db.execute(
            "INSERT INTO delivery_receipts (intent_id, queryable) VALUES (?1, ?2)
             ON CONFLICT(intent_id) DO NOTHING",
            params![intent.id, queryable],
        )?;
        Ok(if queryable { SendResult::Delivered } else { SendResult::Unknown })
    }
}
