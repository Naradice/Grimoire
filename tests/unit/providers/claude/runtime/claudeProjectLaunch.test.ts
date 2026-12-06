import * as fs from 'fs/promises';
import * as os from 'os';
import * as path from 'path';

import { ClaudeLaunchRefusedError } from '@/providers/claude/runtime/ClaudeLaunchRefusedError';
import { inheritRule, resolveClaudeProjectLaunch } from '@/providers/claude/runtime/claudeProjectLaunch';
import { ProjectLaunchRefusedError } from '@/providers/shared/projectFolder';

const WINDOWS_VAULT = 'C:\\Users\\me\\vault';
const ROOT = '//c/Users/me/vault';

describe('inheritRule', () => {
  const convert = (rule: string, vault = WINDOWS_VAULT) => inheritRule(rule, vault, '.claude/settings.json');

  it.each([
    ['WebSearch', 'WebSearch'],
    ['mcp__server__tool', 'mcp__server__tool'],
    ['Bash(rm -rf ./x)', 'Bash(rm -rf ./x)'],
    ['WebFetch(domain:example.com)', 'WebFetch(domain:example.com)'],
    ['Read(//c/secret)', 'Read(//c/secret)'],
    ['Read(~/.ssh/**)', 'Read(~/.ssh/**)'],
    ['Read(/Private/a.md)', `Read(${ROOT}/Private/a.md)`],
    ['Read(./Private/a.md)', `Read(${ROOT}/Private/a.md)`],
    ['Edit(Private/a.md)', `Edit(${ROOT}/Private/a.md)`],
    ['Read(.env)', `Read(${ROOT}/**/.env)`],
    ['Read(*.key)', `Read(${ROOT}/**/*.key)`],
    ['Read(**/x)', `Read(${ROOT}/**/x)`],
    ['Read(secrets/)', `Read(${ROOT}/**/secrets/**)`],
    ['Read(/日本語 (控え)/**)', `Read(${ROOT}/日本語 (控え)/**)`],
  ])('re-anchors %s at the vault root', (rule, expected) => {
    expect(convert(rule)).toEqual([expected]);
  });

  it('re-anchors under a POSIX vault', () => {
    expect(convert('Read(/a)', '/home/me/vault')).toEqual(['Read(//home/me/vault/a)']);
  });

  it('adds the rule form of a drive path without dropping what was written', () => {
    expect(convert('Read(D:/keys)')).toEqual(['Read(D:/keys)', 'Read(//d/keys)']);
  });

  it.each(['Read(((', 'Read()', 'Read(a', 'Read(!a)', 'Read(a\\b)', 'Read(.)', '(x)', ''])(
    'refuses %j rather than passing it on',
    (rule) => {
      expect(() => convert(rule)).toThrow(ClaudeLaunchRefusedError);
    },
  );

  it.each(['\\\\server\\share\\vault', 'C:\\vault [old]'])('refuses a vault at %s', (vault) => {
    expect(() => convert('Read(/a)', vault)).toThrow(ClaudeLaunchRefusedError);
  });
});

describe('resolveClaudeProjectLaunch', () => {
  let vault: string;
  const settings = {
    projectWorkspaces: [
      { id: 'a', name: 'Alpha', workingFolder: 'Projects/A' },
      { id: 'plain', name: 'Notes' },
    ],
  } as never;
  const put = async (file: string, content: unknown) => {
    const target = path.join(vault, file);
    await fs.mkdir(path.dirname(target), { recursive: true });
    await fs.writeFile(target, typeof content === 'string' ? content : JSON.stringify(content));
  };

  beforeEach(async () => {
    vault = await fs.mkdtemp(path.join(os.tmpdir(), 'grimoire-project-'));
    await fs.mkdir(path.join(vault, 'Projects', 'A'), { recursive: true });
  });

  afterEach(async () => {
    await fs.rm(vault, { recursive: true, force: true });
  });

  it.each([undefined, 'plain', 'gone'])('runs %s at the vault root', async (projectId) => {
    await expect(resolveClaudeProjectLaunch(settings, projectId, vault)).resolves.toBeNull();
  });

  it('inherits what the root denies and asks, and nothing it allows', async () => {
    await put('.claude/settings.json', {
      permissions: { allow: ['Bash'], deny: ['WebSearch'], ask: ['Bash(git push:*)'] },
      hooks: { Stop: [] },
    });
    await put('.claude/settings.local.json', { permissions: { deny: ['WebSearch', 'WebFetch'] } });
    await put('Projects/A/.claude/settings.local.json', { permissions: { allow: ['Bash(whoami)'] } });

    await expect(resolveClaudeProjectLaunch(settings, 'a', vault)).resolves.toEqual({
      folder: 'Projects/A',
      workingDirectory: path.join(vault, 'Projects', 'A'),
      referenceFolders: [],
      deny: ['WebSearch', 'WebFetch'],
      ask: ['Bash(git push:*)'],
      localAllow: ['Bash(whoami)'],
      skipsRootHooks: true,
    });
  });

  it('makes the vault folders a project names readable, except excluded ones', async () => {
    await fs.mkdir(path.join(vault, 'Shared'));
    await fs.mkdir(path.join(vault, 'Private', 'Sub'), { recursive: true });
    const named = { projectWorkspaces: [{
      id: 'a',
      workingFolder: 'Projects/A',
      vaultFolders: ['Shared/', 'Shared', 'Private/Sub', 'Gone', 'Projects'],
    }] } as never;

    await expect(resolveClaudeProjectLaunch(named, 'a', vault, ['Private'])).resolves.toMatchObject({
      referenceFolders: [path.join(vault, 'Shared'), path.join(vault, 'Projects')],
    });
  });

  it('needs no settings at the root', async () => {
    await expect(resolveClaudeProjectLaunch(settings, 'a', vault)).resolves
      .toMatchObject({ deny: [], ask: [], skipsRootHooks: false });
  });

  it.each([
    ['unparsable', '{'],
    ['not an object', '[]'],
    ['a deny list that is not one', { permissions: { deny: 'WebSearch' } }],
    ['a rule that is not text', { permissions: { ask: [1] } }],
  ])('refuses to start over root settings that are %s', async (_label, content) => {
    await put('.claude/settings.json', content);

    await expect(resolveClaudeProjectLaunch(settings, 'a', vault)).rejects
      .toThrow(ClaudeLaunchRefusedError);
  });

  it('refuses to start when the folder is gone', async () => {
    await fs.rm(path.join(vault, 'Projects'), { recursive: true });

    await expect(resolveClaudeProjectLaunch(settings, 'a', vault)).rejects
      .toThrow(ProjectLaunchRefusedError);
  });
});
