// What Core kept for the tasks and runs since a time, from the evaluation's own database.
//   node tasks.cjs <ISO start time>
const fs = require('node:fs');
const path = require('node:path');
const { DatabaseSync } = require('node:sqlite');
const { HOME } = require('./paths.cjs');

const since = Date.parse(process.argv[2] ?? '') || 0;
const file = path.join(HOME, 'local', 'Grimoire-ops', 'db', 'core.sqlite3');
if (!fs.existsSync(file)) throw new Error(`No evaluation database at ${file}`);
const db = new DatabaseSync(file, { readOnly: true });
const count = (sql, ...values) => db.prepare(sql).get(...values).n;
const event = 'SELECT COUNT(*) n FROM task_events WHERE task_id = ? AND ';
const tasks = db.prepare('SELECT task_id id, state, serving_thread thread FROM tasks WHERE created_ms >= ? ORDER BY created_ms')
  .all(since).map(task => ({
    ...task,
    progress: count(`${event} kind = 'status_update' AND json_extract(payload_json, '$.from') = 'TASK_STATE_WORKING' AND json_extract(payload_json, '$.to') = 'TASK_STATE_WORKING'`, task.id),
    resumedByAnswer: count(`${event} event_id LIKE 'answered:%'`, task.id),
    // Refused to the agent, apart from Core's own end-of-turn attempts.
    refusedToAgent: count(`${event} kind = 'rejected_transition' AND source != 'scheduler'`, task.id),
    refusedToCore: count(`${event} kind = 'rejected_transition' AND source = 'scheduler'`, task.id),
  }));
const runs = db.prepare(`SELECT r.thread_id thread, COUNT(*) runs, SUM(r.status = 'completed') completed
  FROM runs r JOIN run_snapshots s ON s.run_id = r.id WHERE s.created_at_ms >= ? GROUP BY r.thread_id`).all(since);
process.stdout.write(`${JSON.stringify({ tasks, runs }, null, 1)}\n`);
