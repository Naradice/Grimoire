//! What each provider last said about the account's rate limits.
//!
//! Core keeps the provider's own words and reads none of them: the plugin already
//! parses them for its usage meter. In memory only, so a restarted Core knows
//! nothing until a provider speaks again.

use crate::AppState;
use crate::provider_session::lock;
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Windows one provider may name; far above what any reports.
const MAX_WINDOWS: usize = 16;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageEntry {
    payload: Value,
    /// Epoch milliseconds.
    observed_at: u64,
}

#[derive(Default)]
pub(crate) struct ProviderUsage {
    /// By provider id, then by the window the provider names.
    entries: Mutex<BTreeMap<String, BTreeMap<String, UsageEntry>>>,
}

impl ProviderUsage {
    pub(crate) fn record(&self, provider_id: &str, window: &str, payload: &Value) {
        let observed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let mut entries = lock(&self.entries);
        let windows = entries.entry(provider_id.to_owned()).or_default();
        if windows.len() < MAX_WINDOWS || windows.contains_key(window) {
            windows.insert(window.to_owned(), UsageEntry { payload: payload.clone(), observed_at });
        }
    }

    /// Oldest first, so that a reader applying them in order ends on the latest.
    fn snapshot(&self) -> BTreeMap<String, Vec<UsageEntry>> {
        lock(&self.entries)
            .iter()
            .map(|(provider, windows)| {
                let mut listed: Vec<UsageEntry> = windows.values().cloned().collect();
                listed.sort_by_key(|entry| entry.observed_at);
                (provider.clone(), listed)
            })
            .collect()
    }
}

#[derive(Serialize)]
struct UsageResponse {
    providers: BTreeMap<String, Vec<UsageEntry>>,
}

async fn read(State(state): State<Arc<AppState>>) -> Json<UsageResponse> {
    Json(UsageResponse { providers: state.usage.snapshot() })
}

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/provider-usage", get(read))
}
