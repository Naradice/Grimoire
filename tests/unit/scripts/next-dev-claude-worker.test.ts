import { spawnSync } from 'node:child_process';
import path from 'node:path';

const WORKER = path.resolve(__dirname, '../../../scripts/next-dev-claude-worker.mjs');
const dataUrl = (source: string): string => `data:text/javascript,${encodeURIComponent(source)}`;

// Stands in for the SDK: runs one Bash call past the worker's gate and reports the verdict.
const FAKE_SDK = dataUrl(`
  export async function* query({ options }) {
    const verdict = await options.canUseTool('Bash', { command: 'echo hi' });
    yield { type: 'result', subtype: 'success', session_id: 's', result: verdict.behavior };
  }
`);
const HOOKS = dataUrl(`
  export async function resolve(specifier, context, next) {
    if (specifier === '@anthropic-ai/claude-agent-sdk') {
      return { url: ${JSON.stringify(FAKE_SDK)}, shortCircuit: true };
    }
    return next(specifier, context);
  }
`);
const REGISTER = dataUrl(`import { register } from 'node:module'; register(${JSON.stringify(HOOKS)});`);

function runWorker(permissionMode: string): Array<Record<string, unknown>> {
  const input = [
    { type: 'init', permissionMode },
    { type: 'query', prompt: 'run it' },
    // Read only if the worker asks Core about the tool.
    { type: 'tool_decision', requestId: 'claude-1', allow: false },
  ].map(frame => `${JSON.stringify(frame)}\n`).join('');
  const result = spawnSync(process.execPath, ['--import', REGISTER, WORKER, 'claude'], {
    input, encoding: 'utf8', timeout: 20_000,
  });
  return result.stdout.trim().split('\n').map(line => JSON.parse(line));
}

describe('next dev Claude worker', () => {
  it('runs tools without asking Core only under full access', () => {
    const unasked = runWorker('full_access');
    expect(unasked.map(frame => frame.type)).toEqual(['ready', 'stream_delta', 'query_complete']);
    expect(unasked[1].text).toBe('allow');

    const asked = runWorker('approval_required');
    expect(asked.map(frame => frame.type)).toEqual(['ready', 'can_use_tool', 'stream_delta', 'query_complete']);
    expect(asked[2].text).toBe('deny');
  });
});
