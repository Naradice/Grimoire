//! The internal agent-communication foundation (docs/a2a/, Phase 1).
//!
//! Tasks follow the A2A 1.0 data model. Everything Grimoire adds - waits, the
//! action outbox, mechanism ownership, policy snapshots - lives in its own
//! tables and never changes the meaning of a standard field. Nothing here
//! starts a provider process or an HTTP server: local agents talk through
//! `endpoint::LocalEndpoint`, which calls the manager inside one transaction.

pub(crate) mod endpoint;
pub(crate) mod executors;
pub(crate) mod ids;
pub(crate) mod manager;
pub(crate) mod model;
pub(crate) mod outbox;
pub(crate) mod policy;
pub(crate) mod state;
pub(crate) mod store;
pub(crate) mod waits;

#[cfg(test)]
mod tests;

/// Brings A2A state back after a restart: leases that ran out, wakes whose run was failed by
/// `reconcile_orphan_provider_runs`, and waits whose condition came true while Core was down.
/// Without tasks in `managed` or `shadow` mechanism every statement finds nothing.
pub(crate) fn recover_at_startup(runs: &crate::runs::Runs) -> rusqlite::Result<()> {
    let now = endpoint::now_ms();
    runs.with_transaction(|tx| {
        outbox::recover(tx, now)?;
        outbox::requeue_wakes_of_failed_runs(tx, now)?;
        let mut ctx = manager::Ctx::new(now, &manager::NoDecider);
        waits::recover(tx, &mut ctx, &manager::RecoveryLimits::default())
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        Ok::<_, rusqlite::Error>(((), ctx.feed))
    })
}
