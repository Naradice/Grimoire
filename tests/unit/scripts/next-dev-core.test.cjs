const assert = require('node:assert/strict');
const childProcess = require('node:child_process');
const { createHash } = require('node:crypto');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { test } = require('node:test');
const { withDevelopmentCore } = require('../../../scripts/next-dev-core.cjs');

const originalSpawn = childProcess.spawn;
const otherDirectories = {
  vault: 'vault', sessionDirectory: 'sessions', configDirectory: 'config',
  artifactDirectory: 'artifacts', toolCache: 'tool-cache',
};

async function bind(port = 0) {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen({ host: '127.0.0.1', port, exclusive: true }, resolve);
  });
  return server;
}

function close(server) {
  return new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
}

async function fixture(t) {
  const parent = fs.realpathSync.native(__dirname);
  const fixtureRoot = fs.mkdtempSync(path.join(parent, '.next-dev-core-'));
  t.after(() => {
    assert.equal(path.dirname(fs.realpathSync.native(fixtureRoot)), parent);
    fs.rmSync(fixtureRoot, { recursive: true });
  });
  const worktree = path.join(fixtureRoot, 'Grimoire-next');
  const localAppData = path.join(fixtureRoot, 'LocalAppData');
  const root = path.join(localAppData, 'Grimoire-next-dev');
  const databaseDirectory = path.join(root, 'db');
  const directories = Object.fromEntries(Object.entries(otherDirectories).map(([key, name]) => [key, path.join(root, name)]));
  const binaryDirectory = path.join(directories.artifactDirectory, 'rust-target', 'debug');
  for (const directory of [worktree, databaseDirectory, binaryDirectory, ...Object.values(directories)]) {
    fs.mkdirSync(directory, { recursive: true });
  }
  const probe = await bind();
  const manifest = {
    environment: 'next-dev', readyForLaunch: false, worktree, root, databaseDirectory,
    ...directories, listener: { host: '127.0.0.1', port: probe.address().port, recheckBeforeLaunch: true },
    remoteInboxEnabled: false,
  };
  await close(probe);
  const manifestPath = path.join(root, 'environment.json');
  const write = (overrides = {}) => fs.writeFileSync(manifestPath, JSON.stringify({ ...manifest, ...overrides }));
  write();
  return {
    options: { worktree, cwd: worktree, env: { LOCALAPPDATA: localAppData } },
    write, manifest, manifestPath, localAppData, binaryDirectory,
  };
}

test('preflight rejects deployment, port conflicts and external paths before spawning Core', async (t) => {
  const f = await fixture(t);
  const spawn = t.mock.method(childProcess, 'spawn');
  const use = t.mock.fn();
  const start = (env = f.options.env) => withDevelopmentCore(use, { ...f.options, env });
  await assert.rejects(start({ ...f.options.env, OBSIDIAN_VAULT: f.manifest.vault }), /OBSIDIAN_VAULT/);
  const occupied = await bind();
  try {
    f.write({ listener: { ...f.manifest.listener, port: occupied.address().port } });
    await assert.rejects(start(), /EADDRINUSE/);
    assert.equal(occupied.listening, true);
  } finally {
    await close(occupied);
  }
  f.write({ databaseDirectory: f.localAppData });
  await assert.rejects(start(), /databaseDirectory/);
  assert.equal(spawn.mock.callCount(), 0);
  assert.equal(use.mock.callCount(), 0);
  assert.deepEqual(fs.readdirSync(f.manifest.databaseDirectory), []);
  assert.deepEqual(fs.readdirSync(f.localAppData), ['Grimoire-next-dev']);
});

test('refuses a work directory outside the workspaces folder before starting Core', async (t) => {
  const f = await fixture(t);
  // The executable is only checked for existence here; nothing may run it.
  fs.writeFileSync(path.join(f.binaryDirectory, 'grimoire-core.exe'), '');
  const spawn = t.mock.method(childProcess, 'spawn');
  for (const workDir of [f.manifest.vault, f.manifest.root, path.join(f.manifest.root, 'workspaces')]) {
    await assert.rejects(
      withDevelopmentCore(() => assert.fail('Core must not start'), { ...f.options, workspace: true, workDir }),
      /--work-dir must be a directory under the workspaces folder/,
    );
  }
  assert.equal(spawn.mock.callCount(), 0);
});

test('refuses a manifest changed during the preflight port check', async (t) => {
  const f = await fixture(t);
  const createServer = net.createServer;
  let checks = 0;
  t.mock.method(net, 'createServer', (...args) => {
    if (++checks === 2) f.write({ readyForLaunch: true });
    return createServer(...args);
  });
  const spawn = t.mock.method(childProcess, 'spawn');
  await assert.rejects(
    withDevelopmentCore(() => assert.fail('Core must not start'), f.options),
    /manifest changed during preflight/,
  );
  assert.equal(spawn.mock.callCount(), 0);
  assert.deepEqual(fs.readdirSync(f.manifest.databaseDirectory), []);
});

test('real Core uses an isolated database and a fresh secret and exits cleanly', async (t) => {
  const f = await fixture(t);
  const localAppData = process.env.LOCALAPPDATA;
  const cargoTarget = process.env.CARGO_TARGET_DIR || path.join(localAppData, 'Grimoire-next-dev', 'artifacts', 'rust-target');
  fs.copyFileSync(path.join(cargoTarget, 'debug', 'grimoire-core.exe'), path.join(f.binaryDirectory, 'grimoire-core.exe'));
  const digest = () => createHash('sha256').update(fs.readFileSync(f.manifestPath)).digest('hex');
  const originalManifest = digest();
  const launches = [];
  t.mock.method(childProcess, 'spawn', (executable, args, options) => {
    const child = originalSpawn(executable, args, options);
    const launch = { child, token: options.env.GRIMOIRE_CORE_TOKEN, output: '' };
    for (const stream of [child.stdout, child.stderr]) {
      stream.on('data', (chunk) => { launch.output += chunk; });
    }
    launches.push(launch);
    return child;
  });
  for (let attempt = 0; attempt < 2; attempt++) {
    await withDevelopmentCore(async (request) => {
      const { token } = launches.at(-1);
      assert.ok(/^[a-f0-9]{64}$/.test(token), 'Core must receive a 64-digit hex token');
      assert.deepEqual(await request('GET', '/health/live'), { status: 200, body: { status: 'live' } });
      assert.deepEqual(await request('GET', '/health/ready'), { status: 200, body: { status: 'ready' } });
      assert.equal((await request('POST', '/fixtures/thread-run', false)).status, 401);
      assert.equal((await request('POST', '/admin/shutdown', false)).status, 401);
      const created = await request('POST', '/fixtures/thread-run');
      assert.deepEqual(created, {
        status: 201, body: {
          thread: { id: 'synthetic-thread' },
          run: { id: 'synthetic-run', threadId: 'synthetic-thread' },
        },
      });
      assert.deepEqual(await request('GET', '/runs/synthetic-run'), { status: 200, body: created.body });
      assert.deepEqual(fs.readdirSync(f.localAppData), ['Grimoire-next-dev']);
      assert.deepEqual(fs.readdirSync(f.manifest.root).sort(),
        [...Object.values(otherDirectories), 'db', 'environment.json'].sort());
      for (const field of Object.keys(otherDirectories).filter((field) => field !== 'artifactDirectory')) {
        assert.deepEqual(fs.readdirSync(f.manifest[field]), []);
      }
      const files = fs.readdirSync(f.manifest.databaseDirectory);
      assert.equal(files.length, 2);
      // The running Core holds its writer lock beside the database.
      assert.equal(files.sort()[1], `${files[0]}.lock`);
      assert.match(files[0], /^core-[\da-f-]+\.sqlite3$/);
      const database = fs.readFileSync(path.join(f.manifest.databaseDirectory, files[0]));
      assert.ok(database.subarray(0, 16).equals(Buffer.from('SQLite format 3\0')));
      assert.ok(!database.includes(token), 'The database must not contain the token');
    }, f.options);

    const launch = launches.at(-1);
    assert.equal(launch.child.exitCode, 0);
    assert.equal(launch.child.signalCode, null);
    assert.ok(!launch.output.includes(launch.token), 'Core output must not contain the token');
    const rebound = await bind(f.manifest.listener.port);
    await close(rebound);
    assert.deepEqual(fs.readdirSync(f.manifest.databaseDirectory), []);
    assert.equal(digest(), originalManifest);
  }
  assert.equal(launches.length, 2);
  assert.ok(launches[0].token !== launches[1].token, 'Each launch must use a fresh token');
});
