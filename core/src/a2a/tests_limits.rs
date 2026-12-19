//! Phase 3, M4 and M5: routing to the next stage, and what bounds creating and retrying.

use super::decider::PolicyDecider;
use super::executors::BuiltinExecutor;
use super::manager::{self, A2aError, ApplyStatus, Ctx, Mechanism, NewTask};
use super::model::TaskState;
use super::outbox::ActionKind;
use super::tests::{Db, T0, actions, claim, execute, row, sql, thread};
use super::waits;
use crate::a2a_spawn;
use crate::runs::Runs;
use serde_json::{Value, json};

/// Roles pm, design, developer, qa with one agent each (named after the role, `-a`).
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
    runs
}

fn publish(runs: &Runs, role: &str, document: Value, version: &str) {
    sql(runs, |tx| {
        super::policy::publish(tx, role, &document, version, None, T0).unwrap();
        Ok(())
    });
}

fn create(runs: &Runs, id: &str, requester: &str, assignee: &str, parent: Option<&str>) -> Result<(), A2aError> {
    runs.with_transaction(|tx| {
        let mut new = NewTask::new(Mechanism::Managed);
        new.task_id = Some(id.to_owned());
        new.requester_agent = Some(requester.to_owned());
        new.requester_thread = Some("t-pm".into());
        new.assignee_agent = Some(assignee.to_owned());
        if let Some(parent) = parent {
            let parent = manager::read_task(tx, parent)?;
            new.root_task_id = Some(parent.root_task_id);
            new.parent_task_id = Some(parent.task_id);
        }
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        manager::create_task(tx, &mut ctx, new)?;
        Ok::<_, A2aError>(((), ctx.feed))
    })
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

fn routed_from(runs: &Runs, source: &str) -> Vec<String> {
    sql(runs, |tx| {
        tx.prepare("SELECT task_id FROM tasks WHERE routed_from_task_id = ?1")?.query_map([source], |r| r.get(0))?.collect()
    })
}

fn pm_wakes(runs: &Runs) -> Vec<String> {
    sql(runs, |tx| {
        tx.prepare(
            "SELECT task_id FROM scheduler_actions WHERE kind = 'Wake' AND json_extract(target_json, '$.agent') = 'pm-a'",
        )?
        .query_map([], |r| r.get(0))?
        .collect()
    })
}

fn escalations(runs: &Runs, id: &str) -> usize {
    actions(runs, id).iter().filter(|a| a.kind == ActionKind::Escalate.as_str()).count()
}

fn waterfall(db: &Db) -> Runs {
    let runs = world(db);
    publish(&runs, "design", json!({ "delegation": { "allowed_roles": ["developer"] },
        "routing": { "on_complete": { "assigneeRole": "developer", "instruction": "Build it." } } }), "d1");
    publish(&runs, "developer", json!({ "delegation": { "allowed_roles": ["qa", "design"] },
        "routing": { "on_complete": { "assigneeAgent": "qa-a" } } }), "v1");
    create(&runs, "s1", "pm-a", "design-a", None).unwrap();
    runs
}

#[test]
fn a_chain_of_stages_wakes_the_owner_once_at_its_end_and_each_stage_is_made_once() {
    let db = Db::new("m4-chain");
    let runs = waterfall(&db);
    end(&runs, "s1", TaskState::Completed);
    drive(&runs);
    let second = routed_from(&runs, "s1");
    assert_eq!(second.len(), 1);
    assert!(pm_wakes(&runs).is_empty(), "the work is not finished");
    let runs = db.open();
    end(&runs, &second[0], TaskState::Completed);
    drive(&runs);
    drive(&runs);
    let third = routed_from(&runs, &second[0]);
    assert_eq!(third.len(), 1);
    end(&runs, &third[0], TaskState::Completed);
    drive(&runs);
    assert_eq!(pm_wakes(&runs), [third[0].clone()]);

    let last = row(&runs, &third[0]);
    assert_eq!(last.assignee_agent.as_deref(), Some("qa-a"));
    assert_eq!(last.requester_agent.as_deref(), Some("pm-a"));
    assert_eq!(last.workflow_owner.as_deref(), Some("pm-a"));
    assert_eq!((last.root_task_id.as_str(), last.depth), ("s1", 0), "a chain is not a deeper delegation");
    let brief: String = sql(&runs, |tx| {
        tx.query_row(
            "SELECT json_extract(payload_json, '$.message') FROM task_events
              WHERE task_id = ?1 AND json_extract(payload_json, '$.message') IS NOT NULL ORDER BY rowid LIMIT 1",
            [&third[0]],
            |r| r.get(0),
        )
    });
    assert!(brief.contains("Build it."), "the earlier brief travels with the work: {brief}");
}

#[test]
fn a_failed_stage_reaches_the_owner_and_routes_nowhere() {
    let db = Db::new("m4-failed");
    let runs = waterfall(&db);
    end(&runs, "s1", TaskState::Completed);
    drive(&runs);
    let second = routed_from(&runs, "s1").remove(0);
    end(&runs, &second, TaskState::Failed);
    drive(&runs);
    assert!(routed_from(&runs, &second).is_empty());
    assert_eq!(pm_wakes(&runs), [second]);
}

#[test]
fn a_rule_that_would_go_round_or_reach_a_forbidden_role_escalates_and_makes_nothing() {
    for (name, target) in [("cycle", "design"), ("forbidden", "pm")] {
        let db = Db::new(&format!("m4-{name}"));
        let runs = waterfall(&db);
        publish(&runs, "developer", json!({ "delegation": { "allowed_roles": ["design"] },
            "routing": { "on_complete": { "assigneeRole": target } } }), "v2");
        end(&runs, "s1", TaskState::Completed);
        drive(&runs);
        let second = routed_from(&runs, "s1").remove(0);
        end(&runs, &second, TaskState::Completed);
        drive(&runs);
        assert!(routed_from(&runs, &second).is_empty(), "{name}");
        assert_eq!(escalations(&runs, &second), 1, "{name}");
    }
}

#[test]
fn a_named_agent_is_told_only_where_the_policy_lets_it_be() {
    for (name, communication, told) in [("allowed", json!({ "allowed_targets": ["qa"] }), 1), ("refused", json!({}), 0)] {
        let db = Db::new(&format!("m4-notify-{name}"));
        let runs = world(&db);
        publish(&runs, "pm", json!({ "notification": { "completed": "notify:agent:qa-a" } }), "p1");
        publish(&runs, "developer", json!({ "communication": communication }), "v1");
        create(&runs, "s1", "pm-a", "developer-a", None).unwrap();
        end(&runs, "s1", TaskState::Completed);
        drive(&runs);
        let sent: i64 = sql(&runs, |tx| {
            tx.query_row("SELECT COUNT(*) FROM wake_dispatches WHERE agent_id = 'qa-a'", [], |r| r.get(0))
        });
        assert_eq!(sent, told, "{name}");
        assert_eq!(escalations(&runs, "s1"), usize::from(told == 0), "{name}");
    }
}

#[test]
fn a_tree_is_bounded_by_its_tasks_and_recoveries_together_and_a_later_stage_does_not_start_over() {
    let db = Db::new("m5-root");
    let runs = world(&db);
    publish(&runs, "pm", json!({ "execution": { "root_budget": 2 } }), "p1");
    create(&runs, "r", "pm-a", "developer-a", None).unwrap();
    create(&runs, "c1", "developer-a", "qa-a", Some("r")).unwrap();
    create(&runs, "c2", "developer-a", "qa-a", Some("c1")).unwrap();
    assert!(matches!(create(&runs, "c3", "developer-a", "qa-a", Some("r")), Err(A2aError::Invalid("root_budget"))));
    // A new tree is its own.
    create(&runs, "other", "pm-a", "developer-a", None).unwrap();
}

#[test]
fn open_tasks_are_limited_and_a_tightened_limit_applies_to_the_next_one() {
    let db = Db::new("m5-parallel");
    let runs = world(&db);
    publish(&runs, "pm", json!({ "delegation": { "allowed_roles": ["developer"] }, "execution": { "max_parallel_tasks": 2 } }), "p1");
    let admitted = |runs: &Runs| sql(runs, |tx| a2a_spawn::admit_in(tx, "pm-a", "developer", false)).is_ok();
    create(&runs, "a", "pm-a", "developer-a", None).unwrap();
    assert!(admitted(&runs));
    publish(&runs, "pm", json!({ "delegation": { "allowed_roles": ["developer"] }, "execution": { "max_parallel_tasks": 1 } }), "p2");
    assert!(!admitted(&runs));
    end(&runs, "a", TaskState::Completed);
    assert!(admitted(&runs));
}

#[test]
fn a_task_past_its_deadline_fails_also_when_the_limit_came_after_it() {
    let db = Db::new("m5-deadline");
    let runs = world(&db);
    create(&runs, "old", "pm-a", "developer-a", None).unwrap();
    publish(&runs, "pm", json!({ "execution": { "task_deadline_ms": 1_000 } }), "p1");
    create(&runs, "new", "pm-a", "developer-a", None).unwrap();
    let tick = |runs: &Runs, now: i64| {
        runs.with_transaction(|tx| {
            let mut ctx = Ctx::new(now, &PolicyDecider);
            manager::enforce_deadlines(tx, &mut ctx)?;
            Ok::<_, A2aError>(((), ctx.feed))
        })
        .unwrap();
    };
    tick(&runs, T0 + 999);
    assert_eq!(row(&runs, "new").state, TaskState::Submitted);
    let runs = db.open();
    tick(&runs, T0 + 1_000);
    tick(&runs, T0 + 2_000);
    for id in ["old", "new"] {
        assert_eq!(row(&runs, id).state, TaskState::Failed, "{id}");
        assert_eq!(escalations(&runs, id), 1, "{id}");
    }
}

#[test]
fn a_role_lowers_how_often_a_start_is_tried_and_how_long_a_wait_may_be() {
    let db = Db::new("m5-retries");
    let runs = world(&db);
    publish(&runs, "developer", json!({ "execution": { "max_retries": 1, "max_wait_ms": 1_000 } }), "v1");
    create(&runs, "a", "pm-a", "developer-a", None).unwrap();
    drive(&runs);
    let attempts: i64 = sql(&runs, |tx| tx.query_row("SELECT max_attempts FROM wake_dispatches", [], |r| r.get(0)));
    assert_eq!(attempts, 2);
    end(&runs, "a", TaskState::InputRequired);
    let wait = |deadline: i64| {
        runs.with_transaction(|tx| {
            let mut ctx = Ctx::new(T0, &PolicyDecider);
            let request = waits::RegisterWait {
                task_id: "a".into(),
                kind: waits::WaitKind::Timer,
                target_ref: None,
                condition: json!({}),
                deadline_at_ms: deadline,
                on_deadline: waits::OnDeadline::WakeAssignee,
                created_by: "developer-a".into(),
            };
            let id = waits::register(tx, &mut ctx, request, waits::WaitCaps::default())?;
            Ok::<_, A2aError>((id, ctx.feed))
        })
    };
    assert!(wait(T0 + 1_001).is_err());
    assert!(wait(T0 + 1_000).is_ok());
}

fn set_ceiling(runs: &Runs, n: i64) {
    runs.keep_setting(super::resolver::ROOT_BUDGET_SETTING, &n.to_string()).unwrap();
}

/// How many more tasks the tree below `r` takes.
fn fill(runs: &Runs, prefix: &str) -> usize {
    (0..100).take_while(|n| create(runs, &format!("{prefix}{n}"), "developer-a", "qa-a", Some("r")).is_ok()).count()
}

#[test]
fn the_ceiling_is_the_operators_and_a_role_only_lowers_it() {
    let db = Db::new("p303-ceiling");
    let runs = world(&db);
    // A role asking for more than the ceiling gets the ceiling.
    publish(&runs, "pm", json!({ "execution": { "root_budget": 1000 } }), "p1");
    create(&runs, "r", "pm-a", "developer-a", None).unwrap();
    assert_eq!(fill(&runs, "a"), 20, "the default");
    set_ceiling(&runs, 30);
    assert_eq!(fill(&runs, "b"), 10, "raised by the operator, counting what is there");
    publish(&runs, "pm", json!({ "execution": { "root_budget": 3 } }), "p2");
    set_ceiling(&runs, 40);
    assert_eq!(fill(&runs, "c"), 0, "the role is lower");
    let runs = db.open();
    publish(&runs, "pm", json!({}), "p3");
    assert_eq!(fill(&runs, "d"), 10, "the setting survives a restart");
    // Out of range is held in range, however it got there.
    set_ceiling(&runs, 1_000_000);
    let read = runs
        .with_transaction(|tx| Ok::<_, rusqlite::Error>((super::resolver::root_budget_ceiling(tx)?, Vec::new())))
        .unwrap();
    assert_eq!(read, super::resolver::MAX_ROOT_BUDGET);
}

#[test]
fn creating_at_once_never_passes_the_ceiling() {
    let db = Db::new("p303-concurrent");
    let runs = world(&db);
    set_ceiling(&runs, 25);
    create(&runs, "r", "pm-a", "developer-a", None).unwrap();
    let made: usize = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|worker| {
                let db = &db;
                scope.spawn(move || fill(&db.open(), &format!("w{worker}-")))
            })
            .collect();
        workers.into_iter().map(|w| w.join().unwrap()).sum()
    });
    assert_eq!(made, 25);
}

#[test]
fn recovery_spends_from_the_same_tree_and_holds_a_roles_lower_limits() {
    let db = Db::new("p303-recovery");
    let runs = world(&db);
    set_ceiling(&runs, 3);
    create(&runs, "r", "pm-a", "developer-a", None).unwrap();
    create(&runs, "c", "developer-a", "qa-a", Some("r")).unwrap();
    let stall = |runs: &Runs, id: &str| {
        runs.with_transaction(|tx| {
            let mut ctx = Ctx::new(T0, &PolicyDecider);
            let done = manager::turn_ended(tx, &mut ctx, id, &manager::RecoveryLimits::default())?;
            Ok::<_, A2aError>((done, ctx.feed))
        })
        .unwrap()
    };
    let working = |runs: &Runs, id: &str| {
        runs.with_transaction(|tx| {
            let mut ctx = Ctx::new(T0, &PolicyDecider);
            manager::apply_status(tx, &mut ctx, ApplyStatus {
                task_id: id, to: TaskState::Working, message: None, source: "x", event_id: None, failure_reason: None,
            })?;
            Ok::<_, A2aError>(((), ctx.feed))
        })
        .unwrap();
    };
    working(&runs, "c");
    working(&runs, "r");
    // One task below the root and two recoveries are the whole of three.
    assert_eq!(stall(&runs, "c"), manager::Recovery::Resumed);
    assert_eq!(stall(&runs, "r"), manager::Recovery::Resumed);
    assert_eq!(stall(&runs, "c"), manager::Recovery::Failed("root_budget"));
    assert!(matches!(create(&runs, "d", "developer-a", "qa-a", Some("r")), Err(A2aError::Invalid("root_budget"))));

    let db = Db::new("p303-role");
    let runs = world(&db);
    publish(&runs, "developer", json!({ "execution": { "max_stall_resumes": 0 } }), "v1");
    create(&runs, "r", "pm-a", "developer-a", None).unwrap();
    working(&runs, "r");
    assert_eq!(stall(&runs, "r"), manager::Recovery::Failed("stalled"));
}

#[test]
fn a_task_waiting_for_authorization_has_its_deadline_and_can_be_cancelled() {
    let db = Db::new("p3-auth-end");
    let runs = world(&db);
    publish(&runs, "developer", json!({ "execution": { "task_deadline_ms": 5_000 } }), "v1");
    create(&runs, "a", "pm-a", "developer-a", None).unwrap();
    create(&runs, "b", "pm-a", "developer-a", None).unwrap();
    end(&runs, "a", TaskState::AuthRequired);
    end(&runs, "b", TaskState::AuthRequired);
    runs.with_transaction(|tx| {
        let mut ctx = Ctx::new(T0, &PolicyDecider);
        manager::cancel_task(tx, &mut ctx, "b", "person")?;
        let mut ctx_late = Ctx::new(T0 + 6_000, &PolicyDecider);
        manager::enforce_deadlines(tx, &mut ctx_late)?;
        ctx.feed.append(&mut ctx_late.feed);
        Ok::<_, A2aError>(((), ctx.feed))
    })
    .unwrap();
    assert_eq!(row(&runs, "a").state, TaskState::Failed);
    assert_eq!(row(&runs, "b").state, TaskState::Canceled);
}
