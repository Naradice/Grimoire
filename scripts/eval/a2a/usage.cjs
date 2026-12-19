// What the provider reported for each Claude session of the evaluation, from the isolated session files.
//   node usage.cjs [since ISO time]
const fs = require('node:fs');
const path = require('node:path');
const { HOME } = require('./paths.cjs');

const since = process.argv[2] ?? '';
const root = path.join(HOME, 'claude-config', 'projects');
const files = fs.existsSync(root)
  ? fs.readdirSync(root, { recursive: true }).filter(name => String(name).endsWith('.jsonl')) : [];
// USD per million: input, 5-minute cache write, cache read, output. Above 100k prompt tokens, five times.
const RATES = [0.10, 0.125, 0.01, 0.50];
const total = { requests: 0, input: 0, cacheWrite: 0, cacheRead: 0, output: 0, usd: 0 };
const sessions = [];
const seen = new Set();
for (const name of files) {
  const replies = new Map();
  const called = new Set();
  const tools = {};
  let toolErrors = 0;
  let first = '';
  for (const line of fs.readFileSync(path.join(root, String(name)), 'utf8').split('\n')) {
    let entry;
    try { entry = JSON.parse(line); } catch { continue; }
    if (entry.timestamp && entry.timestamp < since) continue;
    const message = entry.message;
    for (const part of Array.isArray(message?.content) ? message.content : []) {
      if (part.type === 'tool_use' && !called.has(part.id)) {
        called.add(part.id);
        const tool = part.name.split('__').at(-1);
        tools[tool] = (tools[tool] ?? 0) + 1;
      }
      if (part.type === 'tool_result' && part.is_error) toolErrors += 1;
    }
    if (!first && entry.type === 'user' && message) first = JSON.stringify(message.content).slice(0, 160);
    if (entry.type === 'assistant' && message?.usage && !seen.has(message.id)) {
      replies.set(message.id, { usage: message.usage, model: message.model, at: entry.timestamp });
    }
  }
  if (!replies.size) continue;
  const sum = { file: path.basename(String(name), '.jsonl').slice(0, 8), models: new Set(), requests: 0,
    input: 0, cacheWrite: 0, cacheRead: 0, output: 0, usd: 0, from: '', to: '', first,
    // The prompt of one request (not a total): how large the context was, and how it grew.
    context: { first: 0, last: 0, max: 0 },
    // Calls by tool name, and results that were errors: retrievals that were not needed, and retries.
    tools: {}, toolErrors: 0 };
  Object.assign(sum, { tools, toolErrors });
  for (const [id, { usage, model, at }] of replies) {
    seen.add(id);
    const counts = [usage.input_tokens, usage.cache_creation_input_tokens, usage.cache_read_input_tokens,
      usage.output_tokens].map(value => value ?? 0);
    const tier = counts[0] + counts[1] + counts[2] > 100_000 ? 5 : 1;
    sum.models.add(model);
    sum.requests += 1;
    const prompt = counts[0] + counts[1] + counts[2];
    sum.context.first ||= prompt;
    sum.context.last = prompt;
    sum.context.max = Math.max(sum.context.max, prompt);
    ['input', 'cacheWrite', 'cacheRead', 'output'].forEach((key, index) => { sum[key] += counts[index]; });
    sum.usd += counts.reduce((cost, value, index) => cost + value * RATES[index] * tier / 1e6, 0);
    sum.from ||= at;
    sum.to = at;
  }
  for (const key of Object.keys(total)) total[key] += sum[key];
  sum.models = [...sum.models];
  sessions.push(sum);
}
process.stdout.write(`${JSON.stringify({ sessions, total }, null, 1)}\n`);
