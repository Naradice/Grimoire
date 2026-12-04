const { copyFileSync, existsSync, mkdirSync, rmSync } = require('fs');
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

module.exports = {
  LOCAL_BUILD_FILES,
  copyToObsidianVaults,
  parseEnvFile,
  resolveObsidianTargets,
};
