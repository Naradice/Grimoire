//! The history of one attempt, for the Task service (`core/docs/task-service.md`, "History"): the
//! state of its runs, what they did and what they said. Read from Core's own records each time;
//! nothing is copied or kept for it.
//!
//! An answer is built field by field. No thread id, session, error text, tool input or tool result
//! is ever read into it, and what a run said is masked for what looks like one of them.

use super::{INTERRUPTED, Refused, refused, run, runs_of, view};
use crate::AppState;
use axum::Json;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// Entries of one page.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 200;
/// Text, in UTF-16 code units (what `outputAt` counts): of one entry, and of all entries of a page.
const MAX_CHUNK: usize = 8_000;
const MAX_PAGE_TEXT: usize = 32_000;
/// The newest runs whose state a page gives.
const MAX_RUNS: usize = 200;

struct Query {
    after: Option<String>,
    limit: usize,
}

/// `after` and `limit`, each at most once, and nothing else. A cursor needs no percent-encoding.
fn query_of(raw: Option<&str>) -> Result<Query, Refused> {
    let unusable = || {
        refused(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "The query is not readable.",
        )
    };
    let (mut after, mut limit) = (None, None);
    for pair in raw
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty())
    {
        match pair.split_once('=') {
            Some(("after", value)) if after.is_none() => after = Some(value.to_owned()),
            Some(("limit", value))
                if limit.is_none()
                    && !value.is_empty()
                    && value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                // Too many digits for a number is simply more than the maximum.
                let asked = value.parse::<usize>().unwrap_or(MAX_LIMIT);
                if asked == 0 {
                    return Err(unusable());
                }
                limit = Some(asked.min(MAX_LIMIT));
            }
            _ => return Err(unusable()),
        }
    }
    Ok(Query {
        after,
        limit: limit.unwrap_or(DEFAULT_LIMIT),
    })
}

// ---- The cursor -------------------------------------------------------------------------------

/// Where a reader is: in which run, after which of its events, and how far into its text.
#[derive(Default)]
struct Cursor {
    run: String,
    seq: i64,
    text: usize,
}

/// Ties a cursor to the attempt it was given for, so that one is not read into another by mistake.
fn mark(key: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    digest.as_ref()[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn unknown_cursor() -> Refused {
    refused(
        StatusCode::BAD_REQUEST,
        "invalid_cursor",
        "The cursor is not one of this attempt.",
    )
}

fn cursor_of(key: &str, text: Option<&str>) -> Result<Cursor, Refused> {
    let Some(text) = text else {
        return Ok(Cursor::default());
    };
    let parts: Vec<&str> = text.split('.').collect();
    let [of, run, seq, at] = parts.as_slice() else {
        return Err(unknown_cursor());
    };
    if *of != mark(key) {
        return Err(unknown_cursor());
    }
    match (seq.parse::<i64>(), at.parse::<usize>()) {
        (Ok(seq), Ok(text)) if seq >= 0 => Ok(Cursor {
            run: (*run).to_owned(),
            seq,
            text,
        }),
        _ => Err(unknown_cursor()),
    }
}

// ---- Masking ----------------------------------------------------------------------------------

/// What must not be read out of the words of a run.
struct Hidden {
    /// Credentials and thread ids, as they are written.
    exact: Vec<String>,
    /// Folders Core knows, whatever the case and the slashes.
    folders: Vec<String>,
}

fn path_end(c: char) -> bool {
    c.is_whitespace() || "\"'`<>|()[]{},;、。（）「」".contains(c)
}

fn folded(text: &str) -> Vec<u8> {
    text.bytes()
        .map(|b| {
            if b == b'\\' {
                b'/'
            } else {
                b.to_ascii_lowercase()
            }
        })
        .collect()
}

/// Whether an absolute path of a person's machine begins at `at`.
fn path_begins(bytes: &[u8], at: usize) -> bool {
    let rest = &bytes[at..];
    let slash = |b: u8| b == b'/' || b == b'\\';
    let after_word = at > 0 && bytes[at - 1].is_ascii_alphanumeric();
    if after_word {
        return false;
    }
    // `C:\` or `C:/`; a scheme such as `https:` is a longer word.
    if rest.len() > 2 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && slash(rest[2]) {
        return true;
    }
    // `\\server\share`
    if rest.len() > 2 && rest.starts_with(b"\\\\") && rest[2].is_ascii_alphanumeric() {
        return true;
    }
    if rest.starts_with(b"/home/") || rest.starts_with(b"/Users/") {
        return true;
    }
    // `/c/Users/`, `/mnt/c/`
    let drive = rest.strip_prefix(b"/mnt").unwrap_or(rest);
    drive.len() > 2
        && drive[0] == b'/'
        && drive[1].is_ascii_alphabetic()
        && drive[2] == b'/'
        && (rest.starts_with(b"/mnt/") || drive[3..].to_ascii_lowercase().starts_with(b"users/"))
}

/// The text with every hidden piece turned into `*`, one for each UTF-16 unit, so that a position
/// in it stays where it was whatever is hidden.
fn masked(text: &str, hidden: &Hidden) -> String {
    let bytes = text.as_bytes();
    let mut hide = vec![false; bytes.len()];
    let to_path_end = |from: usize| {
        text[from..]
            .find(path_end)
            .map_or(text.len(), |length| from + length)
    };

    for secret in hidden.exact.iter().filter(|secret| !secret.is_empty()) {
        for (at, found) in text.match_indices(secret.as_str()) {
            hide[at..at + found.len()].fill(true);
        }
    }
    let plain = folded(text);
    for folder in &hidden.folders {
        let folder = folded(
            folder
                .trim_start_matches(r"\\?\")
                .trim_end_matches(['\\', '/']),
        );
        if folder.len() < 4 {
            continue;
        }
        for (at, window) in plain.windows(folder.len()).enumerate() {
            if !hide[at]
                && window == folder
                && text.is_char_boundary(at)
                && text.is_char_boundary(at + folder.len())
            {
                hide[at..to_path_end(at + folder.len())].fill(true);
            }
        }
    }
    for at in 0..bytes.len() {
        // What is hidden already is not walked again: each path is followed to its end once.
        if !hide[at] && path_begins(bytes, at) {
            hide[at..to_path_end(at)].fill(true);
        }
        // The ids Core gives its threads.
        if let Some(id) = bytes[at..].strip_prefix(b"thread-")
            && id.len() >= 32
            && id[..32].iter().all(u8::is_ascii_hexdigit)
        {
            hide[at..at + 7 + 32].fill(true);
        }
    }

    let mut out = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        if hide[at] {
            out.extend(std::iter::repeat_n('*', c.len_utf16()));
        } else {
            out.push(c);
        }
    }
    out
}

/// The piece of `text` from `from` UTF-16 units on, at most `room` of them, never half a character:
/// the piece and its length. `None` when `from` is no position in the text.
fn piece(text: &str, from: usize, room: usize) -> Option<(&str, usize)> {
    let (mut units, mut start) = (0, None);
    let (mut taken, mut end) = (0, text.len());
    for (at, c) in text.char_indices() {
        if start.is_none() {
            if units == from {
                start = Some(at);
            } else {
                units += c.len_utf16();
                continue;
            }
        }
        if taken + c.len_utf16() > room {
            end = at;
            break;
        }
        taken += c.len_utf16();
    }
    let start = start.or_else(|| (units == from).then_some(text.len()))?;
    Some((&text[start..end], taken))
}

// ---- The page ---------------------------------------------------------------------------------

fn terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

/// One kept event as a reader is given it: what happened and, for a call, the tool's name. What the
/// tool was given, what it answered and what the model thought stay where they are.
fn progress(run: &str, seq: i64, output_at: i64, payload: &str, hidden: &Hidden) -> Option<Value> {
    let payload: Value = serde_json::from_str(payload).ok()?;
    let kind = match payload["kind"].as_str()? {
        "tool_use" => "tool_use",
        "tool_result" => "tool_result",
        "thinking" => "thinking",
        _ => return None,
    };
    let mut entry = json!({ "run": run, "kind": kind, "seq": seq, "outputAt": output_at });
    if kind == "tool_use"
        && let Some(name) = payload["name"].as_str()
        && !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && !hidden
            .exact
            .iter()
            .any(|secret| !secret.is_empty() && name.contains(secret.as_str()))
    {
        entry["tool"] = json!(name);
    }
    if kind == "tool_result"
        && let Some(failed) = payload["isError"].as_bool()
    {
        entry["isError"] = json!(failed);
    }
    Some(entry)
}

/// Runs in the order they were made, each with its events and then its text. A run still going gives
/// the events it has and holds the reader there: its text is given only once it can no longer change.
fn page(
    tx: &Transaction<'_>,
    key: &str,
    query: &Query,
    mut hidden: Hidden,
) -> Result<Value, Refused> {
    let not_found = || {
        refused(
            StatusCode::NOT_FOUND,
            "attempt_not_found",
            "No such attempt.",
        )
    };
    let attempt = view(tx, key)?;
    let mut at = cursor_of(key, query.after.as_deref())?;
    let runs = match attempt["taskId"].as_str() {
        Some(task) => runs_of(tx, task)?,
        None => Vec::new(),
    };
    let mut threads: Vec<&str> = runs
        .iter()
        .map(|run| run.4.as_str())
        .chain(attempt["threadId"].as_str())
        .collect();
    threads.sort_unstable();
    threads.dedup();
    for thread in threads {
        // A conversation a person deleted is not read out again.
        let deleted: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM retired_threads WHERE thread_id = ?1 AND reason = 'deleted')",
            [thread],
            |r| r.get(0),
        )?;
        if deleted {
            return Err(not_found());
        }
        hidden.exact.push(thread.to_owned());
    }

    let mut index = match at.run.as_str() {
        "" if at.seq == 0 && at.text == 0 => 0,
        id => runs
            .iter()
            .position(|run| run.0 == id)
            .ok_or_else(unknown_cursor)?,
    };
    let (mut entries, mut room, mut more) = (Vec::new(), MAX_PAGE_TEXT, false);
    'runs: while let Some((run, status, ..)) = runs.get(index) {
        at.run.clone_from(run);
        let mut events = tx.prepare(
            "SELECT seq, output_at, payload FROM run_events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let mut rows = events.query(params![run, at.seq])?;
        while let Some(row) = rows.next()? {
            if entries.len() == query.limit {
                more = true;
                break 'runs;
            }
            at.seq = row.get(0)?;
            entries.extend(progress(
                run,
                at.seq,
                row.get(1)?,
                &row.get::<_, String>(2)?,
                &hidden,
            ));
        }
        if !terminal(status) {
            break;
        }
        let said: Option<String> = tx
            .query_row("SELECT output_text FROM runs WHERE id = ?1", [run], |r| {
                r.get(0)
            })
            .optional()?
            .flatten();
        let said = masked(said.as_deref().unwrap_or_default(), &hidden);
        let total = said.encode_utf16().count();
        loop {
            let (text, length) =
                piece(&said, at.text, room.min(MAX_CHUNK)).ok_or_else(unknown_cursor)?;
            if at.text == total {
                break;
            }
            // No room for even the next character is a full page too.
            if entries.len() == query.limit || length == 0 {
                more = true;
                break 'runs;
            }
            entries.push(json!({ "run": run, "kind": "text", "offset": at.text, "text": text }));
            at.text += length;
            room -= length;
        }
        index += 1;
        if index < runs.len() {
            (at.seq, at.text) = (0, 0);
        }
    }

    let states = runs
        .iter()
        .skip(runs.len().saturating_sub(MAX_RUNS))
        .map(|(id, status, error, ..)| {
            json!({ "id": id, "status": status, "interrupted": error.as_deref() == Some(INTERRUPTED) })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "key": key,
        "state": attempt["state"],
        "ended": attempt["ended"],
        "cancelled": attempt["cancelled"],
        "runs": states,
        "entries": entries,
        "cursor": format!("{}.{}.{}.{}", mark(key), at.run, at.seq, at.text),
        "more": more,
    }))
}

/// What is known now that a run's words must not give away.
fn hidden_of(state: &AppState) -> Hidden {
    let mut exact = vec![state.token.clone()];
    if let Some(service) = state.task_service.config() {
        exact.extend([service.tool_token, service.core_token]);
    }
    let places = state.places.read().places;
    let folders = places
        .into_iter()
        .map(|place| place.path)
        .chain(crate::database_path::resolve_provider_root())
        .chain(crate::database_path::fixture_path().and_then(|db| db.parent().map(Into::into)))
        .filter_map(|path| path.to_str().map(str::to_owned))
        .collect();
    Hidden { exact, folders }
}

pub(super) async fn read(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, Refused> {
    run(move || {
        // Read before the transaction, which holds the database for everyone.
        let hidden = hidden_of(&state);
        let query = query_of(raw.as_deref());
        state
            .runs
            .with_transaction(|tx| Ok::<_, Refused>((page(tx, &key, &query?, hidden)?, Vec::new())))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hidden() -> Hidden {
        Hidden {
            exact: vec!["s3cret-token".to_owned()],
            folders: vec![r"\\?\D:\My Vault".to_owned()],
        }
    }

    fn stars(text: &str) -> String {
        "*".repeat(text.encode_utf16().count())
    }

    #[test]
    fn credentials_paths_and_thread_ids_are_hidden_in_place() {
        let thread = "thread-0123456789abcdef0123456789abcdef";
        for secret in [
            "s3cret-token",
            thread,
            r"C:\Users\someone\notes.md",
            "c:/Users/someone/ノート.md",
            r"\\server\share\file",
            "/home/someone/x",
            "/Users/someone/x",
            "/c/Users/someone/x",
            "/mnt/d/work/x",
            r"d:/my vault\Secret.md",
        ] {
            let text = format!("前 ({secret}) 後");
            assert_eq!(
                masked(&text, &hidden()),
                format!("前 ({}) 後", stars(secret)),
                "{secret}"
            );
        }
        assert_eq!(
            masked("file:///C:/Users/x", &hidden()),
            format!("file:///{}", stars("C:/Users/x"))
        );
        for kept in [
            "https://example.com/home/page",
            "src/home/x.rs",
            "a: /b",
            "1:/2",
            "thread-safe",
            "docs/Users.md",
        ] {
            // `1:` is no drive, and a word before the slash is no root.
            assert_eq!(masked(kept, &hidden()), kept);
        }
    }

    #[test]
    fn pieces_count_utf16_units_and_never_cut_a_character() {
        let text = "a😀bあ";
        assert_eq!(piece(text, 0, 2), Some(("a", 1)));
        assert_eq!(piece(text, 1, 2), Some(("😀", 2)));
        assert_eq!(piece(text, 1, 1), Some(("", 0)));
        assert_eq!(piece(text, 3, 10), Some(("bあ", 2)));
        assert_eq!(piece(text, 5, 10), Some(("", 0)));
        assert_eq!(piece(text, 2, 10), None);
        assert_eq!(piece(text, 6, 10), None);
    }

    #[test]
    fn a_query_is_two_known_names_at_most_once() {
        assert_eq!(query_of(None).map(|q| q.limit).ok(), Some(DEFAULT_LIMIT));
        assert_eq!(
            query_of(Some("limit=5000")).map(|q| q.limit).ok(),
            Some(MAX_LIMIT)
        );
        assert_eq!(
            query_of(Some("limit=99999999999999999999999"))
                .map(|q| q.limit)
                .ok(),
            Some(MAX_LIMIT)
        );
        for bad in [
            "limit=0",
            "limit=-1",
            "limit=",
            "limit=a",
            "limit=1&limit=2",
            "after=a&after=b",
            "thread=x",
            "after",
        ] {
            assert!(query_of(Some(bad)).is_err(), "{bad}");
        }
    }
}
