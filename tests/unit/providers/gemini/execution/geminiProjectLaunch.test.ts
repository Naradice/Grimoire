import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { placeGeminiTurn } from '@/providers/gemini/execution/geminiProjectLaunch';
import { ProjectLaunchRefusedError } from '@/providers/shared/projectFolder';

describe('placeGeminiTurn', () => {
  let vault: string;
  const settings = { projectWorkspaces: [{ id: 'p1', workingFolder: 'Projects/api' }] } as never;

  beforeEach(() => {
    vault = mkdtempSync(join(tmpdir(), 'grimoire-gemini-place-'));
    mkdirSync(join(vault, 'Projects', 'api'), { recursive: true });
    mkdirSync(join(vault, '.gemini'));
  });

  afterEach(() => rmSync(vault, { force: true, recursive: true }));

  const fresh = { projectId: 'p1', resuming: false };

  it('opens a new session in the project folder', async () => {
    await expect(placeGeminiTurn(settings, fresh, vault)).resolves.toEqual({
      folder: 'Projects/api',
      workingDirectory: join(vault, 'Projects', 'api'),
      vaultPath: vault,
      includedFolders: [],
    });
  });

  it('includes the whole vault only where its root has instructions', async () => {
    writeFileSync(join(vault, 'GEMINI.md'), '# rules');

    await expect(placeGeminiTurn(settings, fresh, vault))
      .resolves.toMatchObject({ includedFolders: [vault] });
  });

  it('includes the vault folders the project names, leaving out excluded and missing ones', async () => {
    mkdirSync(join(vault, 'Shared'));
    mkdirSync(join(vault, 'Private'));
    const withFolders = { projectWorkspaces: [{
      id: 'p1',
      workingFolder: 'Projects/api',
      vaultFolders: ['Shared', 'Private', 'Gone', 'Projects/api', '../outside', 'a,b'],
    }] } as never;

    await expect(placeGeminiTurn(withFolders, fresh, vault, ['Private']))
      .resolves.toMatchObject({ includedFolders: [join(vault, 'Shared')] });
  });

  it('keeps a session saved at the vault root at the vault root', async () => {
    // The CLI cannot load it from anywhere else.
    await expect(placeGeminiTurn(settings, { projectId: 'p1', resuming: true }, vault))
      .resolves.toBeNull();
  });

  it('returns a resumed session to the folder it was opened in', async () => {
    mkdirSync(join(vault, 'Old'));

    await expect(placeGeminiTurn(settings, { ...fresh, resuming: true, sessionFolder: 'Old' }, vault))
      .resolves.toMatchObject({ folder: 'Old' });
  });

  it('uses the project folder where the saved one is gone', async () => {
    await expect(placeGeminiTurn(settings, { ...fresh, resuming: true, sessionFolder: 'Gone' }, vault))
      .resolves.toMatchObject({ folder: 'Projects/api' });
  });

  it.each([
    ['a restricted tool list', '.gemini/settings.json', '{ "tools": { "exclude": ["run_shell_command"] } }'],
    ['a settings file it cannot read', '.gemini/settings.json', '{ not json'],
    ['an ignore file with rules', '.geminiignore', '# private\ncreds/\n'],
  ])('refuses the folder where the vault root has %s', async (_name, file, content) => {
    writeFileSync(join(vault, file), content);

    await expect(placeGeminiTurn(settings, fresh, vault)).rejects.toThrow(ProjectLaunchRefusedError);
  });

  it('starts where the vault root restricts nothing, comments and all', async () => {
    writeFileSync(join(vault, '.gemini/settings.json'),
      '{\n // theme only\n "ui": { "theme": "http://x//y" } /* done */\n}');
    writeFileSync(join(vault, '.geminiignore'), '# nothing yet\n');

    await expect(placeGeminiTurn(settings, fresh, vault)).resolves.not.toBeNull();
  });

  it('does not look at the vault root rules for a chat outside any project', async () => {
    writeFileSync(join(vault, '.geminiignore'), 'creds/\n');

    await expect(placeGeminiTurn(settings, { resuming: false }, vault)).resolves.toBeNull();
  });
});
