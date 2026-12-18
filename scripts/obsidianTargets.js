const { copyFileSync, existsSync, mkdirSync, readFileSync, rmSync } = require('fs');
const path = require('path');

const LOCAL_BUILD_FILES = ['main.js', 'manifest.json', 'styles.css', 'CHANGELOG.md'];

function parseEnvFile(content) {
  const values = {};
  for (const line of content.split(/\r?\n/)) {
    const match = line.match(/^([^=]+)=["']?(.+?)["']?$/);
    if (match) {
      values[match[1]] = match[2];
    }
  }
  return values;
}

/** `value` is one vault path, or several separated by `;`. */
function resolveObsidianTargets(value) {
  const vaults = (value ?? '')
    .split(';')
    .map((entry) => entry.trim().replace(/^["']|["']$/g, ''))
    .filter(Boolean)
    .map((entry) => path.normalize(entry));
  const unique = [...new Set(vaults)];

  return {
    pluginPaths: unique
      .filter((vault) => existsSync(vault))
      .map((vault) => path.join(vault, '.obsidian', 'plugins', 'grimoire')),
    missing: unique.filter((vault) => !existsSync(vault)),
  };
}

/** Writes only build output, so each vault keeps its own `data.json`. */
function copyToObsidianVaults(pluginPaths, {
  sourceDir = process.cwd(),
  files = LOCAL_BUILD_FILES,
  log = console.log,
} = {}) {
  for (const pluginPath of pluginPaths) {
    mkdirSync(pluginPath, { recursive: true });
    for (const file of files) {
      const source = path.join(sourceDir, file);
      if (existsSync(source)) {
        copyFileSync(source, path.join(pluginPath, file));
        log(`Copied ${file} to ${pluginPath}`);
      }
    }
    rmSync(path.join(pluginPath, '.codex-vendor'), { recursive: true, force: true });
  }
}

/**
 * The vault a deliberate deploy builds into, read from `.env.prod` in `root`. A build copies
 * itself into a vault only when `OBSIDIAN_VAULT` is set, and nothing sets it by default.
 */
function readDeployVault(root) {
  const file = path.join(root, '.env.prod');
  if (!existsSync(file)) {
    throw new Error('.env.prod is missing. Put OBSIDIAN_VAULT=<vault path> in it to deploy there.');
  }
  const vault = parseEnvFile(readFileSync(file, 'utf8')).OBSIDIAN_VAULT;
  if (!vault) throw new Error('.env.prod has no OBSIDIAN_VAULT.');
  return vault;
}

module.exports = {
  LOCAL_BUILD_FILES,
  copyToObsidianVaults,
  parseEnvFile,
  readDeployVault,
  resolveObsidianTargets,
};
