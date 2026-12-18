const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const readline = require('node:readline');
const { debuglog } = require('node:util');
const { checkDevelopmentEnvironment } = require('./next-dev-preflight.cjs');
const { testWordstationEnv } = require('./next-dev-wordstation.cjs');

const WORKTREE = 'C:\\AIWS\\tools\\obsidian_plugins\\Grimoire';
const TIMEOUT = 5000;

function manifestStamp(stat) {
  return [stat.dev, stat.ino, stat.size, stat.mtimeNs, stat.ctimeNs, stat.nlink].join(':');
}

async function checkedManifest(worktree, cwd, env) {
  await checkDevelopmentEnvironment({ worktree, cwd, env });
  const manifestPath = path.join(env.LOCALAPPDATA, 'Grimoire-next-dev', 'environment.json');
  const before = manifestStamp(fs.lstatSync(manifestPath, { bigint: true }));
  const descriptor = fs.openSync(manifestPath, 'r');
  try {
    const unchanged = () => before === manifestStamp(fs.fstatSync(descriptor, { bigint: true })) &&
      before === manifestStamp(fs.lstatSync(manifestPath, { bigint: true }));
    // Preflight is check-only. Recheck with the candidate file open and require a stable snapshot.
    await checkDevelopmentEnvironment({ worktree, cwd, env });
    if (!unchanged()) throw new Error('The environment manifest changed during preflight.');
    const contents = fs.readFileSync(descriptor, 'utf8');
    if (!unchanged()) throw new Error('The environment manifest changed during preflight.');
    return JSON.parse(contents);
  } finally {
    fs.closeSync(descriptor);
  }
}

function executablePath(manifest, env) {
  const artifacts = manifest.artifactDirectory;
  const target = env.CARGO_TARGET_DIR || path.join(artifacts, 'rust-target');
  const relative = path.relative(artifacts, target);
  if (!path.isAbsolute(target) || relative === '..' || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) {
    throw new Error('CARGO_TARGET_DIR must be inside the manifest artifact directory.');
  }
  const executable = path.join(target, 'debug', 'grimoire-core.exe');
  for (let entry = executable; path.relative(artifacts, entry) !== ''; entry = path.dirname(entry)) {
    const info = fs.lstatSync(entry);
    if (info.isSymbolicLink() || path.relative(entry, fs.realpathSync.native(entry)) !== '' ||
        (entry === executable ? !info.isFile() : !info.isDirectory())) {
      throw new Error('The Core executable must be a local build inside the manifest artifact directory.');
    }
  }
  return executable;
}

function requestCore(agent, hostname, port, token, method, route) {
  return new Promise((resolve, reject) => {
    const headers = token ? { Authorization: `Bearer ${token}` } : {};
    const request = http.request({
      agent, hostname, port, method, path: route, headers, signal: AbortSignal.timeout(TIMEOUT),
    }, async (response) => {
      try {
        let body = '';
        response.setEncoding('utf8');
        for await (const chunk of response) body += chunk;
        resolve({ status: response.statusCode, body: body ? JSON.parse(body) : null });
      } catch {
        reject(new Error('Could not read the Core response.'));
      }
    });
    request.once('error', () => reject(new Error('Core HTTP request failed.')));
    request.end();
  });
}

function expectStatus(response, status, bodyStatus) {
  if (response.status !== status || (bodyStatus && response.body?.status !== bodyStatus)) {
    throw new Error('Unexpected Core response.');
  }
}

function withTimeout(promise, message) {
  let timeout;
  return Promise.race([
    promise,
    new Promise((_, reject) => { timeout = setTimeout(() => reject(new Error(message)), TIMEOUT); }),
  ]).finally(() => clearTimeout(timeout));
}

function configuredProviderEnv(manifest, env) {
  const providerEnv = Object.fromEntries(Object.entries(env).filter(([name]) => !name.startsWith('GRIMOIRE_CORE_')));
  function enable(name, binKey, homeKey, authArgs) {
    const executable = env[binKey];
    if (!executable) return false;
    if (!path.isAbsolute(executable) || !fs.lstatSync(executable).isFile() ||
        path.relative(executable, fs.realpathSync.native(executable)) !== '') {
      throw new Error(`${name} requires a local executable path.`);
    }
    const home = path.join(manifest.configDirectory, name.toLowerCase());
    if (!fs.lstatSync(home).isDirectory() || path.relative(home, fs.realpathSync.native(home)) !== '') {
      throw new Error(`${name} requires a dedicated configuration directory under the development root.`);
    }
    providerEnv[homeKey] = home;
    const login = childProcess.spawnSync(executable, authArgs, {
      env: providerEnv, cwd: manifest.vault, timeout: TIMEOUT, stdio: 'ignore', windowsHide: true,
    });
    if (login.status !== 0) throw new Error(`${name} authentication is unavailable in the isolated configuration directory.`);
    providerEnv[binKey] = executable;
    return true;
  }
  enable('Codex', 'GRIMOIRE_CORE_CODEX_BIN', 'CODEX_HOME', ['login', 'status']);
  if (enable('Claude', 'GRIMOIRE_CORE_CLAUDE_BIN', 'CLAUDE_CONFIG_DIR', ['auth', 'status'])) {
    providerEnv.GRIMOIRE_CORE_NODE_BIN = fs.realpathSync.native(process.execPath);
    providerEnv.GRIMOIRE_CORE_CLAUDE_WORKER = path.join(manifest.worktree, 'scripts', 'next-dev-claude-worker.mjs');
  }
  return providerEnv;
}

// The directory providers edit: the development vault, or a checkout under `workspaces`.
function providerWorkDir(manifest, requested) {
  if (requested === undefined) return manifest.vault;
  const workDir = path.resolve(requested);
  const relative = path.relative(path.join(manifest.root, 'workspaces'), workDir);
  if (!relative || relative === '..' || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative) ||
      !fs.lstatSync(workDir).isDirectory() || path.relative(workDir, fs.realpathSync.native(workDir)) !== '') {
    throw new Error('--work-dir must be a directory under the workspaces folder of the development root.');
  }
  return workDir;
}

async function withDevelopmentCore(useCore, {
  worktree = WORKTREE, env = process.env, cwd = process.cwd(), workspace = false, workDir,
} = {}) {
  const manifest = await checkedManifest(worktree, cwd, env);
  if (debuglog('http').enabled) throw new Error('Disable Node HTTP debugging before starting Core.');
  const executable = executablePath(manifest, env);
  const { host, port } = manifest.listener;
  const address = `${host === '::1' ? '[::1]' : host}:${port}`;
  const dbPath = path.join(manifest.databaseDirectory,
    workspace ? 'core-workspace.sqlite3' : `core-${crypto.randomUUID()}.sqlite3`);
  const token = crypto.randomBytes(32).toString('hex');
  const providerEnv = workspace ? {
    ...configuredProviderEnv(manifest, env),
    GRIMOIRE_CORE_ENABLE_AGY_ACP: '1',
    GRIMOIRE_CORE_AGY_BIN: env.GRIMOIRE_CORE_AGY_BIN || path.join(env.LOCALAPPDATA, 'agy', 'bin', 'agy.EXE'),
    GRIMOIRE_CORE_WORK_DIR: providerWorkDir(manifest, workDir),
    ...testWordstationEnv(manifest, fs.realpathSync.native(process.execPath)),
  } : {};
  if (workspace) {
    // Tools a provider runs should find the same Node the launcher was started with.
    const key = Object.keys(providerEnv).find((name) => name.toLowerCase() === 'path') ?? 'PATH';
    providerEnv[key] = [path.dirname(process.execPath), providerEnv[key]].filter(Boolean).join(path.delimiter);
  }
  const child = childProcess.spawn(executable, [address], {
    cwd: worktree,
    env: { ...providerEnv, LOCALAPPDATA: env.LOCALAPPDATA, GRIMOIRE_CORE_TOKEN: token, GRIMOIRE_CORE_DB_PATH: dbPath },
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  // Stdout only announces the listener, so wait for it before sending credentials. A served
  // Core's own messages say why it failed, and providers' stderr never reaches it.
  if (workspace) child.stderr.pipe(process.stderr, { end: false });
  else child.stderr.resume();
  const lines = readline.createInterface({ input: child.stdout });
  const closed = new Promise((resolve) => child.once('close', resolve));
  const launchError = new Promise((_, reject) => {
    child.once('error', () => reject(new Error('Could not start the Core executable.')));
  });
  const agent = new http.Agent({ keepAlive: false });
  const request = (method, route, authenticated = true) =>
    requestCore(agent, host, port, authenticated ? token : null, method, route);
  let listening = false;
  let exited = false;
  try {
    const [bound] = await withTimeout(Promise.race([
      once(lines, 'line'),
      closed.then(() => { throw new Error('Core exited before announcing its listener.'); }),
      launchError,
    ]), 'Core did not announce its listener.');
    if (bound !== address) throw new Error('Core announced an unexpected listener.');
    listening = true;
    expectStatus(await request('GET', '/health/live'), 200, 'live');
    expectStatus(await request('GET', '/health/ready'), 200, 'ready');
    return await useCore(request, {
      manifest, config: { baseUrl: `http://${address}`, token }, closed,
      launch: launchSettings(manifest, env, workDir),
    });
  } finally {
    lines.close();
    try {
      if (listening) {
        if (child.exitCode === null && child.signalCode === null) {
          expectStatus(await request('POST', '/admin/shutdown'), 200, 'shutting_down');
        }
        const code = await withTimeout(closed, 'Core did not finish shutting down.');
        exited = true;
        if (code !== 0) throw new Error('Core did not exit successfully.');
      }
    } finally {
      agent.destroy();
      if (!exited) {
        child.kill();
        await withTimeout(closed, 'Could not stop the Core child.');
      }
      if (!workspace) {
        for (const suffix of ['', '-journal', '-wal', '-shm']) {
          fs.rmSync(dbPath + suffix, { force: true });
        }
      }
    }
  }
}

// What the plugin needs to start this Core again by itself: paths only, never a secret.
function launchSettings(manifest, env, workDir) {
  const names = ['GRIMOIRE_CORE_CODEX_BIN', 'GRIMOIRE_CORE_CLAUDE_BIN', 'GRIMOIRE_CORE_AGY_BIN', 'CARGO_TARGET_DIR'];
  return {
    node: fs.realpathSync.native(process.execPath),
    worktree: manifest.worktree,
    ...(workDir === undefined ? {} : { workDir: path.resolve(workDir) }),
    env: Object.fromEntries(names.filter((name) => env[name]).map((name) => [name, env[name]])),
  };
}

async function serveWorkspace(_request, { manifest, config, closed, launch }) {
  let directory = manifest.vault;
  for (const entry of ['.obsidian', 'plugins', 'grimoire']) {
    directory = path.join(directory, entry);
    try {
      fs.mkdirSync(directory);
    } catch (error) {
      if (error.code !== 'EEXIST') throw error;
    }
    const info = fs.lstatSync(directory);
    if (!info.isDirectory() || info.isSymbolicLink() ||
        path.relative(directory, fs.realpathSync.native(directory)) !== '') {
      throw new Error('The Core workspace plugin directory must be local to the development vault.');
    }
  }
  for (const asset of ['main.js', 'manifest.json', 'styles.css']) {
    writeWorkspaceFile(directory, asset, fs.readFileSync(path.join(manifest.worktree, asset)));
  }
  writeWorkspaceFile(directory, 'core-launch.json', JSON.stringify(launch));
  writeWorkspaceFile(directory, 'core-connection.json',
    JSON.stringify({ ...config, workDir: launch.workDir ?? manifest.vault }));
  process.stdout.write(`Core workspace ready in ${manifest.vault}. The plugin starts and stops it from now on.\n`);
  const wait = new AbortController();
  try {
    await Promise.race([once(process, 'SIGINT', { signal: wait.signal }), closed]);
  } finally {
    wait.abort();
  }
}

function writeWorkspaceFile(directory, name, contents) {
  const temp = path.join(directory, `.core-workspace-${crypto.randomUUID()}.tmp`);
  fs.writeFileSync(temp, contents, { flag: 'wx', mode: 0o600 });
  try {
    fs.renameSync(temp, path.join(directory, name));
  } finally {
    fs.rmSync(temp, { force: true });
  }
}

module.exports = { withDevelopmentCore };

if (require.main === module) {
  Promise.resolve().then(async () => {
    if (process.platform !== 'win32' || path.relative(WORKTREE, path.resolve(__dirname, '..')) !== '') {
      throw new Error('Run Core from the designated Windows Grimoire worktree (the checkout of the next branch).');
    }
    const [mode, flag, workDir] = process.argv.slice(2);
    const count = process.argv.length - 2;
    if (mode === '--workspace' && (count === 1 || (count === 3 && flag === '--work-dir'))) {
      await withDevelopmentCore(serveWorkspace, { workspace: true, workDir });
      return;
    }
    if (process.argv.length !== 3 || process.argv[2] !== '--smoke') {
      throw new Error('Usage: node scripts/next-dev-core.cjs --smoke | --workspace [--work-dir <path>]');
    }
    await withDevelopmentCore(async (request) => {
      expectStatus(await request('POST', '/fixtures/thread-run'), 201);
      expectStatus(await request('POST', '/admin/shutdown', false), 401);
    });
    process.stdout.write('Grimoire-next Core passed health, synthetic thread/run, authentication, and graceful shutdown checks.\n');
  }).catch((error) => {
    process.stderr.write(`Grimoire-next Core smoke failed. ${error.message}\n`);
    process.exitCode = 1;
  });
}
