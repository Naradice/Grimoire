import * as fs from 'node:fs';
import * as readline from 'node:readline';

import { TASK_TOOL_DEFINITIONS } from './taskTools';
import { handleToolMessage } from './toolServer';

// Core asks what this build offers, so that an older one is found out instead of silently offering less.
if (process.argv[2] === '--capabilities') {
  process.stdout.write(JSON.stringify({ tools: TASK_TOOL_DEFINITIONS.map(tool => tool.name) }));
  process.exit(0);
}

// Started by a provider CLI: <core-connection.json> <thread key>.
const [connectionFile, key] = process.argv.slice(2);
if (!connectionFile || !key) process.exit(2);

const environment = {
  coreUrl: () => (JSON.parse(fs.readFileSync(connectionFile, 'utf8')) as { baseUrl: string }).baseUrl,
  key,
  now: () => new Date(),
};

readline.createInterface({ input: process.stdin }).on('line', line => {
  void handleToolMessage(line, environment).then(answer => {
    if (answer !== undefined) process.stdout.write(`${answer}\n`);
  });
});
