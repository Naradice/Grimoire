// Starts Grimoire Core for one vault in everyday use, apart from the development
// environment: its own data under %LOCALAPPDATA%\Grimoire-ops, the person's own
// CLI settings and sign-ins, and the vault as the folder providers work in.
// The plugin runs this itself once `core-launch.json` is in the vault. It never
// copies plugin files: what is installed changes only when someone installs it.
const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const readline = require('node:readline');

const TIMEOUT = 10000;

function readConfig(root) {
  const config = JSON.parse(fs.readFileSync(path.join(root, 'ops.json'), 'utf8'));
  if (typeof config.vault !== 'string' || !path.isAbsolute(config.vault) || config.vault !== path.resolve(config.vault)) {
    throw new Error('ops.json: vault must be a normalized absolute path.');
  }
  if (!Number.isInteger(config.port) || config.port < 1 || config.port > 65535) {
    throw new Error('ops.json: port must be an integer from 1 to 65535.');
  }
  const folders = config.externalProjectFolders;
  if (folders !== undefined && (!folders || typeof folders !== 'object' || Array.isArray(folders)
    || Object.keys(folders).length > 32 || Object.entries(folders).some(([alias, target]) =>
      !alias.split('/').every(part => part && part !== '.' && part !== '..' && !/[\\:]/.test(part))
      || typeof target !== 'string' || !path.isAbsolute(target) || path.resolve(target) !== target))) {
    throw new Error('ops.json: externalProjectFolders must map relative vault folders to normalized absolute paths.');
  }
  return config;
}

/** What Core is started with: the caller's environment plus Core's own settings. */
function coreEnv(config, root, inherited, token) {
  const result = Object.fromEntries(Object.entries(inherited).filter(([name]) => !name.toUpperCase().startsWith('GRIMOIRE_CORE_')));
  const key = Object.keys(result).find((name) => name.toLowerCase() === 'path') ?? 'PATH';
  result[key] = [path.dirname(process.execPath), result[key]].filter(Boolean).join(path.delimiter);
  Object.assign(result, {
    GRIMOIRE_CORE_TOKEN: token,
    GRIMOIRE_CORE_DB_PATH: path.join(root, 'db', 'core.sqlite3'),
    GRIMOIRE_CORE_OPERATIONAL_VAULT: config.vault,
    GRIMOIRE_CORE_WORK_DIR: config.vault,
  });
  if (config.externalProjectFolders) {
    result.GRIMOIRE_CORE_EXTERNAL_PROJECT_FOLDERS = JSON.stringify(config.externalProjectFolders);
  }
  if (config.wordstationUrl) {
    result.GRIMOIRE_CORE_WORDSTATION_URL = config.wordstationUrl;
    result.GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE = path.join(root, 'wordstation.token');
  }
  // The tool server carries the task tools too, so it does not depend on an inbox server.
  {
    const tools = path.join(__dirname, '..', 'dist', 'core-tools', 'grimoire-tools.cjs');
    if (fs.existsSync(tools)) {
      result.GRIMOIRE_CORE_TOOLS_NODE = fs.realpathSync.native(process.execPath);
      result.GRIMOIRE_CORE_TOOLS_SCRIPT = tools;
      result.GRIMOIRE_CORE_TOOLS_CONNECTION_FILE = path.join(
        config.vault, '.obsidian', 'plugins', 'grimoire', 'core-connection.json',
      );
    }
  }
  if (config.codexBin) result.GRIMOIRE_CORE_CODEX_BIN = config.codexBin;
  if (config.claudeBin) {
    result.GRIMOIRE_CORE_CLAUDE_BIN = config.claudeBin;
    result.GRIMOIRE_CORE_NODE_BIN = fs.realpathSync.native(process.execPath);
    result.GRIMOIRE_CORE_CLAUDE_WORKER = path.join(__dirname, 'next-dev-claude-worker.mjs');
    result.GRIMOIRE_CLAUDE_USER_SETTINGS = '1';
  }
  if (config.agyBin) {
    result.GRIMOIRE_CORE_ENABLE_AGY_ACP = '1';
    result.GRIMOIRE_CORE_AGY_BIN = config.agyBin;
  }
  return result;
}

function statusOf(port, token, route) {
  return new Promise((resolve, reject) => {
    const request = http.request({
      host: '127.0.0.1', port, path: route, agent: false, signal: AbortSignal.timeout(TIMEOUT),
      headers: { Authorization: `Bearer ${token}` },
    }, (response) => { response.resume(); resolve(response.statusCode); });
    request.once('error', reject);
    request.end();
  });
}

function write(directory, name, value) {
  const temp = path.join(directory, `.${name}.${crypto.randomUUID()}.tmp`);
  fs.writeFileSync(temp, JSON.stringify(value), { flag: 'wx', mode: 0o600 });
  fs.renameSync(temp, path.join(directory, name));
}

async function main(localAppData, inherited) {
  const root = path.join(localAppData, 'Grimoire-ops');
  const config = readConfig(root);
  const plugin = path.join(config.vault, '.obsidian', 'plugins', 'grimoire');
  if (!fs.statSync(plugin).isDirectory()) throw new Error('Grimoire is not installed in the vault.');
  fs.mkdirSync(path.join(root, 'db'), { recursive: true });

  const token = crypto.randomBytes(32).toString('hex');
  const address = `127.0.0.1:${config.port}`;
  const child = childProcess.spawn(path.join(root, 'bin', 'grimoire-core.exe'), [address], {
    cwd: config.vault,
    env: coreEnv(config, root, inherited, token),
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  child.stderr.pipe(process.stderr, { end: false });
  const closed = once(child, 'close');
  const lines = readline.createInterface({ input: child.stdout });
  try {
    const announced = await Promise.race([
      once(lines, 'line').then(([line]) => line),
      closed.then(() => { throw new Error('Core exited before announcing its listener.'); }),
    ]);
    if (announced !== address || await statusOf(config.port, token, '/health/ready') !== 200) {
      throw new Error('Core did not become ready.');
    }
    // Written only once this Core listens, so a failed start leaves the running one's.
    write(plugin, 'core-connection.json', { baseUrl: `http://${address}`, token, workDir: config.vault });
    write(plugin, 'core-launch.json', {
      node: fs.realpathSync.native(process.execPath),
      worktree: path.resolve(__dirname, '..'),
      script: 'scripts/core-ops.cjs',
      env: {},
    });
    process.stdout.write(`Core ready for ${config.vault}.\n`);
    process.once('SIGINT', () => { child.kill(); });
    const [code] = await closed;
    if (code) throw new Error(`Core exited with code ${code}.`);
  } finally {
    lines.close();
    if (child.exitCode === null && child.signalCode === null) child.kill();
  }
}

module.exports = { coreEnv, readConfig };

if (require.main === module) {
  main(process.env.LOCALAPPDATA, process.env).catch((error) => {
    process.stderr.write(`Grimoire Core did not start. ${error.message}\n`);
    process.exitCode = 1;
  });
}
