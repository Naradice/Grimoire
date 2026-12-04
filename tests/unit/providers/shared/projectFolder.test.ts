import * as fs from 'fs/promises';
import * as os from 'os';
import * as path from 'path';

import { ProjectLaunchRefusedError, resolveProjectFolder } from '@/providers/shared/projectFolder';

describe('resolveProjectFolder', () => {
  let vault: string;
  const settings = {
    projectWorkspaces: [
      { id: 'a', name: 'A', workingFolder: 'Projects/A' },
      { id: 'plain', name: 'Plain' },
      { id: 'gone', name: 'Gone', workingFolder: 'Projects/Gone' },
      { id: 'out', name: 'Out', workingFolder: '../outside' },
    ],
  } as never;

  beforeEach(async () => {
    vault = await fs.mkdtemp(path.join(os.tmpdir(), 'grimoire-project-folder-'));
    await fs.mkdir(path.join(vault, 'Projects', 'A'), { recursive: true });
  });

  afterEach(async () => {
    await fs.rm(vault, { recursive: true, force: true });
  });

  it('answers the folder of a project that has one', async () => {
    await expect(resolveProjectFolder(settings, 'a', vault, 'Codex')).resolves.toEqual({
      folder: 'Projects/A',
      workingDirectory: path.join(vault, 'Projects', 'A'),
    });
  });

  it.each([undefined, null, '', 'plain', 'deleted'])(
    'runs %p at the vault root',
    async projectId => {
      await expect(resolveProjectFolder(settings, projectId, vault, 'Codex')).resolves.toBeNull();
    },
  );

  it.each(['gone', 'out'])('refuses %p, naming the agent that was not started', async projectId => {
    const refusal = resolveProjectFolder(settings, projectId, vault, 'Codex');
    await expect(refusal).rejects.toThrow(ProjectLaunchRefusedError);
    await expect(resolveProjectFolder(settings, projectId, vault, 'Codex')).rejects.toThrow('Codex');
  });
});
