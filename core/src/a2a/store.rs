use rusqlite::Transaction;

/// Creates the A2A tables beside Core's others. Idempotent, like every
/// `initialize` here: a build without this module ignores them, and a build
/// with it finds them where it left them.
/// The tasks the Task service made (`crate::attempts`). A row without a task is a key cancelled
/// before its create.
const ATTEMPTS: &str = "CREATE TABLE IF NOT EXISTS a2a_attempts (
    key TEXT PRIMARY KEY NOT NULL,
    task_id TEXT UNIQUE,
    request_json TEXT,
    execution_json TEXT,
    project_json TEXT,
    created_ms INTEGER NOT NULL,
    cancelled_ms INTEGER
);";

pub(crate) fn initialize(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(ATTEMPTS)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS tasks (
            task_id TEXT PRIMARY KEY NOT NULL,
            context_id TEXT NOT NULL,
            root_task_id TEXT NOT NULL,
            workflow_id TEXT,
            workflow_owner TEXT,
            requester_agent TEXT,
            requester_thread TEXT REFERENCES threads(id),
            assignee_agent TEXT,
            serving_thread TEXT REFERENCES threads(id),
            state TEXT NOT NULL CHECK (state IN (
                'TASK_STATE_SUBMITTED', 'TASK_STATE_WORKING', 'TASK_STATE_INPUT_REQUIRED',
                'TASK_STATE_AUTH_REQUIRED', 'TASK_STATE_COMPLETED', 'TASK_STATE_FAILED',
                'TASK_STATE_CANCELED', 'TASK_STATE_REJECTED')),
            state_changed_ms INTEGER NOT NULL,
            status_message_json TEXT,
            mechanism TEXT NOT NULL CHECK (mechanism IN ('shadow', 'managed', 'legacy')),
            mechanism_epoch INTEGER NOT NULL DEFAULT 0,
            mechanism_state TEXT NOT NULL DEFAULT 'stable'
                CHECK (mechanism_state IN ('stable', 'handing_off')),
            hold_reason TEXT,
            policy_ref TEXT,
            routed_from_task_id TEXT,
            routing_rule_id TEXT,
            depth INTEGER NOT NULL DEFAULT 0,
            deadline_at_ms INTEGER,
            stall_consecutive INTEGER NOT NULL DEFAULT 0,
            recovery_total INTEGER NOT NULL DEFAULT 0,
            inbox_ref TEXT,
            remote_peer TEXT,
            remote_task_id TEXT,
            failure_reason TEXT,
            created_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS tasks_by_serving_thread ON tasks (serving_thread);
        CREATE INDEX IF NOT EXISTS tasks_by_root ON tasks (root_task_id);
        CREATE INDEX IF NOT EXISTS tasks_by_context ON tasks (context_id);
        -- A thread serves tasks one after another, never two at once (review section 4).
        -- Interrupted tasks do not hold the thread: they are not executing.
        CREATE UNIQUE INDEX IF NOT EXISTS tasks_one_working_per_thread
            ON tasks (serving_thread)
            WHERE state = 'TASK_STATE_WORKING' AND serving_thread IS NOT NULL;
        -- A routing rule makes at most one task from one finished task.
        CREATE UNIQUE INDEX IF NOT EXISTS tasks_one_routed_per_rule
            ON tasks (routed_from_task_id, routing_rule_id)
            WHERE routed_from_task_id IS NOT NULL AND routing_rule_id IS NOT NULL;
        CREATE UNIQUE INDEX IF NOT EXISTS tasks_by_remote
            ON tasks (remote_peer, remote_task_id)
            WHERE remote_peer IS NOT NULL AND remote_task_id IS NOT NULL;

        -- Identity (ADR-016): event_id is ours and always present. The remote columns are
        -- information about where an event came from; none of them is an identity of the
        -- event, except a message id, which A2A makes the creator's identity of a message.
        CREATE TABLE IF NOT EXISTS task_events (
            event_id TEXT PRIMARY KEY NOT NULL,
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            seq INTEGER NOT NULL,
            kind TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            source TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            remote_peer TEXT,
            remote_message_id TEXT,
            remote_hint TEXT,
            transport_meta_json TEXT,
            UNIQUE (task_id, seq)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS task_events_by_remote_message
            ON task_events (task_id, remote_peer, remote_message_id)
            WHERE remote_peer IS NOT NULL AND remote_message_id IS NOT NULL;

        CREATE TABLE IF NOT EXISTS task_artifacts (
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            artifact_id TEXT NOT NULL,
            name TEXT,
            description TEXT,
            parts_json TEXT NOT NULL,
            metadata_json TEXT,
            created_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (task_id, artifact_id)
        );

        CREATE TABLE IF NOT EXISTS task_waits (
            wait_id TEXT PRIMARY KEY NOT NULL,
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            kind TEXT NOT NULL CHECK (kind IN
                ('message_from', 'task_state', 'inbox_answer', 'process_task', 'timer')),
            target_ref TEXT,
            condition_json TEXT NOT NULL DEFAULT '{}',
            deadline_at_ms INTEGER NOT NULL,
            on_deadline TEXT NOT NULL CHECK (on_deadline IN ('wake_assignee', 'escalate', 'fail_task')),
            status TEXT NOT NULL DEFAULT 'active'
                CHECK (status IN ('active', 'satisfied', 'expired', 'cancelled')),
            created_by TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            satisfied_event_id TEXT,
            closed_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS task_waits_active ON task_waits (status, deadline_at_ms);
        CREATE INDEX IF NOT EXISTS task_waits_by_task ON task_waits (task_id, status);

        -- The outbox (ADR-013). action_id identifies a decision; effect_key identifies the
        -- logical effect it has, so two events that ask for the same effect meet one row.
        CREATE TABLE IF NOT EXISTS scheduler_actions (
            action_id TEXT PRIMARY KEY NOT NULL,
            kind TEXT NOT NULL,
            purpose TEXT NOT NULL,
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            trigger_event_id TEXT NOT NULL,
            ordinal INTEGER NOT NULL DEFAULT 0,
            target_json TEXT NOT NULL DEFAULT '{}',
            effect_key TEXT NOT NULL,
            effect_mode TEXT NOT NULL CHECK (effect_mode IN ('once', 'coalesce')),
            validity TEXT NOT NULL CHECK (validity IN ('obsolete_on_terminal', 'survives_terminal')),
            epoch INTEGER NOT NULL,
            status TEXT NOT NULL CHECK (status IN
                ('pending', 'executing', 'done', 'failed', 'abandoned', 'unknown', 'shadow')),
            attempts INTEGER NOT NULL DEFAULT 0,
            max_attempts INTEGER NOT NULL,
            next_attempt_at_ms INTEGER NOT NULL,
            lease_until_ms INTEGER,
            claim_token TEXT,
            last_error TEXT,
            result_ref TEXT,
            merged_events_json TEXT NOT NULL DEFAULT '[]',
            abandon_reason TEXT,
            created_ms INTEGER NOT NULL,
            finished_ms INTEGER
        );
        CREATE INDEX IF NOT EXISTS scheduler_actions_due
            ON scheduler_actions (status, next_attempt_at_ms);
        CREATE INDEX IF NOT EXISTS scheduler_actions_by_task ON scheduler_actions (task_id, status);
        CREATE UNIQUE INDEX IF NOT EXISTS scheduler_actions_once
            ON scheduler_actions (effect_key) WHERE effect_mode = 'once';
        CREATE UNIQUE INDEX IF NOT EXISTS scheduler_actions_one_pending_coalesced
            ON scheduler_actions (effect_key) WHERE effect_mode = 'coalesce' AND status = 'pending';

        CREATE TABLE IF NOT EXISTS policy_snapshots (
            snapshot_id TEXT PRIMARY KEY NOT NULL,
            role_id TEXT NOT NULL REFERENCES roles(id),
            role_version INTEGER NOT NULL,
            source_hash TEXT NOT NULL,
            source_path TEXT,
            document_json TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            UNIQUE (role_id, role_version)
        );
        CREATE INDEX IF NOT EXISTS policy_snapshots_by_hash ON policy_snapshots (role_id, source_hash);
        CREATE TRIGGER IF NOT EXISTS policy_snapshots_no_update
            BEFORE UPDATE ON policy_snapshots
            BEGIN
                SELECT RAISE(ABORT, 'policy_snapshots are immutable');
            END;
        CREATE TRIGGER IF NOT EXISTS policy_snapshots_no_delete
            BEFORE DELETE ON policy_snapshots
            BEGIN
                SELECT RAISE(ABORT, 'policy_snapshots are immutable');
            END;",
    )?;
    // The role version each party of a task was bound to when it joined the task (R3-01).
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS task_policy_bindings (
            task_id TEXT NOT NULL REFERENCES tasks(task_id),
            agent_id TEXT NOT NULL,
            role_id TEXT,
            role_version INTEGER NOT NULL,
            bound_ms INTEGER NOT NULL,
            PRIMARY KEY (task_id, agent_id)
        );",
    )?;
    // Phase 3: the task a delegation was made under. Absent on tasks made before it was recorded.
    let has_parent: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'parent_task_id')",
        [],
        |r| r.get(0),
    )?;
    if !has_parent {
        tx.execute("ALTER TABLE tasks ADD COLUMN parent_task_id TEXT", [])?;
    }
    tx.execute_batch("CREATE INDEX IF NOT EXISTS tasks_by_parent ON tasks (parent_task_id);")?;
    super::human::initialize(tx)?;
    super::groups::initialize(tx)?;
    // What an agent was refused for a limit: the refusal is otherwise gone with its transaction.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS a2a_refusals (
            agent_id TEXT NOT NULL, code TEXT NOT NULL, message TEXT NOT NULL, at_ms INTEGER NOT NULL
        );",
    )?;
    super::dispatch::initialize(tx)?;
    super::escalation::initialize(tx)
}
