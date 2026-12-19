//! Phase 3 review, P3-01 and P3-02: what a group and a dependency wait for is the whole chain.

use super::chains;
use super::decider::PolicyDecider;
use super::executors::BuiltinExecutor;
use super::groups::{self, Sync};
use super::manager::{self, A2aError, ApplyStatus, Ctx, Mechanism, NewTask};
use super::model::TaskState;
use super::outbox::{self, ActionKind};
use super::tests::{Db, T0, actions, claim, execute, row, sql, thread};
use crate::runs::Runs;
use serde_json::{Value, json};

/// Roles pm, design, developer, qa with one agent each. A finished design goes on to a developer.
fn world(db: &Db) -> Runs {
    let runs = db.open();
    thread(&runs, "t-pm");
    sql(&runs, |tx| {
        tx.execute("INSERT OR IGNORE INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        for role in ["pm", "design", "developer", "qa"] {
            tx.execute("INSERT OR IGNORE INTO roles (id, name, version, updated_at_ms) VALUES (?1, ?1, 1, 0)", [role])?;
            tx.execute(
                "INSERT OR IGNORE INTO agents (id, name, project_id, role_id, status, updated_at_ms)
                 VALUES (?1 || '-a', ?1, 'p1', ?1, 'active', 0)",
                [role],
            )?;
        }
        Ok(())
    });
    publish(&runs, "design", json!({ "delegation": { "allowed_roles": ["developer"] },
        "routing": { "on_complete": { "assigneeRole": "developer" } } }), "d1");
    runs
}

fn publish(runs: &Runs, role: &str, document: Value, version: &str) {
    sql(runs, |tx| {
        super::policy::publish(tx, role, &document, version, None, T0).unwrap();
        Ok(())
    });
}

/// A task pm asks for, in `group`, waiting for `after`.
fn ask(runs: &Runs, id: &str, assignee: &str, group: Option<(&str, Sync, bool)>, after: &[&str]) -> Result<(), A2aError> {
    runs.with_transaction(|tx| {
        let mut new = NewTask::new(Mechanism::Managed);
        new.task_id = Some(id.to_owned());
        new.requester_agent = Some("pm-a".into());
        new.requester_thread = Some("t-pm".into());
        new.assignee_agent = Some(assignee.to_owned());
        let group = group
            .map(|(name, sync, fail_fast)| groups::open(tx, "pm-a", name, Some(sync), fail_fast, T0))
            .transpose()?;
        let after: Vec<String> = after.iter().map(|id| (*id).to_owned()).collect();
        if groups::depend(tx, "pm-a", id, &after)? {
            new.hold_reason = Some("dependency".into());
        }
        if let Some(group) = &group {
            groups::add(tx, group, id)?;
        }
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        manager::create_task(tx, &mut ctx, new)?;
        Ok::<_, A2aError>(((), ctx.feed))
    })
}

fn seal(runs: &Runs, name: &str) {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        groups::seal(tx, &mut ctx, "pm-a", name)?;
        Ok::<_, A2aError>(((), ctx.feed))
    })
    .unwrap();
}

fn end(runs: &Runs, id: &str, to: TaskState) {
    for state in [TaskState::Working, to] {
        runs.with_transaction(|tx| {
            let mut ctx = Ctx::new(T0, &PolicyDecider);
            manager::apply_status(
                tx,
                &mut ctx,
                ApplyStatus { task_id: id, to: state, message: None, source: "x", event_id: None, failure_reason: None },
            )?;
            Ok::<_, A2aError>(((), ctx.feed))
        })
        .unwrap();
    }
}

fn drive(runs: &Runs) {
    while let Some(claimed) = claim(runs, T0, 60_000) {
        execute(runs, T0, &claimed, &BuiltinExecutor);
    }
}

fn next(runs: &Runs, id: &str) -> Option<String> {
    sql(runs, |tx| {
        Ok(tx.prepare("SELECT task_id FROM tasks WHERE routed_from_task_id = ?1")?
            .query_map([id], |r| r.get(0))?
            .next()
            .transpose()?)
    })
}

fn group_state(runs: &Runs, name: &str) -> String {
    sql(runs, |tx| tx.query_row("SELECT state FROM task_groups WHERE name = ?1", [name], |r| r.get(0)))
}

fn outcome(runs: &Runs, id: &str) -> Option<(TaskState, String)> {
    sql(runs, |tx| Ok(chains::outcome(tx, id)?.map(|o| (o.state, o.reason.unwrap_or_default()))))
}

/// pm's wakes as (task, purpose).
fn pm_wakes(runs: &Runs) -> Vec<(String, String)> {
    sql(runs, |tx| {
        tx.prepare(
            "SELECT task_id, purpose FROM scheduler_actions
              WHERE kind = 'Wake' AND json_extract(target_json, '$.agent') = 'pm-a' ORDER BY task_id, purpose",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
    })
}

fn escalations(runs: &Runs, id: &str) -> usize {
    actions(runs, id).iter().filter(|a| a.kind == ActionKind::Escalate.as_str()).count()
}

fn count(runs: &Runs) -> (i64, i64) {
    sql(runs, |tx| {
        tx.query_row(
            "SELECT (SELECT COUNT(*) FROM scheduler_actions), (SELECT COUNT(*) FROM task_chains)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
    })
}

/// Everything a restart does again, and once more.
fn replay(runs: &Runs) {
    super::scheduler::recover_all(runs, T0 + 1).unwrap();
    sql(runs, |tx| {
        chains::settle_failed_into(tx, T0 + 1, &mut Vec::new())?;
        Ok(())
    });
    drive(runs);
}

/// How the next stage comes not to be made.
const BROKEN: [&str; 5] = ["forbidden", "no_agent", "cycle", "budget", "retries"];

fn break_routing(runs: &Runs, how: &str) {
    match how {
        "forbidden" => publish(runs, "design", json!({ "delegation": { "allowed_roles": ["qa"] },
            "routing": { "on_complete": { "assigneeRole": "developer" } } }), "d2"),
        "no_agent" => sql(runs, |tx| tx.execute("UPDATE agents SET status = 'archived' WHERE id = 'developer-a'", []).map(drop)),
        "cycle" => publish(runs, "design", json!({ "delegation": { "allowed_roles": ["design"] },
            "routing": { "on_complete": { "assigneeRole": "design" } } }), "d2"),
        "budget" => publish(runs, "pm", json!({ "execution": { "root_budget": 0 } }), "p1"),
        _ => {}
    }
}

fn run_out_of_retries(runs: &Runs) {
    sql(runs, |tx| {
        tx.execute(
            "UPDATE scheduler_actions SET status = 'executing', attempts = max_attempts, lease_until_ms = 0,
                    claim_token = 'gone' WHERE kind = 'CreateRoutedTask'",
            [],
        )?;
        outbox::recover(tx, T0)?;
        chains::settle_failed_into(tx, T0, &mut Vec::new())
    });
}

#[test]
fn a_next_stage_that_cannot_be_made_ends_the_chain_and_resolves_its_group_once() {
    for how in BROKEN {
        let db = Db::new(&format!("p301-{how}"));
        let runs = world(&db);
        ask(&runs, "s1", "design-a", Some(("g", Sync::All, false)), &[]).unwrap();
        ask(&runs, "other", "qa-a", Some(("g", Sync::All, false)), &[]).unwrap();
        seal(&runs, "g");
        break_routing(&runs, how);
        end(&runs, "s1", TaskState::Completed);
        assert_eq!(outcome(&runs, "s1"), None, "{how}: the next stage is still to be made");
        if how == "retries" {
            run_out_of_retries(&runs);
        }
        drive(&runs);

        assert_eq!(next(&runs, "s1"), None, "{how}");
        assert_eq!(row(&runs, "s1").state, TaskState::Completed, "{how}: the stage did succeed");
        let (state, reason) = outcome(&runs, "s1").unwrap();
        assert_eq!(state, TaskState::Failed, "{how}");
        assert!(reason.starts_with("routing:"), "{how}: {reason}");
        assert_eq!(pm_wakes(&runs), [("s1".into(), "failure_notice".into())], "{how}");
        assert_eq!(escalations(&runs, "s1"), 1, "{how}");

        end(&runs, "other", TaskState::Completed);
        drive(&runs);
        assert_eq!(group_state(&runs, "g"), "satisfied", "{how}");
        assert_eq!(
            pm_wakes(&runs),
            [("other".into(), "completion_notice".into()), ("s1".into(), "failure_notice".into())],
            "{how}"
        );

        let before = count(&runs);
        drop(runs);
        let runs = db.open();
        replay(&runs);
        assert_eq!(count(&runs), before, "{how}: a restart repeats nothing");
    }
}

#[test]
fn a_group_waits_for_the_last_stage_and_fail_fast_sees_a_broken_chain() {
    let db = Db::new("p301-any");
    let runs = world(&db);
    ask(&runs, "s1", "design-a", Some(("g", Sync::Any, false)), &[]).unwrap();
    ask(&runs, "other", "qa-a", Some(("g", Sync::Any, false)), &[]).unwrap();
    seal(&runs, "g");
    end(&runs, "s1", TaskState::Completed);
    assert_eq!(group_state(&runs, "g"), "sealed", "a first stage is not a completed member");
    drive(&runs);
    let second = next(&runs, "s1").unwrap();
    assert_eq!(group_state(&runs, "g"), "sealed");
    end(&runs, &second, TaskState::Completed);
    drive(&runs);
    assert_eq!(group_state(&runs, "g"), "satisfied");
    assert_eq!(pm_wakes(&runs), [(second, "completion_notice".into())]);

    let db = Db::new("p301-failfast");
    let runs = world(&db);
    ask(&runs, "s1", "design-a", Some(("g", Sync::All, true)), &[]).unwrap();
    ask(&runs, "other", "qa-a", Some(("g", Sync::All, true)), &[]).unwrap();
    seal(&runs, "g");
    break_routing(&runs, "no_agent");
    end(&runs, "s1", TaskState::Completed);
    drive(&runs);
    assert_eq!(row(&runs, "other").state, TaskState::Canceled);
    assert_eq!(group_state(&runs, "g"), "satisfied");
}

#[test]
fn fail_fast_stops_a_chain_between_two_stages() {
    let db = Db::new("p301-between");
    let runs = world(&db);
    ask(&runs, "s1", "design-a", Some(("g", Sync::All, true)), &[]).unwrap();
    ask(&runs, "other", "qa-a", Some(("g", Sync::All, true)), &[]).unwrap();
    seal(&runs, "g");
    end(&runs, "s1", TaskState::Completed);
    end(&runs, "other", TaskState::Failed);
    drive(&runs);
    assert_eq!(next(&runs, "s1"), None, "the work was stopped before its next stage");
    assert_eq!(outcome(&runs, "s1").unwrap().0, TaskState::Canceled);
    assert_eq!(group_state(&runs, "g"), "satisfied");
}

#[test]
fn a_dependency_waits_for_the_whole_chain() {
    let db = Db::new("p302-release");
    let runs = world(&db);
    ask(&runs, "s1", "design-a", None, &[]).unwrap();
    ask(&runs, "after", "qa-a", None, &["s1"]).unwrap();
    end(&runs, "s1", TaskState::Completed);
    drive(&runs);
    let second = next(&runs, "s1").unwrap();
    assert!(row(&runs, "after").hold_reason.is_some(), "not after the first stage");
    // Asked for now, it waits too.
    ask(&runs, "late", "qa-a", None, &["s1"]).unwrap();
    assert!(row(&runs, "late").hold_reason.is_some());
    drop(runs);
    let runs = db.open();
    replay(&runs);
    assert!(row(&runs, "after").hold_reason.is_some());
    end(&runs, &second, TaskState::Completed);
    drive(&runs);
    assert_eq!(row(&runs, "after").hold_reason, None);
    assert_eq!(row(&runs, "late").hold_reason, None);
}

#[test]
fn a_chain_that_fails_or_is_cancelled_cancels_what_waits_for_it() {
    for how in ["routing", "later_stage", "cancel_stage", "cancel_between"] {
        let db = Db::new(&format!("p302-{how}"));
        let runs = world(&db);
        ask(&runs, "s1", "design-a", None, &[]).unwrap();
        ask(&runs, "after", "qa-a", None, &["s1"]).unwrap();
        if how == "routing" {
            break_routing(&runs, "no_agent");
        }
        end(&runs, "s1", TaskState::Completed);
        let cancel = |runs: &Runs| {
            runs.with_transaction(|tx| {
                let mut ctx = Ctx::new(T0, &PolicyDecider);
                manager::cancel_task(tx, &mut ctx, "s1", "pm-a")?;
                Ok::<_, A2aError>(((), ctx.feed))
            })
            .unwrap();
        };
        if how == "cancel_between" {
            cancel(&runs);
        }
        drive(&runs);
        match how {
            "later_stage" => end(&runs, &next(&runs, "s1").unwrap(), TaskState::Failed),
            "cancel_stage" => cancel(&runs),
            "cancel_between" => assert_eq!(next(&runs, "s1"), None),
            _ => {}
        }
        drive(&runs);
        assert_eq!(row(&runs, "after").state, TaskState::Canceled, "{how}");
        assert_eq!(row(&runs, "s1").state, TaskState::Completed, "{how}");
        assert_ne!(outcome(&runs, "s1").unwrap().0, TaskState::Completed, "{how}");
        assert!(matches!(ask(&runs, "late", "qa-a", None, &["s1"]), Err(A2aError::Invalid("dependency_ended"))), "{how}");
        let before = count(&runs);
        drop(runs);
        let runs = db.open();
        replay(&runs);
        assert_eq!(count(&runs), before, "{how}");
    }
}
