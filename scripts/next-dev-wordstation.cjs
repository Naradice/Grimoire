'use strict';

// A wordstation of its own for development, so the everyday server and its answers
// are never touched. The first run creates its access and prints it: run it in
// your own terminal, not through an agent.

const childProcess = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

const PORT = 3843;
const URL = `http://127.0.0.1:${PORT}`;
const WORDSTATION = 'C:\\AIWS\\tools\\wordstation';

function testWordstationPaths(root) {
  const directory = path.join(root, 'wordstation');
  return { directory, data: path.join(directory, 'data'), coreToken: path.join(directory, 'core.token') };
}

/** What the development Core needs to use this server; empty until it has been set up. */
function testWordstationEnv(manifest, node) {
  const { coreToken } = testWordstationPaths(manifest.root);
  const script = path.join(manifest.worktree, 'dist', 'core-tools', 'grimoire-tools.cjs');
  // The tool server carries the task tools too, so it does not depend on the inbox server.
  const tools = fs.existsSync(script) ? {
    GRIMOIRE_CORE_TOOLS_NODE: node,
    GRIMOIRE_CORE_TOOLS_SCRIPT: script,
    GRIMOIRE_CORE_TOOLS_CONNECTION_FILE:
      path.join(manifest.vault, '.obsidian', 'plugins', 'grimoire', 'core-connection.json'),
  } : {};
  if (!fs.existsSync(coreToken)) return tools;
  return {
    GRIMOIRE_CORE_WORDSTATION_URL: URL,
    GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE: coreToken,
    ...tools,
  };
}

/** Creates the Core's token file and returns what the person has to enter by hand. */
function setUp(root, cli) {
  const paths = testWordstationPaths(root);
  fs.mkdirSync(paths.data, { recursive: true });
  const createToken = (principal, name, scopes) => cli([
    'token', 'create', '--principal', principal, '--type', 'adapter', '--name', name,
    '--source-system', 'grimoire', '--scopes', scopes.join(','),
  ]).token;
  const { initialPairingCode } = cli(['init']);
  const pluginToken = createToken('adp_grimoire_plugin', 'Grimoire plugin', [
    'items:register', 'items:read', 'items:write', 'items:sync', 'deliveries:read', 'deliveries:ack',
  ]);
  // Core also takes a task's answer back itself, so it reads items and deliveries.
  const coreToken = createToken('adp_grimoire_core', 'Grimoire Core', [
    'items:register', 'items:read', 'items:write', 'deliveries:read', 'deliveries:ack',
  ]);
  // Written last: its presence means the setup finished.
  fs.writeFileSync(paths.coreToken, coreToken, { mode: 0o600 });
  return { pairingCode: initialPairingCode, pluginToken };
}

module.exports = { setUp, testWordstationEnv, testWordstationPaths };

if (require.main === module) {
  const root = path.join(process.env.LOCALAPPDATA, 'Grimoire-next-dev');
  const paths = testWordstationPaths(root);
  const env = {
    ...process.env,
    WORDSTATION_ENV: 'development',
    WORDSTATION_HOST: '127.0.0.1',
    WORDSTATION_PORT: String(PORT),
    WORDSTATION_DATA_DIR: paths.data,
  };
  const server = path.join(WORDSTATION, 'packages', 'server', 'dist');
  const cli = (args) => {
    const result = childProcess.spawnSync(process.execPath, [path.join(server, 'cli.js'), ...args],
      { env, cwd: WORDSTATION, encoding: 'utf8' });
    // The CLI's output holds tokens, so a failure reports only its status.
    if (result.status !== 0) throw new Error(`wordstation ${args[0]} failed (exit ${result.status}).`);
    return JSON.parse(result.stdout.slice(result.stdout.indexOf('{')));
  };
  if (fs.existsSync(paths.coreToken)) {
    // What the first run printed is not kept anywhere, so it cannot be shown again.
    process.stdout.write(`Already set up, so nothing new is issued. To start over, stop this and delete ${paths.directory}\n`);
  } else {
    const { pairingCode, pluginToken } = setUp(root, cli);
    process.stdout.write([
      '',
      `Test wordstation set up. Open ${URL} and pair with: ${pairingCode}`,
      `Enter this as the wordstation token in the development vault's Grimoire settings: ${pluginToken}`,
      'Core token saved for the development Core. Restart it to pick it up.',
      '',
    ].join('\n'));
  }
  childProcess.spawn(process.execPath, [path.join(server, 'main.js')], { env, cwd: WORDSTATION, stdio: 'inherit' })
    .on('exit', (code) => { process.exitCode = code ?? 1; });
}
