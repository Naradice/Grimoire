// The evaluation's own Core: its own port, database and vault. No real provider is reachable from it unless asked for.
const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { HOME, REPO, VAULT, CORE_PORT } = require('./paths.cjs');
const { coreEnv } = require(path.join(REPO, 'scripts', 'core-ops.cjs'));
const { testWordstationEnv } = require(path.join(REPO, 'scripts', 'next-dev-wordstation.cjs'));

const tokenFile = path.join(HOME, 'core-token');
if (!fs.existsSync(tokenFile)) fs.writeFileSync(tokenFile, crypto.randomBytes(32).toString('hex'));
const token = fs.readFileSync(tokenFile, 'utf8');
const inherited = Object.fromEntries(Object.entries(process.env)
  .filter(([name]) => !/^(ANTHROPIC|OPENAI|CLAUDE|CODEX)/i.test(name)));
inherited.LOCALAPPDATA = path.join(HOME, 'local');
inherited.CLAUDE_CONFIG_DIR = path.join(HOME, 'claude-config');
const env = coreEnv({ vault: VAULT, port: CORE_PORT }, path.join(HOME, 'local', 'Grimoire-ops'), inherited, token);
const node = fs.realpathSync.native(process.execPath);
// GRIMOIRE_EVAL_REAL_CLAUDE names a Claude Code executable for a paid run, which needs its own authorization.
const realClaude = process.env.GRIMOIRE_EVAL_REAL_CLAUDE;
env.GRIMOIRE_CORE_CLAUDE_BIN = realClaude ? fs.realpathSync.native(realClaude) : node;
env.GRIMOIRE_CORE_NODE_BIN = node;
// Without one, the fake worker stands where the Claude worker would.
env.GRIMOIRE_CORE_CLAUDE_WORKER = path.join(__dirname, realClaude ? 'real-worker.mjs' : 'fake-worker.mjs');
env.GRIMOIRE_EVAL_HOME = HOME;
fs.writeFileSync(path.join(VAULT, '.obsidian', 'plugins', 'grimoire', 'core-connection.json'),
  JSON.stringify({ baseUrl: `http://127.0.0.1:${CORE_PORT}`, token, workDir: VAULT }));
Object.assign(env, testWordstationEnv({ root: HOME, worktree: REPO, vault: VAULT }, node));
const exe = process.platform === 'win32' ? 'grimoire-core.exe' : 'grimoire-core';
const child = childProcess.spawn(path.join(HOME, 'bin', exe), [`127.0.0.1:${CORE_PORT}`],
  { cwd: VAULT, env, stdio: 'inherit', windowsHide: true });
child.on('exit', code => process.exit(code ?? 1));
