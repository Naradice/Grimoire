//! Phase 3, M0: where a delegation stands is Core's to say (docs/a2a/16).

use super::authz::Caller;
use super::endpoint::{AgentEndpoint, LocalEndpoint, SendRequest};
use super::manager::{A2aError, Mechanism, Remote, TaskRow};
use super::model::TaskState;
use super::policy;
use super::tests::{Db, T0, message, new_task, row, sql, status};
use crate::runs::Runs;
use serde_json::json;

const AGENTS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

/// Six agents, each with a role of its own that may delegate to every role.
fn everyone(runs: &Runs) {
    sql(runs, |tx| {
        tx.execute("INSERT INTO projects (id, name, updated_at_ms) VALUES ('p1', 'P', 0)", [])?;
        for name in AGENTS {
            tx.execute("INSERT INTO roles (id, name, version, updated_at_ms) VALUES (?1, ?1, 1, 0)", [format!("r{name}")])?;
            tx.execute(
                "INSERT INTO agents (id, name, project_id, role_id, status, updated_at_ms) VALUES (?1, ?1, 'p1', ?2, 'active', 0)",
                [name.to_owned(), format!("r{name}")],
            )?;
        }
        Ok(())
    });
    let roles: Vec<String> = AGENTS.iter().map(|name| format!("r{name}")).collect();
    for role in &roles {
        let document = json!({ "delegation": { "allowed_roles": roles } });
        sql(runs, |tx| Ok(policy::publish(tx, role, &document, &format!("h-{role}"), None, T0).map(drop)))
            .unwrap();
    }
}

fn delegate(runs: &Runs, from: &str, to: &str, parent: Option<&str>) -> Result<TaskRow, A2aError> {
    let mut new = new_task(Mechanism::Managed, None);
    new.requester_agent = Some(from.into());
    new.assignee_agent = Some(to.into());
    let request = SendRequest {
        task_id: None,
        parent_task_id: parent.map(str::to_owned),
        new_task: Some(new),
        message: message(&format!("{from}-{to}-{}", parent.unwrap_or_default()), "instruction"),
        remote: Remote::default(),
    };
    let made = LocalEndpoint::new(runs).send_message(&Caller::agent(from), request)?;
    Ok(row(runs, &made.id))
}

fn refused(result: Result<TaskRow, A2aError>) -> &'static str {
    match result {
        Err(A2aError::Invalid(why)) => why,
        Err(other) => panic!("refused otherwise: {other:?}"),
        Ok(task) => panic!("allowed at depth {}", task.depth),
    }
}

#[test]
fn a_chain_is_bounded_without_the_agent_naming_its_task_and_stays_bounded_after_a_restart() {
    let db = Db::new("lineage-depth");
    let (root, leaf) = {
        let runs = db.open();
        everyone(&runs);
        let root = delegate(&runs, "a", "b", None).unwrap();
        let second = delegate(&runs, "b", "c", None).unwrap();
        let leaf = delegate(&runs, "c", "d", None).unwrap();
        assert_eq!((root.depth, second.depth, leaf.depth), (0, 1, 2));
        assert_eq!(leaf.root_task_id, root.task_id);
        assert_eq!(leaf.parent_task_id.as_deref(), Some(second.task_id.as_str()));
        (root, leaf)
    };
    let runs = db.open();
    let kept = row(&runs, &leaf.task_id);
    assert_eq!((kept.depth, &kept.root_task_id), (2, &root.task_id));
    assert_eq!(refused(delegate(&runs, "d", "e", None)), "delegation_depth");
    // Naming somebody else's task, to stand higher, is refused as before.
    assert!(matches!(delegate(&runs, "d", "e", Some(&root.task_id)), Err(A2aError::Denied)));
}

#[test]
fn a_delegation_that_goes_back_up_its_own_tree_is_refused_and_talking_back_is_not() {
    let db = Db::new("lineage-cycle");
    let runs = db.open();
    everyone(&runs);
    let root = delegate(&runs, "a", "b", None).unwrap();
    assert_eq!(refused(delegate(&runs, "b", "a", None)), "delegation_cycle");
    assert_eq!(refused(delegate(&runs, "b", "b", None)), "delegation_cycle");
    delegate(&runs, "b", "c", None).unwrap();
    assert_eq!(refused(delegate(&runs, "c", "a", None)), "delegation_cycle");
    assert_eq!(refused(delegate(&runs, "c", "b", None)), "delegation_cycle");
    // Messages go both ways between the two parties of a task.
    let endpoint = LocalEndpoint::new(&runs);
    for (from, id) in [("b", "up"), ("a", "down")] {
        endpoint
            .send_message(&Caller::agent(from), SendRequest {
                task_id: Some(root.task_id.clone()),
                parent_task_id: None,
                new_task: None,
                message: message(id, "question"),
                remote: Remote::default(),
            })
            .unwrap();
    }
}

#[test]
fn a_caller_with_several_tasks_and_no_run_of_one_of_them_is_refused_not_made_a_root() {
    let db = Db::new("lineage-ambiguous");
    let runs = db.open();
    everyone(&runs);
    let first = delegate(&runs, "a", "c", None).unwrap();
    let second = delegate(&runs, "b", "c", None).unwrap();
    assert_eq!(refused(delegate(&runs, "c", "d", None)), "ambiguous_task");
    assert_eq!(refused(delegate(&runs, "c", "d", Some(&second.task_id))), "ambiguous_task");
    // Once only one is left open, it is that one, whatever is named.
    status(&runs, T0, &second.task_id, TaskState::Canceled);
    let child = delegate(&runs, "c", "d", None).unwrap();
    assert_eq!(child.parent_task_id.as_deref(), Some(first.task_id.as_str()));
    // A caller working on nothing starts a tree of its own.
    let own = delegate(&runs, "e", "f", None).unwrap();
    assert_eq!((own.depth, own.parent_task_id, &own.root_task_id), (0, None, &own.task_id));
}
