import * as fs from 'node:fs';
import * as readline from 'node:readline';

import { handleToolMessage } from './toolServer';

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
