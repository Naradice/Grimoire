// Makes the evaluation's vault, Obsidian profile and Core copy from the current build.
const fs = require('node:fs');
const path = require('node:path');
const { HOME, REPO, VAULT } = require('./paths.cjs');

const write = (file, text) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
};
const once = (file, text) => { if (!fs.existsSync(file)) write(file, text); };
const plugin = path.join(VAULT, '.obsidian', 'plugins', 'grimoire');
fs.mkdirSync(plugin, { recursive: true });
for (const file of ['main.js', 'manifest.json', 'styles.css']) fs.copyFileSync(path.join(REPO, file), path.join(plugin, file));
once(path.join(VAULT, '.obsidian', 'community-plugins.json'), '["grimoire"]');
once(path.join(VAULT, 'Roles', 'Developer.md'), '# Developer\nYou build.\n');
once(path.join(VAULT, 'Roles', 'PM.md'),
  '---\nspawn:\n  - role: Roles/Developer.md\n    max: 2\nspawn_budget: 6\n---\n# PM\nYou manage.\n');
once(path.join(HOME, 'userData', 'obsidian.json'),
  JSON.stringify({ vaults: { a2aeval000000001: { path: VAULT, ts: Date.now(), open: true } } }));
fs.mkdirSync(path.join(HOME, 'claude-config'), { recursive: true });
// Core takes its database path only where the folder is already there.
fs.mkdirSync(path.join(HOME, 'local', 'Grimoire-ops', 'db'), { recursive: true });
const exe = process.platform === 'win32' ? 'grimoire-core.exe' : 'grimoire-core';
const built = ['release', 'debug'].map(kind => path.join(REPO, 'core', 'target', kind, exe))
  .filter(fs.existsSync).sort((a, b) => fs.statSync(b).mtimeMs - fs.statSync(a).mtimeMs)[0];
if (!built) throw new Error('Build Core first: cargo build in core/.');
fs.mkdirSync(path.join(HOME, 'bin'), { recursive: true });
fs.copyFileSync(built, path.join(HOME, 'bin', exe));
process.stdout.write(`Prepared ${HOME} with ${path.relative(REPO, built)}\n`);
