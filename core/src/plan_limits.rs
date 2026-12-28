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

fn left_of(used: f64) -> Option<u8> {
    used.is_finite().then(|| (100.0 - used).clamp(0.0, 100.0).round() as u8)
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
        let unified = &info["unifiedWindows"][key];
        let said = if used_by_claude(unified).is_some() {
            unified
        } else if info["rateLimitType"] == key {
            info
        } else {
            continue;
        };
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

/// Claude gives a share of one, or a percentage; the plugin's meter reads it the same way.
fn used_by_claude(said: &Value) -> Option<f64> {
    match said["utilization"].as_f64() {
        Some(share) if share > 0.0 && share <= 1.0 => Some(share * 100.0),
        Some(percent) => Some(percent),
        None => (said["status"] == "rejected").then_some(100.0),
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

/// `usage.json` beside the database. Read again each time, so a change needs no restart:
///
/// ```json
/// { "mode": "display", "floors": { "codex": { "5h": 30, "weekly": 15 },
///   "antigravity": { "Gemini 5h": 10 } } }
/// ```
///
/// A floor is the percent to be left. It is only shown for now; nothing is refused by it.
#[derive(Default)]
pub(crate) struct Settings {
    pub(crate) off: bool,
    floors: BTreeMap<String, BTreeMap<String, u8>>,
    /// What could not be read, said aloud: a floor silently ignored looks like one that holds.
    pub(crate) problem: Option<String>,
}

impl Settings {
    pub(crate) fn read(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(_) => Self { problem: Some("usage.json could not be read".to_owned()), ..Self::default() },
        }
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        let Ok(Value::Object(root)) = serde_json::from_str(text.trim_start_matches('\u{feff}')) else {
            settings.problem = Some("usage.json is not a JSON object".to_owned());
            return settings;
        };
        match root.get("mode").map(|mode| mode.as_str().unwrap_or("")) {
            None | Some("display") => {}
            Some("off") => settings.off = true,
            Some(_) => settings.problem = Some("usage.json: mode must be \"off\" or \"display\"".to_owned()),
        }
        for (provider, windows) in root.get("floors").and_then(Value::as_object).into_iter().flatten() {
            for (window, floor) in windows.as_object().into_iter().flatten() {
                match floor.as_u64().filter(|floor| *floor <= 100) {
                    Some(floor) => {
                        settings.floors.entry(provider.to_lowercase()).or_default()
                            .insert(window.to_lowercase(), floor as u8);
                    }
                    None => settings.problem = Some(format!(
                        "usage.json: the floor of {provider} {window} must be a whole number from 0 to 100"
                    )),
                }
            }
        }
        settings
    }

    /// The floor named for the group's window, else the one named for that window in every group.
    pub(crate) fn floor(&self, provider: &str, window: &PlanWindow) -> Option<u8> {
        let floors = self.floors.get(provider)?;
        window.group.as_ref()
            .and_then(|group| floors.get(&format!("{group} {}", window.window).to_lowercase()))
            .or_else(|| floors.get(&window.window))
            .copied()
    }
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
        assert!(!read.off && read.problem.is_none());
        assert_eq!(read.floor("codex", &window(None, "5h")), Some(30));
        assert_eq!(read.floor("codex", &window(None, "weekly")), None);
        assert_eq!(read.floor("antigravity", &window(Some("Gemini"), "5h")), Some(20));
        assert_eq!(read.floor("antigravity", &window(Some("Claude/GPT"), "5h")), Some(10));

        assert!(Settings::parse(r#"{ "mode": "off" }"#).off);
        for wrong in [r#"{ "floors": { "codex": { "5h": "30" } } }"#, r#"{ "mode": "refuse" }"#, "nonsense"] {
            let read = Settings::parse(wrong);
            assert!(!read.off && read.problem.is_some(), "{wrong}");
        }
    }
}
