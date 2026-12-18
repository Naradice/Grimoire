import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';

import {
  copyToObsidianVaults,
  parseEnvFile,
  readDeployVault,
  resolveObsidianTargets,
} from '../../../scripts/obsidianTargets.js';

describe('local build targets', () => {
  let root: string;

  beforeEach(() => {
    root = mkdtempSync(join(tmpdir(), 'grimoire-vaults-'));
  });

  afterEach(() => {
    rmSync(root, { recursive: true, force: true });
  });

  function vault(name: string): string {
    const path = join(root, name);
    mkdirSync(path, { recursive: true });
    return path;
  }

  it('reads a .env.local saved with either line ending', () => {
    expect(parseEnvFile('OBSIDIAN_VAULT="C:\\vaults\\a;C:\\vaults\\b"\r\nOTHER=1\r\n'))
      .toEqual({ OBSIDIAN_VAULT: 'C:\\vaults\\a;C:\\vaults\\b', OTHER: '1' });
  });

  it('names a plugin folder in every listed vault, once each', () => {
    const first = vault('first');
    const second = vault('second vault');

    const targets = resolveObsidianTargets(` ${first} ; "${second}";${first};`);

    expect(targets).toEqual({
      pluginPaths: [first, second].map(path => join(path, '.obsidian', 'plugins', 'grimoire')),
      missing: [],
    });
  });

  it('reports a vault that is not there instead of creating it', () => {
    const first = vault('first');
    const gone = join(root, 'gone');

    const targets = resolveObsidianTargets(`${gone};${first}`);

    expect(targets.missing).toEqual([gone]);
    expect(targets.pluginPaths).toEqual([join(first, '.obsidian', 'plugins', 'grimoire')]);
    expect(resolveObsidianTargets(undefined)).toEqual({ pluginPaths: [], missing: [] });
  });

  it('copies the build into each vault and leaves its saved data alone', () => {
    const sourceDir = vault('repo');
    writeFileSync(join(sourceDir, 'main.js'), 'new bundle');
    const targets = resolveObsidianTargets(`${vault('first')};${vault('second')}`);
    const [first] = targets.pluginPaths;
    mkdirSync(join(first, '.codex-vendor'), { recursive: true });
    writeFileSync(join(first, 'data.json'), '{"tabs":1}');

    copyToObsidianVaults(targets.pluginPaths, { sourceDir, log: () => {} });

    for (const pluginPath of targets.pluginPaths) {
      expect(readFileSync(join(pluginPath, 'main.js'), 'utf8')).toBe('new bundle');
    }
    expect(readFileSync(join(first, 'data.json'), 'utf8')).toBe('{"tabs":1}');
    expect(existsSync(join(first, '.codex-vendor'))).toBe(false);
  });

  it('reads the deploy vault only from .env.prod', () => {
    expect(() => readDeployVault(root)).toThrow('.env.prod is missing');
    writeFileSync(join(root, '.env.prod'), 'OTHER=1\n');
    expect(() => readDeployVault(root)).toThrow('no OBSIDIAN_VAULT');
    writeFileSync(join(root, '.env.prod'), 'OBSIDIAN_VAULT=C:\\Vaults\\main\n');
    expect(readDeployVault(root)).toBe('C:\\Vaults\\main');
  });
});
