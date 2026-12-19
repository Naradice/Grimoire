//! Phase 3, M2 and M3: groups, dependencies and synchronization, with an injected clock.

use super::decider::PolicyDecider;
use super::groups::{self, Sync};
use super::manager::{self, A2aError, ApplyStatus, Ctx, Mechanism, NewTask};
use super::model::TaskState;
use super::outbox::ActionKind;
use super::executors::BuiltinExecutor;
use super::tests::{Db, T0, actions, claim, execute, row, sql, thread};
use crate::runs::Runs;

/// A working task `pm` asked `dev` for, in `group`, waiting for `after`.
fn make(runs: &Runs, group: Option<(&str, Option<Sync>, bool)>, after: &[&str]) -> Result<String, A2aError> {
    thread(runs, "t-pm");
    runs.with_transaction(|tx| {
        let id = format!("t{}", tx.query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))?);
        let mut new = NewTask::new(Mechanism::Managed);
        new.task_id = Some(id.clone());
        new.requester_agent = Some("pm".into());
        new.requester_thread = Some("t-pm".into());
        new.assignee_agent = Some("dev".into());
        let group = group.map(|(name, sync, fail_fast)| groups::open(tx, "pm", name, sync, fail_fast, T0)).transpose()?;
        let after: Vec<String> = after.iter().map(|id| (*id).to_owned()).collect();
        if groups::depend(tx, "pm", &id, &after)? {
            new.hold_reason = Some("dependency".into());
        }
        if let Some(group) = &group {
            groups::add(tx, group, &id)?;
        }
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        manager::create_task(tx, &mut ctx, new)?;
        Ok::<_, A2aError>((id, ctx.feed))
    })
}

fn seal(runs: &Runs, name: &str) {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        groups::seal(tx, &mut ctx, "pm", name)?;
        Ok::<_, A2aError>(((), ctx.feed))
    })
    .unwrap();
}

/// A report decided by the real policy, as Core does it.
fn status(runs: &Runs, id: &str, to: TaskState) {
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        manager::apply_status(
            tx,
            &mut ctx,
            ApplyStatus { task_id: id, to, message: None, source: "dev", event_id: None, failure_reason: None },
        )?;
        Ok::<_, A2aError>(((), ctx.feed))
    })
    .unwrap();
}

fn end(runs: &Runs, id: &str, state: TaskState) {
    status(runs, id, TaskState::Working);
    status(runs, id, state);
}

/// Wakes recorded for `pm`, as (task, purpose).
fn pm_wakes(runs: &Runs) -> Vec<(String, String)> {
    sql(runs, |tx| {
        tx.prepare(
            "SELECT task_id, purpose FROM scheduler_actions
              WHERE kind = 'Wake' AND json_extract(target_json, '$.agent') = 'pm' ORDER BY rowid",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
    })
}

fn drive(runs: &Runs) {
    while let Some(claimed) = claim(runs, T0, 60_000) {
        execute(runs, T0, &claimed, &BuiltinExecutor);
    }
}

fn state(runs: &Runs, id: &str) -> TaskState {
    row(runs, id).state
}

fn all(name: &str) -> Option<(&str, Option<Sync>, bool)> {
    Some((name, Some(Sync::All), false))
}

fn completions(runs: &Runs) -> usize {
    pm_wakes(runs).iter().filter(|(_, purpose)| purpose == "completion_notice").count()
}

#[test]
fn all_wakes_the_requester_once_when_the_last_member_ends_and_never_before_the_group_is_sealed() {
    let db = Db::new("g-all");
    let runs = db.open();
    let a = make(&runs, all("g"), &[]).unwrap();
    let b = make(&runs, all("g"), &[]).unwrap();
    end(&runs, &a, TaskState::Completed);
    end(&runs, &b, TaskState::Completed);
    assert!(pm_wakes(&runs).is_empty(), "an open group is not judged");
    let c = make(&runs, all("g"), &[]).unwrap();
    seal(&runs, "g");
    assert!(pm_wakes(&runs).is_empty());
    assert!(matches!(make(&runs, all("g"), &[]), Err(A2aError::Invalid("group_sealed"))));
    // Membership and the group's state are on disk.
    let runs = db.open();
    end(&runs, &c, TaskState::Completed);
    seal(&runs, "g");
    assert_eq!(completions(&runs), 1);
    assert_eq!(pm_wakes(&runs).len(), 1);
}

#[test]
fn a_group_nobody_seals_is_sealed_after_its_deadline() {
    let db = Db::new("g-deadline");
    let runs = db.open();
    let a = make(&runs, all("g"), &[]).unwrap();
    end(&runs, &a, TaskState::Completed);
    groups::tick(&runs, T0 + groups::OPEN_MS - 1).unwrap();
    assert!(pm_wakes(&runs).is_empty());
    let runs = db.open();
    groups::tick(&runs, T0 + groups::OPEN_MS).unwrap();
    groups::tick(&runs, T0 + groups::OPEN_MS + 1).unwrap();
    assert_eq!(completions(&runs), 1);
}

#[test]
fn any_wakes_at_the_first_completion_and_leaves_the_others_running() {
    let db = Db::new("g-any");
    let runs = db.open();
    let any = Some(("g", Some(Sync::Any), false));
    let a = make(&runs, any, &[]).unwrap();
    let b = make(&runs, any, &[]).unwrap();
    seal(&runs, "g");
    end(&runs, &a, TaskState::Completed);
    assert_eq!(completions(&runs), 1);
    assert_eq!(state(&runs, &b), TaskState::Submitted);
    end(&runs, &b, TaskState::Completed);
    assert_eq!(pm_wakes(&runs).len(), 1);
}

#[test]
fn manual_wakes_nobody_for_a_completion() {
    let db = Db::new("g-manual");
    let runs = db.open();
    let manual = Some(("g", Some(Sync::Manual), false));
    let a = make(&runs, manual, &[]).unwrap();
    seal(&runs, "g");
    end(&runs, &a, TaskState::Completed);
    assert!(pm_wakes(&runs).is_empty());
}

#[test]
fn a_failure_or_a_need_for_input_is_told_at_once_whatever_the_group_waits_for() {
    for sync in [Sync::All, Sync::Any, Sync::Manual] {
        let db = Db::new(&format!("g-priority-{}", sync.as_str()));
        let runs = db.open();
        let group = Some(("g", Some(sync), false));
        let failing = make(&runs, group, &[]).unwrap();
        let asking = make(&runs, group, &[]).unwrap();
        let authorizing = make(&runs, group, &[]).unwrap();
        seal(&runs, "g");
        end(&runs, &failing, TaskState::Failed);
        end(&runs, &asking, TaskState::InputRequired);
        end(&runs, &authorizing, TaskState::AuthRequired);
        let told: Vec<String> = pm_wakes(&runs).into_iter().map(|(task, _)| task).collect();
        assert_eq!(told, [failing, asking], "{sync:?}");
        // Authorization is a person's to give: it goes to them, not to the requester.
        let escalated = actions(&runs, &authorizing).iter().filter(|a| a.kind == ActionKind::Escalate.as_str()).count();
        assert_eq!(escalated, 1, "{sync:?}");
    }
}

#[test]
fn a_failed_member_cancels_the_rest_only_where_the_group_asks_for_that() {
    let db = Db::new("g-fail-fast");
    let runs = db.open();
    let strict = Some(("g", Some(Sync::All), true));
    let a = make(&runs, strict, &[]).unwrap();
    let b = make(&runs, strict, &[]).unwrap();
    let c = make(&runs, strict, &[]).unwrap();
    seal(&runs, "g");
    end(&runs, &c, TaskState::Completed);
    end(&runs, &a, TaskState::Failed);
    assert_eq!(state(&runs, &b), TaskState::Canceled);
    assert_eq!(state(&runs, &c), TaskState::Completed);
    let told: Vec<String> = pm_wakes(&runs).into_iter().map(|(_, purpose)| purpose).collect();
    // The failure, and the group with what did complete. Nothing for the member it cancelled.
    assert_eq!(told, ["failure_notice", "completion_notice"]);
    assert!(pm_wakes(&runs).iter().all(|(task, _)| *task != b));
}

#[test]
fn a_dependent_is_held_until_everything_it_waits_for_completed_and_is_released_once() {
    let db = Db::new("g-depend");
    let runs = db.open();
    let a = make(&runs, None, &[]).unwrap();
    let b = make(&runs, None, &[]).unwrap();
    let c = make(&runs, None, &[&a, &b]).unwrap();
    assert_eq!(row(&runs, &c).hold_reason.as_deref(), Some("dependency"));
    end(&runs, &a, TaskState::Completed);
    drive(&runs);
    assert!(row(&runs, &c).hold_reason.is_some());
    let runs = db.open();
    end(&runs, &b, TaskState::Completed);
    drive(&runs);
    drive(&runs);
    assert_eq!(row(&runs, &c).hold_reason, None);
    let released = sql(&runs, |tx| {
        tx.query_row("SELECT COUNT(*) FROM task_events WHERE task_id = ?1 AND kind = 'released'", [&c], |r| r.get::<_, i64>(0))
    });
    assert_eq!(released, 1);
    // Already completed: nothing to wait for.
    let d = make(&runs, None, &[&a]).unwrap();
    assert_eq!(row(&runs, &d).hold_reason, None);
}

#[test]
fn a_failed_dependency_cancels_what_depends_on_it_down_the_chain_once() {
    let db = Db::new("g-depend-failed");
    let runs = db.open();
    let a = make(&runs, None, &[]).unwrap();
    let b = make(&runs, all("g"), &[&a]).unwrap();
    let c = make(&runs, all("g"), &[&b]).unwrap();
    seal(&runs, "g");
    end(&runs, &a, TaskState::Failed);
    for id in [&b, &c] {
        assert_eq!(state(&runs, id), TaskState::Canceled);
    }
    // One wake, for the failure; what went with it is listed there.
    assert_eq!(pm_wakes(&runs), [(a.clone(), "failure_notice".to_owned())]);
    drive(&runs);
    assert_eq!(pm_wakes(&runs).len(), 1);
    assert!(matches!(make(&runs, None, &[&a]), Err(A2aError::Invalid("dependency_ended"))));
}

fn publish(runs: &Runs, role: &str, agent: &str, document: serde_json::Value) {
    sql(runs, |tx| {
        tx.execute("INSERT OR IGNORE INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        tx.execute("INSERT OR IGNORE INTO roles (id, name, version, updated_at_ms) VALUES (?1, ?1, 1, 0)", [role])?;
        tx.execute(
            "INSERT OR IGNORE INTO agents (id, name, project_id, role_id, status, updated_at_ms)
             VALUES (?1, ?1, 'p1', ?2, 'active', 0)",
            [agent, role],
        )?;
        super::policy::publish(tx, role, &document, "h", None, T0).unwrap();
        Ok(())
    });
}

#[test]
fn completions_close_together_wake_the_requester_once_after_the_debounce() {
    let db = Db::new("g-debounce");
    let runs = db.open();
    publish(&runs, "lead", "pm", serde_json::json!({ "wake": { "debounce_ms": 5_000 } }));
    let a = make(&runs, None, &[]).unwrap();
    let b = make(&runs, None, &[]).unwrap();
    end(&runs, &a, TaskState::Completed);
    end(&runs, &b, TaskState::Completed);
    assert_eq!(pm_wakes(&runs).len(), 1);
    // Not before the window closes, also across a restart.
    let runs = db.open();
    assert!(claim(&runs, T0 + 4_999, 60_000).is_none());
    assert!(claim(&runs, T0 + 5_000, 60_000).is_some());
}

#[test]
fn a_roles_synchronization_applies_to_the_groups_it_makes_and_manual_also_outside_them() {
    let db = Db::new("g-role");
    let runs = db.open();
    publish(&runs, "lead", "pm", serde_json::json!({ "synchronization": { "default": "manual" } }));
    let grouped = make(&runs, Some(("g", None, false)), &[]).unwrap();
    let alone = make(&runs, None, &[]).unwrap();
    seal(&runs, "g");
    end(&runs, &grouped, TaskState::Completed);
    end(&runs, &alone, TaskState::Completed);
    assert!(pm_wakes(&runs).is_empty());
}
