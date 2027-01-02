//! The internal agent-communication foundation (docs/a2a/, Phase 1).
//!
//! Tasks follow the A2A 1.0 data model. Everything Grimoire adds - waits, the
//! action outbox, mechanism ownership, policy snapshots - lives in its own
//! tables and never changes the meaning of a standard field. Nothing here
//! starts a provider process or an HTTP server: local agents talk through
//! `endpoint::LocalEndpoint`, which calls the manager inside one transaction.
//! `scheduler::tick` is the one pass that turns decided actions into wakes and escalations,
//! through the `dispatch::AgentRuntime` and `escalation::EscalationSink` boundaries.

pub(crate) mod approval;
pub(crate) mod authz;
pub(crate) mod chains;
pub(crate) mod decider;
pub(crate) mod dispatch;
pub(crate) mod endpoint;
pub(crate) mod escalation;
pub(crate) mod executors;
pub(crate) mod groups;
pub(crate) mod human;
pub(crate) mod ids;
pub(crate) mod lineage;
pub(crate) mod manager;
pub(crate) mod metrics;
pub(crate) mod model;
pub(crate) mod outbox;
pub(crate) mod policy;
pub(crate) mod resolver;
pub(crate) mod scheduler;
pub(crate) mod state;
pub(crate) mod store;
pub(crate) mod waits;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_approval;
#[cfg(test)]
mod tests_chains;
#[cfg(test)]
mod tests_groups;
#[cfg(test)]
mod tests_human;
#[cfg(test)]
mod tests_limits;
#[cfg(test)]
mod tests_lineage;
#[cfg(test)]
mod tests_phase1;

/// Brings A2A state back after a restart: leases that ran out, wakes whose run was failed by
/// `reconcile_orphan_provider_runs`, deliveries that were in flight, and waits whose condition
/// came true while Core was down. Dispatch attempts are not decided here: they need the runtime,
/// and `scheduler::tick` asks it. Without tasks in `managed` or `shadow` mechanism every statement
/// finds nothing.
pub(crate) fn recover_at_startup(runs: &crate::runs::Runs) -> rusqlite::Result<()> {
    let now = endpoint::now_ms();
    scheduler::recover_all(runs, now)?;
    runs.with_transaction(|tx| {
        let mut ctx = manager::Ctx::new(now, &manager::NoDecider);
        waits::recover(tx, &mut ctx, &manager::RecoveryLimits::default())
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok::<_, rusqlite::Error>(((), ctx.feed))
    })
}
