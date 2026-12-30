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
use rusqlite::{Connection, MAIN_DB, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Entries of one page.
const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 200;
/// Text, in UTF-16 code units (what `outputAt` counts): of one entry, and of all entries of a page.
const MAX_CHUNK: usize = 8_000;
const MAX_PAGE_TEXT: usize = 32_000;
/// The newest runs whose state a page gives.
const MAX_RUNS: usize = 200;

// What one read may cost, however much was kept. The database is one connection for everyone.

/// The text of one run a history gives, in UTF-16 units; what comes after is never read out.
const MAX_RUN_TEXT: usize = 262_144;
/// Read beyond that, so that the mask sees the whole of what begins just before the cut.
const TEXT_MARGIN: usize = 8_192;
/// Kept events looked at, and runs walked, for one page.
const MAX_PAGE_ROWS: usize = 400;
const MAX_PAGE_RUNS: usize = 200;
/// Histories read at once: each holds the text of a run and a masked copy of it.
static READS: Semaphore = Semaphore::const_new(2);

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
    /// Credentials, thread ids and session ids, as they are written.
    exact: Vec<String>,
    /// Folders Core knows, however they are written (see `folded`).
    folders: Vec<String>,
}

fn path_end(c: char) -> bool {
    c.is_whitespace() || "\"'`<>|()[]{},;、。（）「」".contains(c)
}

fn slash(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

/// Whether what begins at `at` goes on from a word before it. A letter of an escape written out
/// (`\n`, `\t`, `\r`) and a one-letter option (`-I`) are no such word.
fn word_before(bytes: &[u8], at: usize) -> bool {
    if at == 0 || !bytes[at - 1].is_ascii_alphanumeric() {
        return false;
    }
    let escape = at >= 2 && bytes[at - 2] == b'\\' && b"ntr".contains(&bytes[at - 1]);
    let option =
        at >= 2 && bytes[at - 2] == b'-' && (at < 3 || !bytes[at - 3].is_ascii_alphanumeric());
    !(escape || option)
}

/// A text as it is compared with a folder, and where each of its bytes is in the original: ASCII
/// lower case, either slash as the same one, and several of them as one. What a shell writes before a
/// space to escape it (`\`, PowerShell's `` ` ``, cmd's `^`) is left out.
#[derive(Default)]
struct Folded {
    bytes: Vec<u8>,
    from: Vec<usize>,
    to: Vec<usize>,
}

fn folded(text: &str) -> Folded {
    let mut out = Folded::default();
    for (at, byte) in text.bytes().enumerate() {
        if byte == b' ' {
            // Each byte is taken out at most once, so a long run of them costs no more.
            while out
                .from
                .last()
                .is_some_and(|&from| b"\\`^".contains(&text.as_bytes()[from]))
            {
                out.bytes.pop();
                out.from.pop();
                out.to.pop();
            }
        }
        let byte = if byte == b'\\' {
            b'/'
        } else {
            byte.to_ascii_lowercase()
        };
        match out.to.last_mut() {
            Some(end) if byte == b'/' && out.bytes.last() == Some(&b'/') => *end = at + 1,
            _ => {
                out.bytes.push(byte);
                out.from.push(at);
                out.to.push(at + 1);
            }
        }
    }
    out
}

/// A folder as it is looked for: as Windows writes it and, on a drive, as Git Bash and WSL do.
fn written(folder: &str) -> Vec<Vec<u8>> {
    let folder = folded(
        folder
            .trim_start_matches(r"\\?\")
            .trim_end_matches(['\\', '/']),
    )
    .bytes;
    // Too short a one is a drive alone.
    if folder.len() < 4 {
        return Vec::new();
    }
    let shells = match folder.as_slice() {
        [drive, b':', rest @ ..] if rest.starts_with(b"/") => vec![
            [b"/mnt/".as_slice(), &[*drive], rest].concat(),
            [b"/".as_slice(), &[*drive], rest].concat(),
        ],
        _ => Vec::new(),
    };
    shells.into_iter().chain([folder]).collect()
}

/// Whether `//server/share` begins at `at`; an address such as `https://` does not.
fn share_begins(bytes: &[u8], at: usize) -> bool {
    let rest = &bytes[at..];
    if !rest.starts_with(b"//")
        || (at > 0 && b":/".contains(&bytes[at - 1]))
        || !rest.get(2).is_some_and(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let server = rest[2..]
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric() || b"._-".contains(b))
        .count();
    rest.get(2 + server) == Some(&b'/')
        && rest
            .get(3 + server)
            .is_some_and(|b| *b != b'/' && !b.is_ascii_whitespace())
}

/// Whether an absolute path of a person's machine begins at `at`. Looks at a few bytes only, so
/// that a long text is read once.
fn path_begins(bytes: &[u8], at: usize) -> bool {
    let rest = &bytes[at..];
    let named = |at: usize, word: &[u8]| {
        rest.get(at..at + word.len())
            .is_some_and(|found| found.eq_ignore_ascii_case(word))
    };
    // `C:\` or `C:/`; a scheme such as `https:` is a longer word. A person's folder is hidden also
    // after a word.
    if rest.len() > 2 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && slash(rest[2]) {
        if !word_before(bytes, at) {
            return true;
        }
        // At most the two slashes of a doubled `\`.
        let name = if rest.get(3).is_some_and(|b| slash(*b)) {
            4
        } else {
            3
        };
        return named(name, b"users") && rest.get(name + 5).is_some_and(|b| slash(*b));
    }
    if word_before(bytes, at) {
        return false;
    }
    // `\\server\share` and `\\?\...`, also with each `\` doubled, and `//server/share`. A run of
    // `\` is looked at from its start alone.
    let unc = (at == 0 || bytes[at - 1] != b'\\') && {
        let run = rest.iter().take_while(|b| **b == b'\\').count();
        run >= 2
            && rest
                .get(run)
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'?')
    };
    if unc || share_begins(bytes, at) {
        return true;
    }
    if rest.starts_with(b"/home/")
        || rest.starts_with(b"/root/")
        || rest.starts_with(b"~\\")
        || rest.starts_with(b"/cygdrive/")
        || named(0, b"//wsl$/")
        || named(0, b"/users/")
    {
        return true;
    }
    // `/c/Users/`, `/mnt/c/`
    let mounted = rest.starts_with(b"/mnt/");
    let drive = if mounted { 4 } else { 0 };
    rest.len() > drive + 2
        && rest[drive] == b'/'
        && rest[drive + 1].is_ascii_alphabetic()
        && rest[drive + 2] == b'/'
        && (mounted || named(3, b"users/"))
}

/// The text with every hidden piece turned into `*`, one for each UTF-16 unit, so that a position
/// in it stays where it was whatever is hidden. The time it takes grows with the length of the text.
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
    let mut folders: Vec<Vec<u8>> = hidden
        .folders
        .iter()
        .flat_map(|folder| written(folder))
        .collect();
    folders.sort_unstable();
    folders.dedup();
    for folder in folders {
        // How far the last match was hidden. Matches come in order, so no byte is walked twice.
        let mut reach = 0;
        for (at, window) in plain.bytes.windows(folder.len()).enumerate() {
            // The first byte is looked at alone first: this runs at every byte of the words, once
            // for each folder.
            if window[0] == folder[0] && window == folder {
                let (start, end) = (plain.from[at], plain.to[at + folder.len() - 1]);
                let filled = reach;
                if end >= reach {
                    reach = to_path_end(end);
                }
                hide[start.max(filled).min(reach)..reach].fill(true);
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

/// The start of what a run said: no more of it is in memory than a history may need.
struct Words {
    /// At most `MAX_RUN_TEXT + TEXT_MARGIN` units.
    text: String,
    /// The bytes of `text` a history gives: at most `MAX_RUN_TEXT` units, never half a character.
    shown: usize,
    /// Whether the run said more than that.
    cut: bool,
}

/// The first `room` UTF-16 units of `text`, never half a character, in bytes.
fn within(text: &str, room: usize) -> usize {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > room {
            return at;
        }
    }
    text.len()
}

/// Reads the words of a run a few pages of the database at a time, from the start and no further
/// than needed. A query of the column would load all of it, also to take a part.
fn words_of(db: &Connection, run: &str) -> rusqlite::Result<Words> {
    let row: Option<i64> = db
        .query_row(
            "SELECT rowid FROM runs WHERE id = ?1 AND typeof(output_text) = 'text'",
            [run],
            |r| r.get(0),
        )
        .optional()?;
    let mut bytes = Vec::new();
    if let Some(row) = row {
        let blob = db.blob_open(MAIN_DB, c"runs", c"output_text", row, true)?;
        // A UTF-16 unit is at most three bytes of UTF-8.
        bytes.resize(blob.len().min(3 * (MAX_RUN_TEXT + TEXT_MARGIN)), 0);
        blob.read_at_exact(&mut bytes, 0)?;
    }
    // The end of what was read may be inside a character.
    let whole = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.len(),
        Err(error) => error.valid_up_to(),
    };
    bytes.truncate(whole);
    let mut text = String::from_utf8(bytes).unwrap_or_default();
    text.truncate(within(&text, MAX_RUN_TEXT + TEXT_MARGIN));
    let shown = within(&text, MAX_RUN_TEXT);
    // What was not read is past `shown` as well.
    let cut = shown < text.len();
    Ok(Words { text, shown, cut })
}

/// The text of one entry, still to be cut from what its run said once that is masked.
struct Said {
    entry: usize,
    words: Arc<Words>,
    from: usize,
    length: usize,
}

/// Puts into each text entry its piece of the masked words. Masking keeps every UTF-16 position, so
/// the pieces chosen from the words as they are hold in the masked ones.
fn fill(entries: &mut [Value], said: &[Said], hidden: &Hidden) {
    let mut last: Option<(&Arc<Words>, String)> = None;
    for part in said {
        if !matches!(&last, Some((words, _)) if Arc::ptr_eq(words, &part.words)) {
            last = Some((&part.words, masked(&part.words.text, hidden)));
        }
        if let Some((_, text)) = &last
            && let Some((text, _)) = piece(text, part.from, part.length)
        {
            entries[part.entry]["text"] = json!(text);
        }
    }
}

/// Runs in the order they were made, each with its events and then its text. A run still going gives
/// the events it has and holds the reader there: its text is given only once it can no longer change.
fn page(
    tx: &Transaction<'_>,
    key: &str,
    query: &Query,
    hidden: &mut Hidden,
) -> Result<(Value, Vec<Said>), Refused> {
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
        // The key of the thread's tools and the sessions its providers gave.
        let mut secrets = tx.prepare(
            "SELECT key FROM grimoire_tool_threads WHERE thread_id = ?1
             UNION SELECT session_id FROM runs WHERE thread_id = ?1
             UNION SELECT native_session_id FROM provider_sessions WHERE thread_id = ?1",
        )?;
        for secret in secrets.query_map([thread], |r| r.get::<_, Option<String>>(0))? {
            // One too short to be a secret would only take letters out of ordinary words.
            hidden
                .exact
                .extend(secret?.filter(|secret| secret.len() >= 8));
        }
    }

    // Where worktrees were made, also for a place the file no longer lists. A worktree folder of the
    // default name also tells where its place was.
    let mut made = tx.prepare("SELECT path FROM worktrees")?;
    for path in made.query_map([], |r| r.get::<_, String>(0))? {
        let path = path?;
        let Some(trees) = std::path::Path::new(&path)
            .parent()
            .and_then(|p| p.to_str())
        else {
            continue;
        };
        hidden.folders.push(trees.to_owned());
        hidden
            .folders
            .extend(trees.strip_suffix(".worktrees").map(str::to_owned));
    }

    let mut index = match at.run.as_str() {
        "" if at.seq == 0 && at.text == 0 => 0,
        id => runs
            .iter()
            .position(|run| run.0 == id)
            .ok_or_else(unknown_cursor)?,
    };
    let (mut entries, mut room, mut more) = (Vec::new(), MAX_PAGE_TEXT, false);
    let mut said = Vec::new();
    let (mut rows_seen, mut runs_seen) = (0, 0);
    'runs: while let Some((run, status, ..)) = runs.get(index) {
        at.run.clone_from(run);
        // After the cursor has this run: the next page begins here.
        if runs_seen == MAX_PAGE_RUNS {
            more = true;
            break;
        }
        runs_seen += 1;
        let mut events = tx.prepare(
            "SELECT seq, output_at, payload FROM run_events WHERE run_id = ?1 AND seq > ?2 ORDER BY seq",
        )?;
        let mut rows = events.query(params![run, at.seq])?;
        while let Some(row) = rows.next()? {
            if rows_seen == MAX_PAGE_ROWS {
                more = true;
                break 'runs;
            }
            rows_seen += 1;
            let seq = row.get(0)?;
            let entry = progress(run, seq, row.get(1)?, &row.get::<_, String>(2)?, hidden);
            // A row that gives nothing is passed over also when the page is full, so that
            // `more` is said only of what can be read.
            if entry.is_some() && entries.len() == query.limit {
                more = true;
                break 'runs;
            }
            at.seq = seq;
            entries.extend(entry);
        }
        if !terminal(status) {
            break;
        }
        let words = Arc::new(words_of(tx, run)?);
        let shown = &words.text[..words.shown];
        let total = shown.encode_utf16().count();
        loop {
            let (_, length) =
                piece(shown, at.text, room.min(MAX_CHUNK)).ok_or_else(unknown_cursor)?;
            if at.text == total {
                break;
            }
            // No room for even the next character is a full page too.
            if entries.len() == query.limit || length == 0 {
                more = true;
                break 'runs;
            }
            said.push(Said {
                entry: entries.len(),
                words: words.clone(),
                from: at.text,
                length,
            });
            let mut entry = json!({ "run": run, "kind": "text", "offset": at.text });
            at.text += length;
            // The last there is to read of a run that said more.
            if words.cut && at.text == total {
                entry["truncated"] = json!(true);
            }
            entries.push(entry);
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
    let page = json!({
        "key": key,
        "state": attempt["state"],
        "ended": attempt["ended"],
        "cancelled": attempt["cancelled"],
        "runs": states,
        "entries": entries,
        "cursor": format!("{}.{}.{}.{}", mark(key), at.run, at.seq, at.text),
        "more": more,
    });
    Ok((page, said))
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
        .flat_map(|place| [place.path, place.worktrees])
        // An entry that cannot be used names a folder all the same.
        .chain(state.places.named_folders())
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
    // Held by the work itself, also when the request is given up.
    let turn = READS.acquire().await.ok();
    run(move || {
        let _turn = turn;
        // Read before the transaction, which holds the database for everyone.
        let mut hidden = hidden_of(&state);
        let query = query_of(raw.as_deref());
        let (mut answer, said) = state.runs.with_transaction(|tx| {
            Ok::<_, Refused>((page(tx, &key, &query?, &mut hidden)?, Vec::new()))
        })?;
        // Masking takes as long as the words are, so it waits until the database is free again.
        if let Some(entries) = answer["entries"].as_array_mut() {
            fill(entries, &said, &hidden);
        }
        Ok(answer)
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
    fn a_known_folder_is_hidden_however_a_shell_writes_it() {
        let hidden = Hidden {
            exact: Vec::new(),
            folders: vec![r"\\?\Q:\Work Root\d\Taro Example".to_owned()],
        };
        for path in [
            r"Q:\Work Root\d\Taro Example\n.md",
            "q:/work root/d/taro example/n.md",
            "/q/Work Root/d/Taro Example/n.md",
            "/mnt/q/Work Root/d/Taro Example/n.md",
            r"Q:\\Work Root\\d\\Taro Example\\n.md",
            "Q://Work Root///d/Taro Example/n.md",
        ] {
            let text = format!("前 ({path}) 後");
            assert_eq!(
                masked(&text, &hidden),
                format!("前 ({}) 後", stars(path)),
                "{path}"
            );
        }
        assert_eq!(
            masked("file:///q/Work Root/d/Taro Example/n", &hidden),
            format!("file:{}", stars("///q/Work Root/d/Taro Example/n"))
        );
        // A second one that begins inside what the first hid is hidden to its own end.
        let twice = "/q/Work Root/d/Taro Example/a:/q/Work Root/d/Taro Example/b";
        assert_eq!(masked(twice, &hidden), stars(twice));
    }

    #[test]
    fn a_known_folder_is_hidden_also_with_its_spaces_escaped() {
        let hidden = Hidden {
            exact: Vec::new(),
            folders: vec![
                r"Q:\Data Root\Taro Yamada\vault".to_owned(),
                r"C:\Users\Hanako Sato\My Place".to_owned(),
            ],
        };
        for path in [
            r"/q/Data\ Root/Taro\ Yamada/vault/n.md",
            r"/mnt/q/Data\ Root/Taro\ Yamada/vault/n.md",
            r"Q:\Data` Root\Taro` Yamada\vault\n.md",
            r"Q:\Data^ Root\Taro^ Yamada\vault\n.md",
            r"/c/Users/Hanako\ Sato/My\ Place/f.md",
            // As quoted once more.
            r"/q/Data\\ Root/Taro\\ Yamada/vault/n.md",
        ] {
            let text = format!("前 ({path}) 後");
            assert_eq!(
                masked(&text, &hidden),
                format!("前 ({}) 後", stars(path)),
                "{path}"
            );
        }
    }

    /// Made of the pieces that matter, in an order that repeats from run to run.
    #[test]
    fn any_mix_keeps_its_length_and_hides_every_secret() {
        const PIECES: [&str; 20] = [
            " ",
            "\\",
            "/",
            "`",
            "^",
            "a",
            "1",
            ":",
            ".",
            "\n",
            "😀",
            "あ",
            "（",
            "Q:",
            "data",
            "root",
            "users",
            "thread-",
            "s3cret-token",
            "~",
        ];
        let hidden = Hidden {
            exact: vec!["s3cret-token".to_owned()],
            folders: vec![r"Q:\Data Root".to_owned(), r"\\?\C:\a b\😀 あ".to_owned()],
        };
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..50_000 {
            let text: String = (0..next(24)).map(|_| PIECES[next(PIECES.len())]).collect();
            let out = masked(&text, &hidden);
            assert_eq!(
                out.encode_utf16().count(),
                text.encode_utf16().count(),
                "{text:?}"
            );
            assert!(!out.contains("s3cret-token"), "{text:?}");
        }
    }

    #[test]
    fn other_shapes_of_a_path_are_hidden_and_ordinary_words_are_kept() {
        for (before, path) in [
            (r"a\n", r"C:\Users\hanako\x"),
            (r"a\t", r"D:\work\x"),
            ("-I", r"C:\Users\hanako\inc"),
            ("-L", "/home/hanako/lib"),
            ("word", r"C:\Users\hanako\x"),
            ("word", r"C:\\users\\hanako"),
            ("", "//server/share/f"),
            ("", r"\\?\UNC\server\share"),
            ("", r"\\\\?\\UNC\\server"),
            ("", "/users/hanako/x"),
            ("", "/root/x"),
            ("", r"~\notes\x"),
            ("", "/cygdrive/c/work/x"),
            ("", "//wsl$/Ubuntu/home/hanako/x"),
        ] {
            assert_eq!(
                masked(&format!("{before}{path}"), &hidden()),
                format!("{before}{}", stars(path)),
                "{before}{path}"
            );
        }
        for kept in [
            r"ratio:\frac",
            "https://server/share/f",
            "a//b/c",
            "// a comment",
            "see app/users/list and src/root/x",
            "~/notes",
        ] {
            assert_eq!(masked(kept, &hidden()), kept);
        }
    }

    /// Far above what a read once through takes, and far below what reading the rest of the text
    /// again at each place did.
    #[test]
    fn a_long_text_is_masked_in_time_that_grows_with_it() {
        for unit in [
            " /a/",
            "an ordinary line of words\n",
            "q:/work root/d/taro example/",
            r"\",
            "` ",
        ] {
            let text = unit.repeat((1 << 20) / unit.len());
            let hidden = Hidden {
                exact: vec!["s3cret-token".to_owned()],
                folders: vec![r"Q:\Work Root\d\Taro Example".to_owned()],
            };
            let began = std::time::Instant::now();
            assert_eq!(masked(&text, &hidden).len(), text.len());
            assert!(
                began.elapsed().as_secs() < 5,
                "{unit:?}: {:?}",
                began.elapsed()
            );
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
    fn no_more_of_a_run_is_read_than_a_history_may_need() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE runs (id TEXT PRIMARY KEY, output_text TEXT)")
            .unwrap();
        let read = |id: &str, text: Option<String>| {
            db.execute("INSERT INTO runs VALUES (?1, ?2)", params![id, text])
                .unwrap();
            let words = words_of(&db, id).unwrap();
            let units = |text: &str| text.encode_utf16().count();
            (
                units(&words.text),
                units(&words.text[..words.shown]),
                words.cut,
            )
        };
        let (most, all) = (MAX_RUN_TEXT, MAX_RUN_TEXT + TEXT_MARGIN);
        assert_eq!(read("none", None), (0, 0, false));
        assert_eq!(read("empty", Some(String::new())), (0, 0, false));
        assert_eq!(read("full", Some("a".repeat(most))), (most, most, false));
        assert_eq!(
            read("over", Some("a".repeat(most + 1))),
            (most + 1, most, true)
        );
        assert_eq!(read("long", Some("a".repeat(8 << 20))), (all, most, true));
        // Three bytes to a unit, and two units to a character.
        assert_eq!(read("wide", Some("あ".repeat(all * 2))), (all, most, true));
        let pairs = format!("a{}", "😀".repeat(all));
        assert_eq!(read("pairs", Some(pairs)), (all - 1, most - 1, true));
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
