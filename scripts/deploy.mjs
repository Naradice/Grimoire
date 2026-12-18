#!/usr/bin/env node
/**
 * Builds the plugin and copies it into the vault named in `.env.prod`.
 *
 * A plain `npm run build` deploys nowhere, so a development build can never land in the vault
 * that is in daily use. This is the one command that does.
 */

import { execFileSync } from 'child_process';
import { createRequire } from 'module';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const { readDeployVault } = createRequire(import.meta.url)('./obsidianTargets.js');

const env = { ...process.env, OBSIDIAN_VAULT: readDeployVault(ROOT) };
for (const script of [['scripts/build.mjs', 'production'], ['scripts/build-core-tools.mjs']]) {
  execFileSync(process.execPath, script, { cwd: ROOT, env, stdio: 'inherit' });
}
