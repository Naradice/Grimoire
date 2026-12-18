//! One pass of the scheduler: due waits, due actions, dispatches, deliveries.
//!
//! `tick` is a function, not a process (ADR-010): Core already has a tokio runtime and a clock, and
//! Phase 2 calls this from a task it spawns there. Nothing in Phase 1 starts that task, so this
//! build starts no worker and wakes no agent by itself. Each step is its own short transaction;
//! calls out of the process (`AgentRuntime::start`, `EscalationSink::deliver`) happen between
//! transactions, never inside one.

use super::dispatch::{self, AgentRuntime};
use super::escalation::{self, EscalationSink};
use super::executors::BuiltinExecutor;
use super::manager::{Ctx, Decider, RecoveryLimits};
use super::outbox;
use super::waits;
use crate::events::DurableEvent;
use crate::runs::Runs;

pub(crate) struct Services<'a> {
    pub runtime: &'a dyn AgentRuntime,
    pub sink: &'a dyn EscalationSink,
    pub decider: &'a dyn Decider,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Tick {
    pub waits_expired: usize,
    pub actions_done: usize,
    pub actions_other: usize,
    pub dispatches_started: usize,
    pub dispatches_reconciled: usize,
    pub escalations_delivered: usize,
}

const LEASE_MS: i64 = 60_000;
/// A dispatch attempt that has had this long to be answered is looked up with the runtime.
const ATTEMPT_GRACE_MS: i64 = 30_000;
/// A pass handles at most this many of each; the next pass continues.
const BATCH: usize = 64;

pub(crate) fn tick(runs: &Runs, services: &Services<'_>, now: i64, limits: &RecoveryLimits) -> rusqlite::Result<Tick> {
    let mut report = Tick::default();

    report.waits_expired = runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(now, services.decider);
        let n = waits::expire_due(tx, &mut ctx, limits).map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok::<_, rusqlite::Error>((n, ctx.feed))
    })?;
    runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((outbox::recover(tx, now)?, Vec::<DurableEvent>::new())))?;

    // Executors only write to the database, so a batch of claims and effects is one transaction:
    // all of it commits or none of it does, and a crash leaves every action pending.
    let (done, other) = runs.with_transaction(|tx| {
        let (mut done, mut other) = (0, 0);
        let mut feed = Vec::new();
        for _ in 0..BATCH {
            let Some(claimed) = outbox::claim_next(tx, now, LEASE_MS)? else { break };
            if outbox::execute_claimed(tx, now, &claimed, &BuiltinExecutor, &mut feed)? == outbox::Finish::Done {
                done += 1;
            } else {
                other += 1;
            }
        }
        Ok::<_, rusqlite::Error>(((done, other), feed))
    })?;
    report.actions_done = done;
    report.actions_other = other;

    // Attempts nobody answered, and confirmed runs not looked at lately: ask the runtime (no
    // transaction held while asking), then write all the answers in one.
    let stale = runs.with_transaction(|tx| {
        Ok::<_, rusqlite::Error>((dispatch::needing_inspection(tx, now, ATTEMPT_GRACE_MS, BATCH)?, Vec::<DurableEvent>::new()))
    })?;
    if !stale.is_empty() {
        let answers: Vec<_> = stale.into_iter().map(|d| (services.runtime.inspect(&d.dispatch_id), d)).collect();
        report.dispatches_reconciled = answers.len();
        runs.with_transaction(|tx| {
            for (inspection, dispatch_row) in answers {
                dispatch::reconcile_one(tx, now, &dispatch_row, inspection)?;
            }
            Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
        })?;
    }

    // Record every attempt first, in one commit: a crash during any call leaves a trace per attempt.
    let attempts = runs.with_transaction(|tx| {
        let mut taken = Vec::new();
        for _ in 0..BATCH {
            let Some(attempt) = dispatch::begin_attempt(tx, now)? else { break };
            taken.push(attempt);
        }
        Ok::<_, rusqlite::Error>((taken, Vec::<DurableEvent>::new()))
    })?;
    // Then check each once more, right before its call: it may have been cancelled, fenced by a
    // hand-off, or forbidden by a policy imposed since it was made (read-only unless one is).
    let attempts = if attempts.is_empty() {
        attempts
    } else {
        runs.with_transaction(|tx| {
            let mut still = Vec::new();
            for attempt in attempts {
                if let Some(confirmed) = dispatch::confirm_before_call(tx, now, &attempt)? {
                    still.push(confirmed);
                }
            }
            Ok::<_, rusqlite::Error>((still, Vec::<DurableEvent>::new()))
        })?
    };
    if !attempts.is_empty() {
        let outcomes: Vec<_> = attempts
            .into_iter()
            .map(|attempt| {
                let outcome = services.runtime.start(&attempt.request());
                (attempt, outcome)
            })
            .collect();
        report.dispatches_started = outcomes.iter().filter(|(_, o)| matches!(o, dispatch::StartOutcome::Started { .. })).count();
        runs.with_transaction(|tx| {
            for (attempt, outcome) in outcomes {
                dispatch::record_start(tx, now, &attempt, outcome)?;
            }
            Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
        })?;
    }

    let items = runs.with_transaction(|tx| {
        let mut taken = Vec::new();
        for _ in 0..BATCH {
            let Some(item) = escalation::begin_delivery(tx, now)? else { break };
            taken.push(item);
        }
        Ok::<_, rusqlite::Error>((taken, Vec::<DurableEvent>::new()))
    })?;
    if !items.is_empty() {
        let results: Vec<_> = items.into_iter().map(|item| (services.sink.deliver(&item), item)).collect();
        report.escalations_delivered = results.iter().filter(|(r, _)| r.is_ok()).count();
        runs.with_transaction(|tx| {
            for (result, item) in results {
                escalation::record_delivery(tx, now, &item, result)?;
            }
            Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
        })?;
    }
    Ok(report)
}

/// Core restarted: nothing the previous process had half-finished is forgotten.
pub(crate) fn recover_all(runs: &Runs, now: i64) -> rusqlite::Result<()> {
    runs.with_transaction(|tx| {
        outbox::recover(tx, now)?;
        outbox::requeue_wakes_of_failed_runs(tx, now)?;
        escalation::recover(tx, now)?;
        Ok::<_, rusqlite::Error>(((), Vec::<DurableEvent>::new()))
    })
}
