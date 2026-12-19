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
        // Also what recovery or a fence ended above, and what a stopped process left.
        super::chains::settle_failed_into(tx, now, &mut feed)?;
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

    // Runs already admitted for work that has since been canceled or handed over are stopped.
    let revoked = runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((dispatch::revocable(tx)?, Vec::<DurableEvent>::new())))?;
    for dispatch_row in revoked {
        services.runtime.cancel(&dispatch_row.dispatch_id);
        runs.with_transaction(|tx| Ok::<_, rusqlite::Error>((dispatch::mark_revoked(tx, now, &dispatch_row)?, Vec::<DurableEvent>::new())))?;
    }

    // One dispatch at a time (P2-B): record the attempt, revalidate it immediately before its own
    // call, call with no transaction open, record the answer.
    for _ in 0..BATCH {
        let Some(attempt) = runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((dispatch::begin_attempt(tx, now)?, Vec::<DurableEvent>::new()))
        })?
        else {
            break;
        };
        let Some(attempt) = runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((dispatch::confirm_before_call(tx, now, &attempt)?, Vec::<DurableEvent>::new()))
        })?
        else {
            continue;
        };
        let outcome = services.runtime.start(&attempt.request());
        if matches!(outcome, dispatch::StartOutcome::Started { .. }) {
            report.dispatches_started += 1;
        }
        runs.with_transaction(|tx| {
            Ok::<_, rusqlite::Error>((dispatch::record_start(tx, now, &attempt, outcome)?, Vec::<DurableEvent>::new()))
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
