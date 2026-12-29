//! What a provider's own words say about its plan: how much of each window is left, and when it
//! resets. Pure reading, so that nothing here can hold Core up. A field that cannot be read is
//! left unknown, never guessed.

use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlanWindow {
    /// The models the window is shared by, where the plan has more than one such group.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) group: Option<String>,
    /// `5h`, `weekly`, or what the provider calls it.
    pub(crate) window: String,
    /// Percent left, 0-100; null where the provider named the window without saying.
    pub(crate) remaining: Option<u8>,
    /// Epoch milliseconds; null where the provider gave none.
    pub(crate) resets_at: Option<u64>,
    /// Epoch milliseconds at which the provider said this of this window.
    pub(crate) observed_at: u64,
}

/// By a key that keeps each window in its place from one report to the next.
pub(crate) type Windows = BTreeMap<String, PlanWindow>;

/// Bytes, as JSON, of what is kept of a provider's words; a full answer is a few thousand.
const KEPT_LIMIT: usize = 64_000;

/// Whether a provider's words are few enough to keep. Stops counting at the limit.
pub(crate) fn is_small(said: &Value) -> bool {
    struct Room(usize);
    impl std::io::Write for Room {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.checked_sub(bytes.len()).ok_or(std::io::ErrorKind::FileTooLarge)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Room(KEPT_LIMIT), said).is_ok()
}

/// What is left after `used` percent. A share that would read as more than the whole plan is
/// unknown, not a full plan; one past the whole is nothing left, which errs on the side of holding.
fn left_of(used: f64) -> Option<u8> {
    (used.is_finite() && used >= 0.0).then(|| (100.0 - used).max(0.0).round() as u8)
}

/// An epoch in seconds or milliseconds, or an RFC 3339 time.
pub(crate) fn instant_ms(value: &Value) -> Option<u64> {
    if let Some(text) = value.as_str() {
        return rfc3339_ms(text.trim());
    }
    let number = value.as_f64().filter(|number| number.is_finite() && *number > 0.0)?;
    Some(if number > 10_000_000_000.0 { number } else { number * 1000.0 } as u64)
}

fn rfc3339_ms(text: &str) -> Option<u64> {
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let part = text.get(range)?;
        part.bytes().all(|byte| byte.is_ascii_digit()).then(|| part.parse().ok())?
    };
    let bytes = text.as_bytes();
    if bytes.len() < 20 || bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':' || bytes[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    let (hour, minute, second) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let zone = text.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = if zone.eq_ignore_ascii_case("z") {
        0
    } else {
        let start = text.len() - zone.len();
        if zone.len() != 6 || bytes[start + 3] != b':' {
            return None;
        }
        let minutes = digits(start + 1..start + 3)? * 60 + digits(start + 4..start + 6)?;
        match bytes[start] {
            b'+' => minutes,
            b'-' => -minutes,
            _ => return None,
        }
    };
    // Days since the epoch, counting years from March so that a leap day ends one.
    let shifted = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = shifted * 365 + shifted / 4 - shifted / 100 + shifted / 400 + day_of_year - 719_468;
    u64::try_from((days * 86_400 + hour * 3600 + (minute - offset) * 60 + second) * 1000).ok()
}

/// The limit the plan's own windows belong to, unless a full answer names another.
const DEFAULT_LIMIT_ID: &str = "codex";

fn limit_id(payload: &Value) -> Option<&str> {
    payload["rateLimits"]["limitId"].as_str().map(str::trim).filter(|id| !id.is_empty())
}

/// The limit an update is about, where that is not the plan's own.
pub(crate) fn other_limit<'a>(known: &Value, update: &'a Value) -> Option<&'a str> {
    limit_id(update).filter(|id| *id != limit_id(known).unwrap_or(DEFAULT_LIMIT_ID))
}

/// Puts a rolling `account/rateLimits/updated` onto what was known before; null where nothing
/// was. Such a notice carries only what changed: a window it leaves out, or a field it leaves
/// null, still stands.
pub(crate) fn merge_codex_update(known: &mut Value, update: &Value) {
    let Some(changed) = update["rateLimits"].as_object() else { return };
    if !known["rateLimits"].is_object() {
        *known = serde_json::json!({ "rateLimits": {} });
    }
    let limit = limit_id(update);
    let other = other_limit(known, update);
    if let Some(limit) = limit
        && (other.is_some() || known["rateLimitsByLimitId"][limit].is_object())
    {
        // Another limit of the account must not be taken for the plan's own.
        if !known["rateLimitsByLimitId"].is_object() {
            known["rateLimitsByLimitId"] = Value::Object(Map::new());
        }
        let entry = &mut known["rateLimitsByLimitId"][limit];
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        merge_known(entry, changed);
    }
    if other.is_none() {
        merge_known(&mut known["rateLimits"], changed);
    }
}

fn merge_known(target: &mut Value, changed: &Map<String, Value>) {
    for (name, value) in changed {
        if value.is_null() {
            continue;
        }
        let known = &mut target[name.as_str()];
        let length = |window: &Value| window["windowDurationMins"].as_f64();
        let same_window = !matches!((length(known), length(value)), (Some(a), Some(b)) if a != b);
        match value.as_object() {
            Some(fields) if known.is_object() && same_window => {
                // Another reset time is another period, of which the old share says nothing.
                let reset = |window: &Value| instant_ms(&window["resetsAt"]);
                if reset(value).is_some_and(|new| Some(new) != reset(known))
                    && let Some(known) = known.as_object_mut()
                {
                    known.remove("usedPercent");
                }
                for (field, value) in fields.iter().filter(|(_, value)| !value.is_null()) {
                    known[field.as_str()] = value.clone();
                }
            }
            _ => *known = value.clone(),
        }
    }
}

/// The windows of an `account/rateLimits/read` answer, or of one with updates merged into it.
/// Where only other limits are known, the plan's own windows are there as unknown, so that
/// another's share is not read as theirs.
pub(crate) fn codex_windows(payload: &Value, now: u64) -> Windows {
    let mut windows = Windows::new();
    let main = &payload["rateLimits"];
    read_codex_limit(&mut windows, "", None, main, now);
    let main_known = !windows.is_empty();
    let main_id = limit_id(payload).unwrap_or(DEFAULT_LIMIT_ID);
    for (id, limit) in payload["rateLimitsByLimitId"].as_object().into_iter().flatten() {
        if !main_known || id != main_id {
            let name = limit["limitName"].as_str().unwrap_or(id);
            read_codex_limit(&mut windows, &format!("~{id}/"), Some(name), limit, now);
        }
    }
    if !main_known && !windows.is_empty() {
        for (slot, window) in [("primary", "5h"), ("secondary", "weekly")] {
            windows.insert(slot.to_owned(), PlanWindow {
                group: None,
                window: window.to_owned(),
                remaining: None,
                resets_at: None,
                observed_at: now,
            });
        }
    }
    windows
}

fn read_codex_limit(windows: &mut Windows, prefix: &str, group: Option<&str>, limit: &Value, now: u64) {
    for slot in ["primary", "secondary"] {
        let said = &limit[slot];
        if !said.is_object() {
            continue;
        }
        let window = match said["windowDurationMins"].as_u64() {
            Some(300) => "5h".to_owned(),
            Some(10_080) => "weekly".to_owned(),
            Some(1_440) => "daily".to_owned(),
            Some(minutes) => format!("{minutes}min"),
            None => slot.to_owned(),
        };
        windows.insert(format!("{prefix}{slot}"), PlanWindow {
            group: group.map(str::to_owned),
            window,
            // Whole percent, so 1 is one percent and not all of it.
            remaining: said["usedPercent"].as_f64().and_then(left_of),
            resets_at: instant_ms(&said["resetsAt"]),
            observed_at: now,
        });
    }
}

/// The windows one of Claude's rate limit notices names.
pub(crate) fn claude_windows(info: &Value, now: u64) -> Windows {
    const WINDOWS: [(&str, Option<&str>, &str); 4] = [
        ("five_hour", None, "5h"),
        ("seven_day", None, "weekly"),
        ("seven_day_opus", Some("Opus"), "weekly"),
        ("seven_day_sonnet", Some("Sonnet"), "weekly"),
    ];
    let mut windows = Windows::new();
    for (key, group, window) in WINDOWS {
        let Some(said) = claude_said(info, key) else { continue };
        windows.insert(key.to_owned(), PlanWindow {
            group: group.map(str::to_owned),
            window: window.to_owned(),
            remaining: used_by_claude(said).and_then(left_of),
            resets_at: instant_ms(&said["resetsAt"]),
            observed_at: now,
        });
    }
    windows
}

/// Where a notice speaks of the window `key`.
fn claude_said<'a>(info: &'a Value, key: &str) -> Option<&'a Value> {
    let unified = &info["unifiedWindows"][key];
    if used_by_claude(unified).is_some() {
        Some(unified)
    } else {
        (info["rateLimitType"] == key).then_some(info)
    }
}

/// Whether the notice gives the window `key` a share that cannot be one, so that what was known
/// of it no longer stands.
pub(crate) fn claude_unreadable(info: &Value, key: &str) -> bool {
    claude_said(info, key).and_then(used_by_claude).is_some_and(|used| left_of(used).is_none())
}

/// Claude gives a share of one, or a percentage; the plugin's meter reads it the same way.
fn used_by_claude(said: &Value) -> Option<f64> {
    let rejected = (said["status"] == "rejected").then_some(100.0);
    match said["utilization"].as_f64() {
        Some(share) if share > 0.0 && share <= 1.0 => Some(share * 100.0),
        Some(percent) if percent >= 0.0 => Some(percent),
        // A rejected request says the plan is used up, whatever the number beside it.
        other => rejected.or(other),
    }
}

/// Whether a notice replaces what is known: one that names a window without its share does not
/// wipe out a share read earlier for the same period.
pub(crate) fn says_more(new: &PlanWindow, known: Option<&PlanWindow>) -> bool {
    new.remaining.is_some()
        || known.is_none_or(|known| new.resets_at.is_some() && new.resets_at != known.resets_at)
}

/// The windows of `agy --print /usage --output-format json`; null where it is not such an answer.
pub(crate) fn antigravity_windows(answer: &Value, now: u64) -> Option<Windows> {
    let groups = answer["command"]["data"]["groups"].as_array()?;
    let mut windows = Windows::new();
    for (index, group) in groups.iter().enumerate() {
        let (Some(name), Some(buckets)) = (group["name"].as_str(), group["buckets"].as_array()) else {
            continue;
        };
        let name = match name.trim() {
            "Gemini Models" => "Gemini",
            "Claude and GPT models" => "Claude/GPT",
            other => other,
        };
        let weekly_used_up = buckets.iter()
            .any(|bucket| bucket["window"] == "weekly" && bucket["remaining_fraction"].as_f64() == Some(0.0));
        for bucket in buckets {
            let window = match bucket["window"].as_str() {
                Some(window @ ("5h" | "weekly")) => window,
                _ => continue,
            };
            // Turned off by the weekly limit, it still says it is full.
            let off = window == "5h" && weekly_used_up && bucket["disabled"] == true;
            let left = bucket["remaining_fraction"].as_f64().filter(|_| !off);
            windows.insert(format!("{index:02}/{window}"), PlanWindow {
                group: Some(name.to_owned()),
                window: window.to_owned(),
                remaining: left.and_then(|left| left_of((1.0 - left) * 100.0)),
                resets_at: instant_ms(&bucket["reset_time"]),
                observed_at: now,
            });
        }
    }
    (!windows.is_empty()).then_some(windows)
}

/// What Core does about a plan below its floor, mildest first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Mode {
    /// Nothing is read or judged.
    Off,
    /// Shown only.
    #[default]
    Display,
    /// New work is started, and the thread that asked is told.
    Warn,
    /// New work is refused.
    Refuse,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Display => "display",
            Self::Warn => "warn",
            Self::Refuse => "refuse",
        }
    }
}

/// What to do about a plan that cannot be told.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unknown {
    Allow,
    Warn,
    Refuse,
}

/// The providers a floor can be set for, with the percent left that is the floor unless set.
const DEFAULT_FLOORS: [(&str, u8); 3] = [("codex", 30), ("claude", 10), ("antigravity", 10)];

/// The windows each provider is known to name; a floor may also name any window that has been read.
const KNOWN_WINDOWS: [(&str, &[&str]); 3] = [
    // Not `primary` or `secondary`: those are places in Codex's answer, and which length each holds
    // is not fixed. A window goes by one only where Codex gave it no length.
    ("codex", &["5h", "weekly", "daily"]),
    ("claude", &["5h", "weekly", "opus weekly", "sonnet weekly"]),
    ("antigravity", &["5h", "weekly", "gemini 5h", "gemini weekly", "claude/gpt 5h", "claude/gpt weekly"]),
];

/// A share above a floor read longer ago than this says nothing about now.
const STALE_MS: u64 = 30 * 60 * 1000;

/// `usage.json` beside the database. Read again each time, so a change needs no restart:
///
/// ```json
/// { "mode": "refuse", "floors": { "codex": { "5h": 30, "weekly": 15 },
///   "antigravity": { "Gemini 5h": 10 } }, "unknown": { "codex": "warn" } }
/// ```
///
/// A floor is the percent to be left; a window at or below it is below the floor. A file with
/// anything that cannot be read neither refuses nor warns.
#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) mode: Mode,
    floors: BTreeMap<String, BTreeMap<String, u8>>,
    unknown: BTreeMap<String, Unknown>,
    /// What could not be read, said aloud: a floor silently ignored looks like one that holds.
    pub(crate) problem: Option<String>,
}

impl Settings {
    pub(crate) fn read(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self { problem: Some(unusable("usage.json could not be read".to_owned())), ..Self::default() },
        }
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        let Ok(Value::Object(root)) = serde_json::from_str(text.trim_start_matches('\u{feff}')) else {
            settings.problem = Some(unusable("usage.json is not a JSON object".to_owned()));
            return settings;
        };
        let mut problem = None;
        if root.keys().any(|key| !["mode", "floors", "unknown"].contains(&key.as_str())) {
            problem = Some("usage.json: only mode, floors and unknown are known".to_owned());
        }
        match root.get("mode").map(|mode| mode.as_str().unwrap_or("")) {
            None | Some("display") => {}
            Some("off") => settings.mode = Mode::Off,
            Some("warn") => settings.mode = Mode::Warn,
            Some("refuse") => settings.mode = Mode::Refuse,
            Some(_) => problem = Some("usage.json: mode must be \"off\", \"display\", \"warn\" or \"refuse\"".to_owned()),
        }
        let known = |provider: &str| DEFAULT_FLOORS.iter().any(|(name, _)| *name == provider);
        let mut section = |name: &str| match root.get(name) {
            None => Map::new(),
            Some(Value::Object(found)) if found.keys().all(|provider| known(&provider.to_lowercase())) => found.clone(),
            Some(_) => {
                problem = Some(format!("usage.json: {name} must be an object by codex, claude or antigravity"));
                Map::new()
            }
        };
        let (floors, unknown) = (section("floors"), section("unknown"));
        for (provider, windows) in &floors {
            let Some(windows) = windows.as_object() else {
                problem = Some(format!("usage.json: the floors of {provider} must be an object by window"));
                continue;
            };
            for (window, floor) in windows {
                match floor.as_u64().filter(|floor| *floor <= 100) {
                    Some(floor) => {
                        settings.floors.entry(provider.to_lowercase()).or_default()
                            .insert(window.to_lowercase(), floor as u8);
                    }
                    None => problem = Some(format!(
                        "usage.json: the floor of {provider} {window} must be a whole number from 0 to 100"
                    )),
                }
            }
        }
        for (provider, said) in &unknown {
            let said = match said.as_str() {
                Some("allow") => Unknown::Allow,
                Some("warn") => Unknown::Warn,
                Some("refuse") => Unknown::Refuse,
                _ => {
                    problem = Some(format!("usage.json: unknown of {provider} must be \"allow\", \"warn\" or \"refuse\""));
                    continue;
                }
            };
            settings.unknown.insert(provider.to_lowercase(), said);
        }
        if problem.is_some() {
            settings.mode = settings.mode.min(Mode::Display);
        }
        settings.problem = problem.map(unusable);
        settings
    }

    /// The floors named for a window that is neither a known one of the provider nor among those
    /// `read`, which gives the windows read so far of a provider. Such a floor may be a slip, or
    /// one for a window not read yet, so it is said and changes nothing else.
    pub(crate) fn unmatched<'a>(&self, read: impl Fn(&str) -> Vec<&'a PlanWindow>) -> Option<String> {
        let mut unmatched = Vec::new();
        for (provider, floors) in &self.floors {
            let known = KNOWN_WINDOWS.iter().find(|(name, _)| name == provider).map_or(&[][..], |(_, names)| names);
            let seen: Vec<String> = read(provider).into_iter()
                .flat_map(|window| {
                    let grouped = window.group.as_ref().map(|group| format!("{group} {}", window.window).to_lowercase());
                    grouped.into_iter().chain([window.window.to_lowercase()])
                })
                .collect();
            unmatched.extend(floors.keys()
                .filter(|window| !known.contains(&window.as_str()) && !seen.contains(window))
                .map(|window| {
                    let hint = if provider == "codex" && ["primary", "secondary"].contains(&window.as_str()) {
                        " (name it 5h or weekly)"
                    } else {
                        ""
                    };
                    // Cut, as it goes into what an agent is told.
                    format!("{provider} {:?}{hint}", window.chars().take(32).collect::<String>())
                }));
        }
        (!unmatched.is_empty()).then(|| format!(
            "usage.json: no window known or read so far is named by the floor of {}; it has no effect unless one appears",
            unmatched.join(", ")
        ))
    }

    /// The floor named for the group's window, else the one named for that window in every group,
    /// else the provider's own.
    pub(crate) fn floor(&self, provider: &str, window: &PlanWindow) -> Option<u8> {
        let usual = DEFAULT_FLOORS.iter().find(|(name, _)| *name == provider)?.1;
        let set = self.floors.get(provider).and_then(|floors| {
            window.group.as_ref()
                .and_then(|group| floors.get(&format!("{group} {}", window.window).to_lowercase()))
                .or_else(|| floors.get(&window.window.to_lowercase()))
        });
        Some(set.copied().unwrap_or(usual))
    }

    /// What holds for new work of `model` on `provider`, going by the windows of its plan.
    pub(crate) fn judge<'a>(
        &self, provider: &str, model: Option<&str>, windows: impl IntoIterator<Item = &'a PlanWindow>, now: u64,
    ) -> Verdict {
        if self.mode < Mode::Warn || !DEFAULT_FLOORS.iter().any(|(name, _)| *name == provider) {
            return Verdict::Clear;
        }
        let model = model.unwrap_or("").to_lowercase();
        let (mut below, mut unsure, mut judged) = (Vec::new(), Vec::new(), false);
        for window in windows {
            if !applies(provider, window, &model) {
                continue;
            }
            judged = true;
            let Some(floor) = self.floor(provider, window) else { continue };
            let name = window.group.as_ref()
                .map_or_else(|| window.window.clone(), |group| format!("{group} {}", window.window));
            let passed = window.resets_at.is_some_and(|at| at <= now);
            let stale = now.saturating_sub(window.observed_at) > STALE_MS;
            match window.remaining.filter(|_| !passed) {
                // Until its reset a plan only gets emptier, so an old low share still holds.
                Some(left) if left <= floor && (window.resets_at.is_some() || !stale) => {
                    let reset = window.resets_at.map_or("reset time unknown".to_owned(), |at| format!("resets {}", utc(at)));
                    below.push(format!("{name} {left}% left (floor {floor}%, {reset}, read {})", utc(window.observed_at)));
                }
                Some(left) if left > floor && !stale => {}
                _ => unsure.push(name),
            }
        }
        let (what, action) = if !below.is_empty() {
            (Short::Below(format!("the {provider} plan is at or below its floor: {}", below.join("; "))), self.mode)
        } else if !judged || !unsure.is_empty() {
            let usual = if provider == "codex" { Unknown::Refuse } else { Unknown::Warn };
            let action = match self.unknown.get(provider).copied().unwrap_or(usual) {
                Unknown::Allow => return Verdict::Clear,
                Unknown::Warn => Mode::Warn,
                Unknown::Refuse => self.mode,
            };
            let which = if unsure.is_empty() { String::new() } else { format!(" ({})", unsure.join(", ")) };
            (Short::Unknown(format!(
                "what is left of the {provider} plan could not be read{which}; it is not known to be used up, \
                 and there is no reset to wait for"
            )), action)
        } else {
            return Verdict::Clear;
        };
        if action == Mode::Refuse { Verdict::Refuse(what) } else { Verdict::Warn(what) }
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Verdict {
    Clear,
    Warn(Short),
    Refuse(Short),
}

/// Why a plan holds new work back, in words.
#[derive(Debug, PartialEq)]
pub(crate) enum Short {
    /// A share is at or below its floor.
    Below(String),
    /// A share cannot be told, which says nothing of the plan being used up.
    Unknown(String),
}

impl Short {
    pub(crate) fn what(&self) -> &str {
        match self {
            Self::Below(what) | Self::Unknown(what) => what,
        }
    }
}

fn unusable(problem: String) -> String {
    format!("{problem}; nothing is refused or warned about until it is put right")
}

/// Whether a window is one the model draws on; the names are as the plugin reads them.
fn applies(provider: &str, window: &PlanWindow, model: &str) -> bool {
    let Some(group) = window.group.as_deref().map(str::to_lowercase) else { return true };
    match provider {
        // An Opus or Sonnet window counts only against that family.
        "claude" => model.contains(&group),
        // A group is left out only where the model is known to be of the other one.
        "antigravity" => match group.as_str() {
            "gemini" => !(model.contains("claude") || model.contains("gpt")),
            "claude/gpt" => !model.contains("gemini"),
            _ => true,
        },
        // Another limit of the account, which only the model it is named after draws on.
        _ => model.contains(&group),
    }
}

/// `YYYY-MM-DD HH:MM UTC`.
fn utc(ms: u64) -> String {
    let (days, seconds) = (ms / 86_400_000, ms / 1000 % 86_400);
    let day_of_era = (days + 719_468) % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 { shifted + 3 } else { shifted - 9 };
    // The year counted from March: January and February belong to the next one.
    let year = year_of_era + (days + 719_468) / 146_097 * 400 + u64::from(month <= 2);
    format!("{year}-{month:02}-{day:02} {:02}:{:02} UTC", seconds / 3600, seconds / 60 % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn left(windows: &Windows) -> Vec<(String, Option<u8>)> {
        windows.values()
            .map(|one| (format!("{}{}", one.group.as_ref().map_or(String::new(), |g| format!("{g} ")), one.window), one.remaining))
            .collect()
    }

    #[test]
    fn one_percent_used_is_not_all_of_it() {
        let windows = codex_windows(&json!({ "rateLimits": {
            "primary": { "usedPercent": 1, "windowDurationMins": 300, "resetsAt": 1_780_791_597 },
            "secondary": { "usedPercent": 100, "windowDurationMins": 10_080, "resetsAt": null },
        } }), 7);
        assert_eq!(left(&windows), [("5h".to_owned(), Some(99)), ("weekly".to_owned(), Some(0))]);
        assert_eq!(windows["primary"].resets_at, Some(1_780_791_597_000));
        // Used up without a reset time is still used up.
        assert_eq!(windows["secondary"].resets_at, None);
    }

    #[test]
    fn an_update_changes_only_what_it_names() {
        let mut known = json!({ "rateLimits": { "limitId": "codex",
            "primary": { "usedPercent": 10, "windowDurationMins": 300, "resetsAt": 100 },
            "secondary": { "usedPercent": 92, "windowDurationMins": 10_080, "resetsAt": 200 } } });
        merge_codex_update(&mut known, &json!({ "rateLimits": { "limitId": "codex",
            "primary": { "usedPercent": 12, "windowDurationMins": 300, "resetsAt": null }, "secondary": null } }));
        assert_eq!(known["rateLimits"]["primary"], json!({ "usedPercent": 12, "windowDurationMins": 300, "resetsAt": 100 }));
        assert_eq!(known["rateLimits"]["secondary"]["usedPercent"], 92);

        // Another limit of the account is kept beside the plan's own.
        merge_codex_update(&mut known, &json!({ "rateLimits": { "limitId": "extra",
            "primary": { "usedPercent": 77, "windowDurationMins": 300 } } }));
        assert_eq!(known["rateLimits"]["primary"]["usedPercent"], 12);
        assert_eq!(left(&codex_windows(&known, 1)).last().unwrap(), &("extra 5h".to_owned(), Some(23)));

        // A window of another length is another window.
        merge_codex_update(&mut known, &json!({ "rateLimits": {
            "primary": { "usedPercent": 3, "windowDurationMins": 10_080 } } }));
        assert!(known["rateLimits"]["primary"].get("resetsAt").is_none());
        merge_codex_update(&mut known, &json!({ "rateLimits": "?" }));
        assert_eq!(known["rateLimits"]["primary"]["usedPercent"], 3);
    }

    #[test]
    fn claude_and_antigravity_answers_are_read() {
        let claude = claude_windows(&json!({ "rateLimitType": "five_hour", "resetsAt": 50,
            "unifiedWindows": { "seven_day": { "utilization": 0.21, "resetsAt": 90 } } }), 1);
        assert_eq!(left(&claude), [("5h".to_owned(), None), ("weekly".to_owned(), Some(79))]);
        let known = PlanWindow { remaining: Some(40), ..claude["five_hour"].clone() };
        assert!(!says_more(&claude["five_hour"], Some(&known)));
        assert!(says_more(&claude["five_hour"], Some(&PlanWindow { resets_at: Some(1), ..known })));

        let agy = antigravity_windows(&json!({ "command": { "data": { "groups": [
            { "name": "Gemini Models", "buckets": [
                { "window": "5h", "remaining_fraction": 0.0, "reset_time": "2026-09-09T21:55:15Z" },
                { "window": "weekly", "remaining_fraction": 0.1788 } ] },
            { "name": "Claude and GPT models", "buckets": [
                { "window": "weekly", "remaining_fraction": 0 },
                { "window": "5h", "remaining_fraction": 1, "disabled": true } ] },
        ] } } }), 1).unwrap();
        assert_eq!(left(&agy), [
            ("Gemini 5h".to_owned(), Some(0)), ("Gemini weekly".to_owned(), Some(18)),
            ("Claude/GPT 5h".to_owned(), None), ("Claude/GPT weekly".to_owned(), Some(0)),
        ]);
        assert_eq!(antigravity_windows(&json!({ "response": "not usage" }), 1), None);
    }

    #[test]
    fn times_are_read_in_every_form_the_providers_use() {
        assert_eq!(instant_ms(&json!("1970-01-02T00:00:00Z")), Some(86_400_000));
        assert_eq!(instant_ms(&json!("2026-09-09T21:55:15Z")), Some(1_788_990_915_000));
        assert_eq!(instant_ms(&json!("2026-09-10T06:55:15.123+09:00")), Some(1_788_990_915_000));
        assert_eq!(instant_ms(&json!(1_788_990_915)), Some(1_788_990_915_000));
        assert_eq!(instant_ms(&json!(1_788_990_915_000u64)), Some(1_788_990_915_000));
        for wrong in [json!(null), json!("Mon"), json!("2026-13-01T00:00:00Z"), json!("2026-09-10T06:55:15"), json!("2026-09-10T06:55:15é+09:0"), json!(-1)] {
            assert_eq!(instant_ms(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn a_floor_that_cannot_be_read_is_said_and_not_dropped_in_silence() {
        let window = |group: Option<&str>, window: &str| PlanWindow {
            group: group.map(str::to_owned), window: window.to_owned(), remaining: None, resets_at: None, observed_at: 0,
        };
        let read = Settings::parse(r#"{ "floors": { "codex": { "5h": 30 }, "antigravity": { "5h": 10, "Gemini 5h": 20 } } }"#);
        assert!(read.mode == Mode::Display && read.problem.is_none());
        assert_eq!(read.floor("codex", &window(None, "5h")), Some(30));
        assert_eq!(read.floor("codex", &window(None, "weekly")), Some(30));
        assert_eq!(read.floor("claude", &window(None, "weekly")), Some(10));
        assert_eq!(read.floor("synthetic", &window(None, "5h")), None);
        assert_eq!(read.floor("antigravity", &window(Some("Gemini"), "5h")), Some(20));
        assert_eq!(read.floor("antigravity", &window(Some("Claude/GPT"), "5h")), Some(10));

        assert_eq!(Settings::parse(r#"{ "mode": "off" }"#).mode, Mode::Off);
        assert_eq!(Settings::parse("{}").mode, Mode::Display);
        assert_eq!(Settings::parse(r#"{ "mode": "warn" }"#).mode, Mode::Warn);
        assert_eq!(Settings::parse(r#"{ "mode": "refuse" }"#).mode, Mode::Refuse);
        // Anything that cannot be read leaves the plan shown, and nothing refused or warned about.
        for wrong in [r#""floors": { "codex": { "5h": "30" } }"#, r#""floors": { "codex": { "5h": 101 } }"#,
            r#""floors": { "codex": 30 }"#, r#""floors": { "codexx": { "5h": 30 } }"#, r#""floors": 3"#,
            r#""unknown": { "codex": "no" }"#, r#""floor": {}"#] {
            let read = Settings::parse(&format!(r#"{{ "mode": "refuse", {wrong} }}"#));
            assert!(read.mode == Mode::Display && read.problem.is_some(), "{wrong}");
        }
        for wrong in [r#"{ "mode": "stop" }"#, "nonsense"] {
            let read = Settings::parse(wrong);
            assert!(read.mode == Mode::Display && read.problem.is_some(), "{wrong}");
        }
        assert_eq!(Settings::parse(r#"{ "mode": "off", "floors": 1 }"#).mode, Mode::Off);
    }

    const NOW: u64 = 1_800_000_000_000;

    fn one(group: Option<&str>, window: &str, remaining: Option<u8>) -> PlanWindow {
        PlanWindow { group: group.map(str::to_owned), window: window.to_owned(), remaining,
            resets_at: Some(NOW + 3_600_000), observed_at: NOW }
    }

    fn judged(settings: &str, provider: &str, model: Option<&str>, windows: &[PlanWindow]) -> &'static str {
        match Settings::parse(settings).judge(provider, model, windows, NOW) {
            Verdict::Clear => "clear",
            Verdict::Warn(_) => "warn",
            Verdict::Refuse(_) => "refuse",
        }
    }

    const REFUSE: &str = r#"{ "mode": "refuse" }"#;

    #[test]
    fn a_window_at_its_floor_or_under_it_is_below_it() {
        for (provider, floor) in [("codex", 30), ("claude", 10), ("antigravity", 10)] {
            for window in ["5h", "weekly"] {
                let at = |left| judged(REFUSE, provider, None, &[one(None, window, Some(left))]);
                assert_eq!([at(floor + 1), at(floor), at(floor - 1), at(0)], ["clear", "refuse", "refuse", "refuse"],
                    "{provider} {window}");
            }
        }
        // A floor the person set counts instead.
        let set = r#"{ "mode": "refuse", "floors": { "codex": { "weekly": 15 } } }"#;
        assert_eq!(judged(set, "codex", None, &[one(None, "weekly", Some(16))]), "clear");
        assert_eq!(judged(set, "codex", None, &[one(None, "weekly", Some(15))]), "refuse");
    }

    #[test]
    fn any_one_window_below_its_floor_counts() {
        let windows = [one(None, "5h", Some(90)), one(None, "weekly", Some(5))];
        let Verdict::Refuse(why) = Settings::parse(REFUSE).judge("codex", None, &windows, NOW) else { panic!() };
        let why = why.what();
        assert!(why.contains("weekly 5% left (floor 30%, resets 2027-01-15 09:00 UTC, read 2027-01-15 08:00 UTC)"), "{why}");
        assert!(!why.contains("5h"), "{why}");
    }

    #[test]
    fn a_share_that_cannot_be_one_is_unknown_and_never_a_full_plan() {
        for used in [-0.1, -50.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(left_of(used), None, "{used}");
        }
        assert_eq!([0.0, 69.4, 100.0, 250.0].map(left_of), [Some(100), Some(31), Some(0), Some(0)]);

        let codex = |used: f64| codex_windows(&json!({ "rateLimits": { "primary": { "usedPercent": used } } }), 1)
            ["primary"].remaining;
        assert_eq!((codex(-1.0), codex(101.0)), (None, Some(0)));
        let agy = |left: f64| antigravity_windows(&json!({ "command": { "data": { "groups": [
            { "name": "Gemini Models", "buckets": [{ "window": "5h", "remaining_fraction": left }] } ] } } }), 1)
            .unwrap()["00/5h"].remaining;
        assert_eq!((agy(1.01), agy(5.0), agy(-0.2), agy(1.0), agy(0.0)), (None, None, Some(0), Some(100), Some(0)));
        let claude = |said: Value| claude_windows(&json!({ "unifiedWindows": { "five_hour": said } }), 1)
            .get("five_hour").and_then(|window| window.remaining);
        assert_eq!(claude(json!({ "utilization": -0.5 })), None);
        assert_eq!(claude(json!({ "utilization": -3 })), None);
        assert_eq!(claude(json!({ "utilization": 140 })), Some(0));
        assert_eq!(claude(json!({ "utilization": -3, "status": "rejected" })), Some(0));
        assert!(claude_unreadable(&json!({ "rateLimitType": "five_hour", "utilization": -1 }), "five_hour"));
        assert!(!claude_unreadable(&json!({ "rateLimitType": "five_hour" }), "five_hour"));
    }

    #[test]
    fn a_new_reset_time_drops_the_old_share_until_one_is_said() {
        let mut known = json!({ "rateLimits": {
            "primary": { "usedPercent": 10, "windowDurationMins": 300, "resetsAt": 4_000_000_000u64 } } });
        // The same reset, however it is written, keeps it.
        merge_codex_update(&mut known, &json!({ "rateLimits": { "primary": { "resetsAt": 4_000_000_000_000u64 } } }));
        merge_codex_update(&mut known, &json!({ "rateLimits": { "primary": { "resetsAt": 4_000_000_000u64 } } }));
        assert_eq!(known["rateLimits"]["primary"]["usedPercent"], 10);
        merge_codex_update(&mut known, &json!({ "rateLimits": { "primary": { "resetsAt": 4_000_000_200u64 } } }));
        assert_eq!(codex_windows(&known, 1)["primary"].remaining, None);
        merge_codex_update(&mut known, &json!({ "rateLimits": { "primary": { "usedPercent": 3, "resetsAt": 4_000_000_300u64 } } }));
        assert_eq!(codex_windows(&known, 1)["primary"].remaining, Some(97));
    }

    #[test]
    fn times_carry_their_year() {
        assert_eq!(utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(utc(instant_ms(&json!("2026-12-31T23:59:00Z")).unwrap()), "2026-12-31 23:59 UTC");
        assert_eq!(utc(instant_ms(&json!("2028-02-29T01:02:00Z")).unwrap()), "2028-02-29 01:02 UTC");
    }

    #[test]
    fn a_plan_that_cannot_be_read_is_not_said_to_be_used_up() {
        let Verdict::Refuse(why) = Settings::parse(REFUSE).judge("codex", None, &[], NOW) else { panic!() };
        assert!(matches!(&why, Short::Unknown(what) if what.contains("could not be read")
            && what.contains("not known to be used up")), "{why:?}");
    }

    #[test]
    fn a_floor_for_a_window_that_is_neither_known_nor_read_is_said_and_changes_nothing() {
        let named = |provider: &str, window: &str, read: &[PlanWindow]| {
            let settings = Settings::parse(
                &format!(r#"{{ "mode": "refuse", "floors": {{ "{provider}": {{ "{window}": 50 }} }} }}"#));
            assert!(settings.mode == Mode::Refuse && settings.problem.is_none());
            settings.unmatched(|asked| if asked == provider { read.iter().collect() } else { Vec::new() })
        };
        let usual = [one(None, "5h", Some(50)), one(None, "weekly", Some(50))];
        for slot in ["primary", "secondary"] {
            let said = named("codex", slot, &usual).unwrap_or_default();
            assert!(said.contains("name it 5h or weekly"), "{said}");
            // A window Codex gave no length goes by its place, and the floor holds for it.
            assert_eq!(named("codex", slot, &[one(None, slot, Some(50))]), None);
        }
        for (provider, window) in [("codex", "week"), ("codex", "5 h"), ("antigravity", "Gemni 5h")] {
            let said = named(provider, window, &[]).unwrap_or_default();
            assert!(said.contains(&window.to_lowercase()) && said.contains(provider), "{said}");
        }
        for (provider, window) in [("codex", "5H"), ("codex", "Weekly"), ("claude", "Opus weekly"),
            ("antigravity", "Claude/GPT 5h")] {
            assert_eq!(named(provider, window, &[]), None, "{window}");
        }
        // A name only the provider knows is right once it has been read.
        let read = [one(Some("Spark"), "300min", Some(50))];
        assert!(named("codex", "spark 300min", &[]).is_some());
        assert_eq!(named("codex", "spark 300min", &read), None);
        assert_eq!(named("codex", "300min", &read), None);
    }

    #[test]
    fn the_mode_says_what_is_done() {
        let low = [one(None, "5h", Some(1))];
        for (mode, done) in [("off", "clear"), ("display", "clear"), ("warn", "warn"), ("refuse", "refuse")] {
            let settings = format!(r#"{{ "mode": "{mode}" }}"#);
            assert_eq!(judged(&settings, "codex", None, &low), done);
            assert_eq!(judged(&settings, "codex", None, &[]), done);
        }
        assert_eq!(judged("{}", "codex", None, &low), "clear");
        assert_eq!(judged(REFUSE, "synthetic", None, &low), "clear");
    }

    #[test]
    fn an_unknown_plan_refuses_codex_and_warns_of_the_others() {
        let partial = [one(None, "5h", Some(90)), one(None, "weekly", None)];
        assert_eq!(judged(REFUSE, "codex", None, &[]), "refuse");
        assert_eq!(judged(REFUSE, "codex", None, &partial), "refuse");
        assert_eq!(judged(REFUSE, "claude", None, &partial), "warn");
        assert_eq!(judged(REFUSE, "antigravity", None, &[]), "warn");
        assert_eq!(judged(r#"{ "mode": "refuse", "unknown": { "codex": "warn", "claude": "refuse" } }"#,
            "codex", None, &[]), "warn");
        assert_eq!(judged(r#"{ "mode": "refuse", "unknown": { "claude": "refuse" } }"#, "claude", None, &[]), "refuse");
        assert_eq!(judged(r#"{ "mode": "warn", "unknown": { "claude": "refuse" } }"#, "claude", None, &[]), "warn");
        assert_eq!(judged(r#"{ "mode": "refuse", "unknown": { "codex": "allow" } }"#, "codex", None, &[]), "clear");
        // A window the plan does not have is not one that is unknown.
        assert_eq!(judged(REFUSE, "codex", None, &[one(None, "weekly", Some(90))]), "clear");
    }

    #[test]
    fn old_shares_hold_only_where_they_can_not_have_risen() {
        let old = |left, resets_at| PlanWindow { observed_at: NOW - STALE_MS - 1, resets_at, ..one(None, "5h", Some(left)) };
        let codex = |window| judged(REFUSE, "claude", None, &[window]);
        assert_eq!(codex(old(5, Some(NOW + 1))), "refuse");
        assert_eq!(codex(old(5, None)), "warn");
        assert_eq!(codex(old(90, Some(NOW + 1))), "warn");
        assert_eq!(codex(PlanWindow { resets_at: Some(NOW), ..one(None, "5h", Some(0)) }), "warn");
        assert_eq!(codex(PlanWindow { resets_at: None, ..one(None, "5h", Some(0)) }), "refuse");
    }

    #[test]
    fn a_group_counts_only_against_its_models() {
        let agy = [one(Some("Gemini"), "5h", Some(0)), one(Some("Claude/GPT"), "5h", Some(80))];
        assert_eq!(judged(REFUSE, "antigravity", Some("claude-sonnet"), &agy), "clear");
        assert_eq!(judged(REFUSE, "antigravity", Some("gemini-pro"), &agy), "refuse");
        assert_eq!(judged(REFUSE, "antigravity", None, &agy), "refuse");
        let claude = [one(None, "5h", Some(80)), one(Some("Opus"), "weekly", Some(0))];
        assert_eq!(judged(REFUSE, "claude", Some("claude-opus-9"), &claude), "refuse");
        assert_eq!(judged(REFUSE, "claude", Some("claude-sonnet-9"), &claude), "clear");
        let codex = [one(None, "5h", Some(80)), one(Some("spark"), "5h", Some(0))];
        assert_eq!(judged(REFUSE, "codex", Some("gpt-9"), &codex), "clear");
        assert_eq!(judged(REFUSE, "codex", Some("gpt-9-spark"), &codex), "refuse");
    }
}
