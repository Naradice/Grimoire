// The real Claude worker, held to one model: every turn and every alias Claude Code might use for a side call.
// Only for an authorized paid evaluation; see README.md.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

export const MODEL = 'claude-haiku-5-5';
const env = { ...process.env, DISABLE_NON_ESSENTIAL_MODEL_CALLS: '1' };
for (const name of ['ANTHROPIC_MODEL', 'ANTHROPIC_SMALL_FAST_MODEL', 'ANTHROPIC_DEFAULT_HAIKU_MODEL',
  'ANTHROPIC_DEFAULT_SONNET_MODEL', 'ANTHROPIC_DEFAULT_OPUS_MODEL', 'CLAUDE_CODE_SUBAGENT_MODEL']) env[name] = MODEL;

const worker = fileURLToPath(new URL('../../next-dev-claude-worker.mjs', import.meta.url));
const child = spawn(process.execPath, [worker, ...process.argv.slice(2)], { env, stdio: ['pipe', 'inherit', 'inherit'] });
createInterface({ input: process.stdin })
  .on('line', line => {
    const frame = JSON.parse(line);
    if (frame.type === 'turn') frame.model = MODEL;
    child.stdin.write(`${JSON.stringify(frame)}\n`);
  })
  .on('close', () => child.stdin.end());
child.on('exit', code => process.exit(code ?? 1));
