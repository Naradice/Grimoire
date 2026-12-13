use rusqlite::types::Type;
use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DurableEvent {
    pub seq: u64,
    pub event_type: String,
    thread_id: String,
    run_id: String,
    payload: Value,
    created_at_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EventWindow {
    watermark: u64,
    min_retained_seq: u64,
}

#[derive(Serialize)]
pub(crate) struct ResyncRequired {
    error: &'static str,
    reason: &'static str,
    #[serde(flatten)]
    window: EventWindow,
}

#[derive(Serialize)]
pub(crate) struct CatchUp {
    pub events: Vec<DurableEvent>,
    #[serde(flatten)]
    window: EventWindow,
}

pub(crate) fn initialize(transaction: &Transaction<'_>) -> rusqlite::Result<()> {
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS durable_events (
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            event_type TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS durable_event_window (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            min_retained_seq INTEGER NOT NULL
        );
        INSERT INTO durable_event_window (id, min_retained_seq) VALUES (1, 0)
        ON CONFLICT(id) DO NOTHING;",
    )
}

pub(crate) fn append(
    transaction: &Transaction<'_>,
    event_type: &str,
    thread_id: &str,
    run_id: &str,
    payload: Value,
) -> rusqlite::Result<DurableEvent> {
    let created_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
        .ok_or(rusqlite::Error::InvalidQuery)?;
    transaction.execute(
        "INSERT INTO durable_events (event_type, thread_id, run_id, payload_json, created_at_ms)
        VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            event_type,
            thread_id,
            run_id,
            payload.to_string(),
            created_at_ms
        ],
    )?;
    Ok(DurableEvent {
        seq: u64::try_from(transaction.last_insert_rowid()).map_err(|_| rusqlite::Error::InvalidQuery)?,
        event_type: event_type.to_owned(),
        thread_id: thread_id.to_owned(),
        run_id: run_id.to_owned(),
        payload,
        created_at_ms,
    })
}

pub(crate) fn prune(transaction: &Transaction<'_>, retention: i64) -> rusqlite::Result<()> {
    transaction.execute(
        "DELETE FROM durable_events WHERE seq < (
            SELECT seq FROM durable_events ORDER BY seq DESC LIMIT 1 OFFSET ?1
        )",
        [retention - 1],
    )?;
    transaction.execute(
        "UPDATE durable_event_window SET min_retained_seq = (
            SELECT COALESCE(MIN(seq), 0) FROM durable_events
        ) WHERE id = 1",
        [],
    )?;
    Ok(())
}

pub(crate) fn window(transaction: &Transaction<'_>) -> rusqlite::Result<EventWindow> {
    transaction.query_row(
        "SELECT (SELECT COALESCE(MAX(seq), 0) FROM durable_events), min_retained_seq
        FROM durable_event_window WHERE id = 1",
        [],
        |row| {
            Ok(EventWindow {
                watermark: row.get(0)?,
                min_retained_seq: row.get(1)?,
            })
        },
    )
}

pub(crate) fn after(
    transaction: &Transaction<'_>,
    cursor: u64,
) -> rusqlite::Result<Result<CatchUp, ResyncRequired>> {
    let window = window(transaction)?;
    let reason = if cursor > window.watermark {
        Some("cursor_ahead_of_watermark")
    } else if cursor < window.min_retained_seq.saturating_sub(1) {
        Some("cursor_before_retention")
    } else {
        None
    };
    if let Some(reason) = reason {
        return Ok(Err(ResyncRequired {
            error: "resync_required",
            reason,
            window,
        }));
    }

    let mut statement = transaction.prepare(
        "SELECT seq, event_type, thread_id, run_id, payload_json, created_at_ms
        FROM durable_events WHERE seq > ?1 ORDER BY seq",
    )?;
    let events = statement
        .query_map([cursor], |row| {
            let payload: String = row.get(4)?;
            Ok(DurableEvent {
                seq: row.get(0)?,
                event_type: row.get(1)?,
                thread_id: row.get(2)?,
                run_id: row.get(3)?,
                payload: serde_json::from_str(&payload).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(4, Type::Text, Box::new(error))
                })?,
                created_at_ms: row.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Ok(CatchUp { events, window }))
}
