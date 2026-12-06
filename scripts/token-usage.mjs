#!/usr/bin/env node
/*
 * Reports where Claude Code's tokens went, from the session records it keeps
 * under ~/.claude/projects (one JSONL per session, sub agents included).
 *
 * Each API call is counted once, by message id. "Weighted" prices the four
 * kinds at their base ratio — input 1, cache write 1.25, cache read 0.1,
 * output 5 — so one number can rank sessions. It is an estimate, not a bill:
 * the 1-hour cache write costs more, and plans differ.
 *
 * Use it to compare like with like (the same kind of task, before and after a
 * change), not to read absolute cost. A role is read from the `<thread_role>`
 * block of the prompt, so a session whose prompt does not carry one is listed
 * under "(no role)".
 *
 *   node scripts/token-usage.mjs [--since YYYY-MM-DD] [--top N] [--root DIR] [--json]
 */
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { homedir } from 'node:os';
import { basename, join, relative, sep } from 'node:path';

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const at = args.indexOf(`--${name}`);
  return at >= 0 && args[at + 1] ? args[at + 1] : fallback;
};
const since = option('since', new Date(Date.now() - 7 * 86400000).toISOString().slice(0, 10));
const top = Number(option('top', '12'));
const root = option('root', join(homedir(), '.claude', 'projects'));
const asJson = args.includes('--json');

const files = [];
(function walk(dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) walk(path);
    else if (entry.name.endsWith('.jsonl')) files.push(path);
  }
})(root);

const ROLE = /<thread_role[^>]*?(?:name|note)="([^"]+)"/;
const sessions = [];

for (const file of files) {
  if (statSync(file).mtime.toISOString().slice(0, 10) < since) continue;
  const calls = new Map();
  let role = null;
  let first = '';
  let entrypoint = '';
  for (const line of readFileSync(file, 'utf8').split('\n')) {
    if (!line) continue;
    let record;
    try { record = JSON.parse(line); } catch { continue; }
    if (!entrypoint && record.entrypoint) entrypoint = record.entrypoint;
    const content = record.message?.content;
    if (record.type === 'user' && !first && typeof content === 'string') first = content;
    if (role === null && content) {
      const match = (typeof content === 'string' ? content : JSON.stringify(content)).match(ROLE);
      if (match) role = basename(match[1]).replace(/\.md$/, '');
    }
    const usage = record.message?.usage;
    const day = record.timestamp?.slice(0, 10);
    if (record.type === 'assistant' && usage && record.message.id && day >= since) {
      calls.set(record.message.id, { day, usage });
    }
  }
  if (!calls.size) continue;
  const byDay = {};
  for (const { day, usage } of calls.values()) {
    const total = (byDay[day] ??= { input: 0, cacheWrite: 0, cacheRead: 0, output: 0, calls: 0 });
    total.input += usage.input_tokens || 0;
    total.cacheWrite += usage.cache_creation_input_tokens || 0;
    total.cacheRead += usage.cache_read_input_tokens || 0;
    total.output += usage.output_tokens || 0;
    total.calls++;
  }
  sessions.push({
    project: relative(root, file).split(sep)[0],
    role, entrypoint, byDay,
    title: first.replace(/\s+/g, ' ').slice(0, 60),
  });
}

const empty = () => ({ input: 0, cacheWrite: 0, cacheRead: 0, output: 0, calls: 0 });
const add = (into, from) => { for (const key of Object.keys(into)) into[key] += from[key]; return into; };
const weighted = (t) => t.input + t.cacheWrite * 1.25 + t.cacheRead * 0.1 + t.output * 5;
const million = (n) => `${(n / 1e6).toFixed(2)}M`;

function group(keyOf) {
  const groups = {};
  for (const session of sessions) {
    for (const [day, total] of Object.entries(session.byDay)) add(groups[keyOf(session, day)] ??= empty(), total);
  }
  return groups;
}

const sections = {
  day: group((_, day) => day),
  project: group((s) => s.project),
  role: group((s) => s.role ?? '(no role)'),
  entrypoint: group((s) => s.entrypoint || '?'),
};
const sessionTotals = sessions
  .map((s) => ({ ...s, total: Object.values(s.byDay).reduce(add, empty()) }))
  .sort((a, b) => weighted(b.total) - weighted(a.total));

if (asJson) {
  console.log(JSON.stringify({ since, sections, sessions: sessionTotals.slice(0, top) }, null, 2));
  process.exit(0);
}

const line = (name, t) => `${name.slice(0, 58).padEnd(58)} calls ${String(t.calls).padStart(5)} | new ${million(t.input + t.cacheWrite).padStart(8)} cache-read ${million(t.cacheRead).padStart(9)} out ${million(t.output).padStart(7)} | weighted ${million(weighted(t))}`;
console.log(`Since ${since}, ${sessions.length} sessions\n`);
for (const [title, groups] of Object.entries(sections)) {
  console.log(`## by ${title}`);
  const entries = Object.entries(groups).sort((a, b) => (title === 'day' ? a[0].localeCompare(b[0]) : weighted(b[1]) - weighted(a[1])));
  for (const [name, t] of entries.slice(0, title === 'day' ? 60 : top)) console.log(line(name, t));
  console.log('');
}

console.log('## per role: sessions, calls, context read per call');
const perRole = {};
for (const s of sessionTotals) {
  if (!s.role) continue;
  const entry = (perRole[s.role] ??= { sessions: 0, total: empty() });
  entry.sessions++;
  add(entry.total, s.total);
}
for (const [role, { sessions: count, total: e }] of Object.entries(perRole)) {
  console.log(`${role.padEnd(20)} sessions ${String(count).padStart(3)} | avg calls ${(e.calls / count).toFixed(0).padStart(4)} | context/call ${(e.cacheRead / e.calls / 1000).toFixed(0)}k | avg weighted ${million(weighted(e) / count)}`);
}

console.log('\n## top sessions');
for (const s of sessionTotals.slice(0, top)) {
  console.log(`${million(weighted(s.total)).padStart(8)} calls ${String(s.total.calls).padStart(4)} ${(s.entrypoint || '').padEnd(14)} ${(s.role ?? '').padEnd(14)} ${s.title}`);
}
