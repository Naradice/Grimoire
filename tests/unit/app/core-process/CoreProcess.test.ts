/** @jest-environment node */
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

import { CORE_API_VERSION, coreLaunchCommand, CoreProcess } from '@/app/core-process/CoreProcess';

const TOKEN = 'a'.repeat(64);

/** Stands in for the launcher: serves as Core from a detached process of its own. */
const LAUNCHER = `
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { FAKE_DIR, FAKE_API, FAKE_FAIL } = process.env;
if (FAKE_FAIL) { console.error(FAKE_FAIL); process.exit(1); }
fs.appendFileSync(path.join(FAKE_DIR, 'starts'), process.pid + '\\n');
const server = http.createServer((request, response) => {
  if (request.headers.authorization !== 'Bearer ${TOKEN}') { response.writeHead(401).end(); return; }
  if (request.url === '/version') {
    const older = fs.existsSync(path.join(__dirname, 'older.json'))
      ? JSON.parse(fs.readFileSync(path.join(__dirname, 'older.json'), 'utf8')) : {};
    response.end(JSON.stringify({
      apiVersion: Number(FAKE_API), version: '9.9.9',
      capabilities: ['tasks.v3'], toolServer: { state: 'ok' }, ...older,
    }));
  } else if (request.url === '/admin/shutdown') {
    response.end('{}', () => process.exit(0));
  } else {
    response.writeHead(404).end();
  }
});
server.listen(0, '127.0.0.1', () => {
  fs.writeFileSync(path.join(FAKE_DIR, 'core-connection.json'), JSON.stringify({
    baseUrl: 'http://127.0.0.1:' + server.address().port, token: '${TOKEN}', workDir: 'work',
  }));
});
`;

const delay = (ms: number) => new Promise<void>(resolve => { setTimeout(resolve, ms); });

describe('CoreProcess', () => {
  let directory: string;
  const made: CoreProcess[] = [];

  beforeEach(() => {
    directory = fs.mkdtempSync(path.join(os.tmpdir(), 'grimoire-core-process-'));
    fs.mkdirSync(path.join(directory, 'scripts'));
    fs.writeFileSync(path.join(directory, 'scripts', 'next-dev-core.cjs'), LAUNCHER);
  });

  afterEach(async () => {
    for (const core of made.splice(0)) await core.stop().catch(() => undefined);
    await delay(100);
    fs.rmSync(directory, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  });

  function configure(env: Record<string, string> = {}): CoreProcess {
    fs.writeFileSync(path.join(directory, 'core-launch.json'), JSON.stringify({
      node: process.execPath,
      worktree: directory,
      env: { FAKE_DIR: directory, FAKE_API: String(CORE_API_VERSION), ...env },
    }));
    const core = new CoreProcess(directory, delay);
    made.push(core);
    return core;
  }

  const starts = () => fs.readFileSync(path.join(directory, 'starts'), 'utf8').trim().split('\n').length;

  it('has nothing to start before the launcher has been run for the vault', async () => {
    const core = new CoreProcess(directory, delay);
    await expect(core.start()).resolves.toEqual({ state: 'unconfigured' });
  });

  it('starts Core once and connects to it afterwards', async () => {
    const core = configure();
    const [first, second] = await Promise.all([core.start(), core.start()]);
    expect(first).toEqual({ state: 'running', version: '9.9.9', workDir: 'work' });
    expect(second).toEqual(first);
    // Another plugin instance, as after a reload, finds the same Core.
    await expect(new CoreProcess(directory, delay).start()).resolves.toEqual(first);
    expect(starts()).toBe(1);
  });

  it('stops and restarts the running Core', async () => {
    const core = configure();
    await core.start();
    await expect(core.stop()).resolves.toEqual({ state: 'stopped' });
    await expect(core.restart()).resolves.toMatchObject({ state: 'running' });
    expect(starts()).toBe(2);
  });

  it('leaves a Core of another API version running and says so', async () => {
    const core = configure({ FAKE_API: '0' });
    await expect(core.start()).resolves.toMatchObject({ state: 'incompatible' });
    await expect(core.start()).resolves.toMatchObject({ state: 'incompatible' });
    expect(starts()).toBe(1);
  });

  it.each([
    [{ capabilities: null }, ['coreOutdated']],
    [{ toolServer: { state: 'outdated' } }, ['toolServerOutdated']],
    [{ toolServer: { state: 'none' } }, ['toolServerMissing']],
    [{}, undefined],
  ] as const)('says which part of the install is older: %j', async (reported, problems) => {
    // Where the stand-in Core was started from, which is where it looks.
    fs.writeFileSync(path.join(directory, 'scripts', 'older.json'), JSON.stringify(reported));

    const status = await configure().start();

    expect(status.state).toBe('running');
    expect(status.problems).toEqual(problems);
  });

  it('says why Core did not start and keeps it in the log', async () => {
    const core = configure({ FAKE_FAIL: 'Codex authentication is unavailable.' });
    await expect(core.start()).resolves.toEqual({
      state: 'stopped', error: 'Codex authentication is unavailable.',
    });
    expect(core.readLog()).toContain('Codex authentication is unavailable.');
  });

  it('starts the launcher without the variables that would deploy into a vault', () => {
    const command = coreLaunchCommand(
      { node: 'node', worktree: 'w', workDir: 'd', env: { CARGO_TARGET_DIR: 'mine' } },
      { PATH: 'p', OBSIDIAN_VAULT: 'v', CARGO_TARGET_DIR: 'other', GRIMOIRE_CORE_TOKEN: 't' },
    );
    expect(command.env).toEqual({ PATH: 'p', CARGO_TARGET_DIR: 'mine' });
    expect(command.args).toEqual([path.join('w', 'scripts', 'next-dev-core.cjs'), '--workspace', '--work-dir', 'd']);
  });

  it('runs the launcher the settings name', () => {
    const command = coreLaunchCommand(
      { node: 'node', worktree: 'w', script: 'scripts/core-ops.cjs', env: {} }, {},
    );

    expect(command.args).toEqual([path.join('w', 'scripts', 'core-ops.cjs'), '--workspace']);
  });
});
