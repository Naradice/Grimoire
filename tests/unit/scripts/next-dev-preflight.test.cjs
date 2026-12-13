const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const { test } = require('node:test');
const DIRECTORY_FIELDS = ['vault', 'databaseDirectory', 'sessionDirectory', 'configDirectory', 'artifactDirectory', 'toolCache'];
const { checkDevelopmentEnvironment } = require('../../../scripts/next-dev-preflight.cjs');

async function listeningServer() {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  return server;
}

function close(server) {
  return new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
}

async function fixture(t) {
  const parent = fs.realpathSync.native(__dirname);
  const root = fs.mkdtempSync(path.join(parent, '.next-dev-preflight-'));
  t.after(() => {
    assert.equal(path.dirname(fs.realpathSync.native(root)), parent);
    fs.rmSync(root, { recursive: true });
  });
  const worktree = path.join(root, 'Grimoire-next');
  const localAppData = path.join(root, 'LocalAppData');
  const developmentRoot = path.join(localAppData, 'Grimoire-next-dev');
  const directories = Object.fromEntries(DIRECTORY_FIELDS.map((field) => [field, path.join(developmentRoot, field)]));
  const current = path.join(root, 'Grimoire');
  for (const directory of [worktree, ...Object.values(directories), current]) {
    fs.mkdirSync(directory, { recursive: true });
  }
  const server = await listeningServer();
  const manifest = {
    environment: 'next-dev', readyForLaunch: false, worktree, root: developmentRoot,
    ...directories, listener: { host: '127.0.0.1', port: server.address().port, recheckBeforeLaunch: true },
    remoteInboxEnabled: false,
  };
  await close(server);
  const env = { LOCALAPPDATA: localAppData };
  const manifestPath = path.join(developmentRoot, 'environment.json');
  const writeManifest = (changes = {}) => fs.writeFileSync(manifestPath, JSON.stringify({ ...manifest, ...changes }));
  writeManifest();
  return {
    check: (cwd = worktree) => checkDevelopmentEnvironment({ worktree, cwd, env }),
    current, developmentRoot, env, manifest, manifestPath, worktree, writeManifest,
  };
}

test('accepts separate development directories and releases the loopback port', async (t) => {
  const f = await fixture(t);
  const originalManifest = fs.readFileSync(f.manifestPath);
  await f.check();
  await f.check();
  assert.deepEqual(fs.readFileSync(f.manifestPath), originalManifest);
  assert.deepEqual(fs.readdirSync(f.developmentRoot).sort(), [...DIRECTORY_FIELDS, 'environment.json'].sort());
});

test('rejects a different invocation directory or manifest worktree', async (t) => {
  const f = await fixture(t);
  await assert.rejects(f.check(f.current), /worktree/i);
  f.writeManifest({ worktree: f.current });
  await assert.rejects(f.check(), /worktree/i);
});

test('requires the dedicated root and provisioned safety flags', async (t) => {
  const f = await fixture(t);
  for (const changes of [
    { root: f.current }, { environment: 'production' }, { readyForLaunch: true },
    { remoteInboxEnabled: true }, { listener: { ...f.manifest.listener, recheckBeforeLaunch: false } },
    { listener: null },
  ]) {
    f.writeManifest(changes);
    await assert.rejects(f.check(), /root|manifest/i);
  }
});

test('validates every data directory and every pair for overlap', async (t) => {
  const f = await fixture(t);
  for (const field of DIRECTORY_FIELDS) {
    for (const entry of [f.current, path.join(f.developmentRoot, 'Missing')]) {
      f.writeManifest({ [field]: entry });
      await assert.rejects(f.check(), new RegExp(field, 'i'));
    }
    for (const other of DIRECTORY_FIELDS.filter((candidate) => candidate !== field)) {
      f.writeManifest({ [field]: f.manifest[other] });
      await assert.rejects(f.check(), /overlap/i);
    }
  }
});

test('rejects outside paths, duplicates, nested directories, and missing paths', async (t) => {
  const f = await fixture(t);
  const nested = path.join(f.manifest.vault, 'Nested');
  fs.mkdirSync(nested);
  for (const databaseDirectory of [f.current, f.developmentRoot, f.manifest.vault, nested]) {
    f.writeManifest({ databaseDirectory });
    await assert.rejects(f.check(), /databaseDirectory|overlap/i);
  }
  if (process.platform === 'win32') {
    f.writeManifest({ databaseDirectory: path.join(f.developmentRoot, 'vAuLt') });
    await assert.rejects(f.check(), /overlap/i);
    for (const databaseDirectory of [`${f.manifest.vault}.`, `${f.manifest.vault}:alternate`]) {
      f.writeManifest({ databaseDirectory });
      await assert.rejects(f.check(), /alias/i);
    }
  }
  f.writeManifest({ databaseDirectory: path.join(f.developmentRoot, 'Missing') });
  await assert.rejects(f.check(), /databaseDirectory/i);
});

test('refuses an environment manifest hard-linked to a file outside the development root', async (t) => {
  const f = await fixture(t);
  const outside = path.join(f.current, 'synthetic.json');
  fs.renameSync(f.manifestPath, outside);
  fs.linkSync(outside, f.manifestPath);
  await assert.rejects(f.check(), /single filesystem link/i);
});

test('refuses junctions or symlinks at a configured directory or ancestor', async (t) => {
  const f = await fixture(t);
  const alias = path.join(f.developmentRoot, 'Alias');
  fs.symlinkSync(f.current, alias, process.platform === 'win32' ? 'junction' : 'dir');
  for (const field of DIRECTORY_FIELDS) {
    for (const entry of [alias, path.join(alias, 'NeverProbed')]) {
      f.writeManifest({ [field]: entry });
      await assert.rejects(f.check(), /link/i);
    }
  }
});

test('rejects a non-loopback host, an invalid port, and an occupied loopback port', async (t) => {
  const f = await fixture(t);
  f.writeManifest({ listener: { ...f.manifest.listener, host: '0.0.0.0' } });
  await assert.rejects(f.check(), /loopback/i);
  f.writeManifest({ listener: { ...f.manifest.listener, port: 0 } });
  await assert.rejects(f.check(), /port/i);
  const server = await listeningServer();
  t.after(() => close(server));
  f.writeManifest({ listener: { ...f.manifest.listener, port: server.address().port } });
  await assert.rejects(f.check(), /EADDRINUSE/);
  assert.equal(server.listening, true);
});

test('fails closed for missing or malformed configuration and Vault auto-deployment', async (t) => {
  const f = await fixture(t);
  f.env.OBSIDIAN_VAULT = f.current;
  await assert.rejects(f.check(), /OBSIDIAN_VAULT/);
  delete f.env.OBSIDIAN_VAULT;
  f.env.OBSIDIAN_PLUGIN_DIR = f.current;
  await assert.rejects(f.check(), /OBSIDIAN_PLUGIN_DIR/);
  delete f.env.OBSIDIAN_PLUGIN_DIR;
  f.writeManifest({ OBSIDIAN_VAULT: f.current });
  await assert.rejects(f.check(), /manifest/i);
  f.writeManifest();
  fs.writeFileSync(path.join(f.worktree, '.env.local'), 'OBSIDIAN_VAULT=synthetic');
  await assert.rejects(f.check(), /\.env\.local/);
  fs.unlinkSync(path.join(f.worktree, '.env.local'));
  fs.writeFileSync(f.manifestPath, '{');
  await assert.rejects(f.check(), /manifest/i);
  fs.unlinkSync(f.manifestPath);
  await assert.rejects(f.check(), /manifest/i);
  delete f.env.LOCALAPPDATA;
  await assert.rejects(f.check(), /LOCALAPPDATA/);
  assert.deepEqual(fs.readdirSync(f.developmentRoot).sort(), [...DIRECTORY_FIELDS].sort());
});

test('the standalone command exits nonzero when invoked outside the designated worktree', async (t) => {
  const f = await fixture(t);
  const script = path.resolve(__dirname, '../../../scripts/next-dev-preflight.cjs');
  const result = spawnSync(process.execPath, [script], {
    cwd: f.worktree, env: f.env, encoding: 'utf8', timeout: 5000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /worktree/i);
  assert.equal(result.stdout, '');
});
