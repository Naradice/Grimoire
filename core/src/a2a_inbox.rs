//! The person's answer to a task escalation, coming back from the inbox.
//!
//! Core addresses escalations to its own delivery adapter, so the answer does not need Obsidian or a
//! chat tab: Core claims the delivery, gives the answer to the task as the person's message (which
//! satisfies what the task waited for and wakes its assignee), and reports the delivery. The message
//! id is the delivery id, so a delivery claimed again after a crash changes nothing the second time.

use crate::a2a::authz::Caller;
use crate::a2a::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest};
use crate::a2a::model::{Message, Part, Role};
use crate::events::DurableEvent;
use crate::{AppState, inbox_tools};
use serde_json::{Value, json};

pub(crate) const ADAPTER: &str = "grimoire-core";
const OWNER: &str = "grimoire-core";

/// Whether any escalation has reached the inbox, so that an answer may be waiting.
pub(crate) fn expects_answers(state: &AppState) -> rusqlite::Result<bool> {
    state.runs.with_transaction(|tx| {
        let found: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM escalations WHERE status = 'delivered')
                 OR EXISTS (SELECT 1 FROM human_waits WHERE reminders > 0)",
            [],
            |r| r.get(0),
        )?;
        Ok::<_, rusqlite::Error>((found, Vec::<DurableEvent>::new()))
    })
}

/// What the person said: their words, else the option they chose.
fn answer_text(detail: &Value, answer_id: Option<&str>) -> String {
    let answers = detail["answers"].as_array();
    let answer = answers.and_then(|all| {
        all.iter()
            .find(|a| answer_id.is_some() && a["id"].as_str() == answer_id)
            .or_else(|| all.last())
    });
    if let Some(text) = answer.and_then(|a| a["text"].as_str()).filter(|t| !t.trim().is_empty()) {
        return text.to_owned();
    }
    let chosen = answer.and_then(|a| a["optionId"].as_str()).and_then(|id| {
        detail["item"]["options"].as_array()?.iter().find(|o| o["id"].as_str() == Some(id))?["label"].as_str()
    });
    chosen.map_or_else(|| "The person marked this as done.".to_owned(), str::to_owned)
}

/// The most waiting deliveries the server lists. It has no way to ask for those after them.
const PENDING_LIMIT: usize = 200;

/// A cursor as a query value. What it is made of is the server's own business.
pub(crate) fn encoded(cursor: &str) -> String {
    cursor.bytes().map(|byte| match byte {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => char::from(byte).to_string(),
        _ => format!("%{byte:02X}"),
    }).collect()
}

/// The waiting deliveries of the items this Core registered.
///
/// Another computer's Core on the same server hears of ours too, and we of its. Taken here, an
/// answer to its task would be reported as one for a task that is gone, and never reach it. The task
/// id does not tell: it is made from names an agent chose, which may be the same there.
///
/// The server lists deliveries oldest first and cuts the list off, so enough answers that nobody
/// takes, for a computer no longer in use, would hide every newer one. A full list is therefore
/// completed from the items, which are listed to the end.
fn waiting(get: impl Fn(&str) -> Option<Value>, registered: impl Fn(&str) -> bool) -> Vec<Value> {
    let ours = |id: &Value| id.as_str().is_some_and(|id| inbox_tools::safe_id(id) && registered(id));
    let Some(pending) = get(&format!(
        "/api/v1/deliveries/pending?adapter={ADAPTER}&includeFailedAutoRetryable=true&limit={PENDING_LIMIT}"
    )) else {
        return Vec::new();
    };
    let listed = pending["deliveries"].as_array().map_or(&[][..], Vec::as_slice);
    let mut found: Vec<Value> = listed.iter().filter(|delivery| ours(&delivery["itemId"])).cloned().collect();
    if listed.len() < PENDING_LIMIT {
        return found;
    }
    for state in ["pending", "failed"] {
        let mut cursor = String::new();
        loop {
            let Some(page) =
                get(&format!("/api/v1/items?sourceSystem=grimoire&deliveryState={state}&limit=50{cursor}"))
            else {
                return found;
            };
            for entry in page["items"].as_array().into_iter().flatten() {
                let item = &entry["item"]["id"];
                if !ours(item) || found.iter().any(|delivery| delivery["itemId"] == *item) {
                    continue;
                }
                let detail = get(&format!("/api/v1/items/{}", item.as_str().unwrap_or_default()));
                // An agent's own question is registered here too, and its answer is the plugin's to
                // take. A failed one is taken again only when the server would list it; whether its
                // time has come is for the server to say, when it is begun.
                let delivery = detail.as_ref().and_then(|detail| detail["deliveries"].as_array()?.last());
                found.extend(delivery.filter(|delivery| {
                    delivery["adapter"] == ADAPTER
                        && delivery["state"] == state
                        && (state == "pending"
                            || delivery["retryPolicy"] == "auto"
                                && delivery["waitsForPerson"] != true
                                && delivery["nextRetryAt"].is_string())
                }).cloned());
            }
            let next = page["nextCursor"].as_str().map(|next| format!("&cursor={}", encoded(next)));
            match next {
                Some(next) if next != cursor => cursor = next,
                _ => break,
            }
        }
    }
    found
}

/// Delivers every waiting answer. Returns how many reached their task.
pub(crate) fn pull(state: &AppState) -> usize {
    let pending = waiting(
        |path| inbox_tools::core_get(state, path),
        |item| matches!(state.runs.registered_item(item), Ok(true)),
    );
    let mut delivered = 0;
    for delivery in &pending {
        let (Some(id), Some(item)) = (delivery["id"].as_str(), delivery["itemId"].as_str()) else {
            continue;
        };
        if !inbox_tools::safe_id(id) {
            continue;
        }
        // An earlier pass may hold it.
        if inbox_tools::core_post(
            state,
            &format!("/api/v1/deliveries/{id}/begin"),
            &format!("grimoire-core-begin-{id}-{}", delivery["attemptCount"].as_i64().unwrap_or(0)),
            &json!({ "leaseOwner": OWNER, "leaseSeconds": 60 }),
        )
        .is_none()
        {
            continue;
        }
        // A reminder asks for nothing, so what is said to it changes nothing.
        if delivery["target"]["reminderFor"].is_string() {
            let _ = inbox_tools::core_post(
                state,
                &format!("/api/v1/deliveries/{id}/result"),
                &format!("grimoire-core-result-{id}"),
                &json!({ "leaseOwner": OWNER, "outcome": "delivered" }),
            );
            continue;
        }
        let Some(detail) = inbox_tools::core_get(state, &format!("/api/v1/items/{item}")) else {
            continue;
        };
        let task = delivery["target"]["taskId"].as_str().unwrap_or_default();
        let message = Message {
            message_id: format!("inbox-{id}"),
            context_id: None,
            task_id: Some(task.to_owned()),
            role: Role::User,
            parts: vec![Part::text(&answer_text(&detail, delivery["answerId"].as_str()))],
            metadata: Some(json!({ "grimoire.intent": "answer" })),
            extensions: Vec::new(),
            reference_task_ids: Vec::new(),
        };
        let sent = LocalEndpoint::new(&state.runs).send_message(
            &Caller::Human,
            SendRequest {
                task_id: Some(task.to_owned()),
                new_task: None,
                parent_task_id: None,
                message,
                remote: Default::default(),
            },
        );
        let result = match sent {
            Ok(_) => {
                delivered += 1;
                json!({ "leaseOwner": OWNER, "outcome": "delivered" })
            }
            // The task ended or is gone: there is nothing to resume, and the person is told why.
            Err(error) => json!({
                "leaseOwner": OWNER,
                "outcome": "skipped",
                "errorCode": "task_not_resumable",
                "errorMessage": format!("{error:?}").chars().take(500).collect::<String>(),
            }),
        };
        let _ = inbox_tools::core_post(
            state,
            &format!("/api/v1/deliveries/{id}/result"),
            &format!("grimoire-core-result-{id}"),
            &result,
        );
    }
    delivered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_answers_are_found_behind_more_foreign_ones_than_the_server_lists() {
        // Newest first, as the server lists items: ours last, behind 250 of a Core no longer in use.
        let delivery = |item: &str, adapter: &str, state: &str| json!({
            "id": format!("dlv_{item}"), "itemId": item, "adapter": adapter, "state": state,
            "retryPolicy": "auto", "waitsForPerson": item == "ours_held", "nextRetryAt": "2026-01-01T00:00:00Z",
        });
        let ours = [
            delivery("ours_pending", ADAPTER, "pending"),
            delivery("ours_question", "grimoire", "pending"),
            delivery("ours_failed", ADAPTER, "failed"),
            delivery("ours_held", ADAPTER, "failed"),
        ];
        let all = |foreign: usize| -> Vec<Value> {
            (0..foreign).map(|n| delivery(&format!("theirs_{n}"), ADAPTER, "pending")).chain(ours.clone()).collect()
        };
        let found = |foreign: usize| {
            let all = all(foreign);
            let get = |path: &str| {
                if path.starts_with("/api/v1/deliveries/pending?") {
                    let listed: Vec<_> = all.iter()
                        .filter(|d| d["adapter"] == ADAPTER && d["waitsForPerson"] != true).take(200).collect();
                    return Some(json!({ "deliveries": listed }));
                }
                if let Some(query) = path.strip_prefix("/api/v1/items?") {
                    let of = |name: &str| query.split('&').find_map(|p| p.strip_prefix(name)).unwrap_or_default();
                    // A cursor that only comes back whole when it is encoded.
                    let from: usize = match of("cursor=") {
                        "" => 0,
                        cursor => cursor.strip_prefix("a%2Bb%26c%3D%2F%20").unwrap().parse().unwrap(),
                    };
                    let matching: Vec<_> = all.iter().filter(|d| d["state"] == of("deliveryState=")).collect();
                    let items: Vec<_> = matching.iter().skip(from).take(50)
                        .map(|d| json!({ "item": { "id": d["itemId"] } })).collect();
                    let next = (from + 50 < matching.len()).then(|| format!("a+b&c=/ {}", from + 50));
                    return Some(json!({ "items": items, "nextCursor": next }));
                }
                let id = path.strip_prefix("/api/v1/items/")?;
                Some(json!({ "deliveries": [all.iter().find(|d| d["itemId"] == id)?] }))
            };
            let found = waiting(get, |item| item.starts_with("ours_"));
            found.iter().map(|d| d["itemId"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(found(3), ["ours_pending", "ours_failed"]);
        assert_eq!(found(250), ["ours_pending", "ours_failed"]);
    }
}
