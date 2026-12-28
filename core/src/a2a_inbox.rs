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

/// Delivers every waiting answer. Returns how many reached their task.
pub(crate) fn pull(state: &AppState) -> usize {
    let Some(pending) = inbox_tools::core_get(
        state,
        &format!("/api/v1/deliveries/pending?adapter={ADAPTER}&includeFailedAutoRetryable=true&limit=200"),
    ) else {
        return 0;
    };
    let mut delivered = 0;
    for delivery in pending["deliveries"].as_array().into_iter().flatten() {
        let (Some(id), Some(item)) = (delivery["id"].as_str(), delivery["itemId"].as_str()) else {
            continue;
        };
        if !inbox_tools::safe_id(id) || !inbox_tools::safe_id(item) {
            continue;
        }
        // Another computer's Core on the same server hears of this one too. Taken here, an answer to
        // its task would be reported as one for a task that is gone, and never reach it. The task id
        // does not tell: it is made from names an agent chose, which may be the same there.
        if !matches!(state.runs.registered_item(item), Ok(true)) {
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
