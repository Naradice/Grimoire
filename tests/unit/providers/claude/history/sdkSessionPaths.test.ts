import * as fs from 'node:fs/promises';
import * as os from 'node:os';
import * as path from 'node:path';

import * as fsPromises from 'fs/promises';

import {
  encodeVaultPathForSDK,
  getSDKSessionPath,
  locateSDKSessions,
} from '@/providers/claude/history/sdkSessionPaths';
import { ClaudeSubagentRecordReader } from '@/providers/claude/history/sdkSubagentRecords';

// Counted, not changed: every directory read still reaches the real file system.
jest.mock('fs/promises', () => {
  const actual = jest.requireActual<typeof fsPromises>('fs/promises');
  return { ...actual, readdir: jest.fn(actual.readdir) };
});

/** Paths differ only in case on Windows; elsewhere they are different paths. */
const describeOnWindows = process.platform === 'win32' ? describe : describe.skip;

describe('sdkSessionPaths', () => {
  let tempDir: string;

  /** The plural is what production calls; the singular wrapper had no caller. */
  async function locateOne(vaultPath: string, sessionId: string): Promise<unknown> {
    return (await locateSDKSessions(vaultPath, [sessionId], {
      environment: { CLAUDE_CONFIG_DIR: tempDir },
    })).get(sessionId) ?? { availability: 'unknown' };
  }

  beforeEach(async () => {
    tempDir = await fs.mkdtemp(path.join(os.tmpdir(), 'grimoire-claude-sessions-'));
  });

  afterEach(async () => {
    await fs.rm(tempDir, { force: true, recursive: true });
  });

  async function writeSession(folder: string, sessionId: string): Promise<string> {
    const sessionPath = path.join(tempDir, 'projects', folder, `${sessionId}.jsonl`);
    await fs.mkdir(path.dirname(sessionPath), { recursive: true });
    await fs.writeFile(sessionPath, '{}\n', 'utf8');
    return sessionPath;
  }

  function countDirectoryReads(): jest.Mock {
    const readdir = fsPromises.readdir as unknown as jest.Mock;
    readdir.mockClear();
    return readdir;
  }

  it('uses CLAUDE_CONFIG_DIR for the expected project path', () => {
    expect(getSDKSessionPath('/vault', 'session-1', {
      environment: { CLAUDE_CONFIG_DIR: tempDir },
    })).toBe(path.join(
      tempDir,
      'projects',
      encodeVaultPathForSDK('/vault'),
      'session-1.jsonl',
    ));
  });

  it('finds a session relocated under another Claude project directory', async () => {
    const relocatedPath = path.join(tempDir, 'projects', 'older-project', 'session-1.jsonl');
    await fs.mkdir(path.dirname(relocatedPath), { recursive: true });
    await fs.writeFile(relocatedPath, '{}\n', 'utf8');

    await expect(locateOne('/current/vault', 'session-1')).resolves.toEqual({
      availability: 'relocated',
      sessionPath: relocatedPath,
    });
  });

  it('reports unknown for unsafe session identifiers without scanning', async () => {
    await expect(locateOne('/vault', '../session')).resolves.toEqual({ availability: 'unknown' });
  });
  describe('remembering where sessions were found', () => {
    it('does not walk every project again once a session has been found', async () => {
      const first = await writeSession('project-a', 'session-1');
      const second = await writeSession(path.join('project-b', 'nested'), 'session-2');
      for (let i = 0; i < 5; i += 1) {
        await fs.mkdir(path.join(tempDir, 'projects', `other-${i}`), { recursive: true });
      }

      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: first });

      const reads = countDirectoryReads();
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: first });
      // A second tab's session is answered from the same single walk.
      await expect(locateOne('/current/vault', 'session-2'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: second });
      expect(reads).not.toHaveBeenCalled();
    });

    it('looks again and remembers the new place when a session has moved', async () => {
      const oldPath = await writeSession('project-a', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: oldPath });

      await fs.rm(oldPath);
      const newPath = await writeSession('project-c', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: newPath });

      const reads = countDirectoryReads();
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: newPath });
      expect(reads).not.toHaveBeenCalled();
    });

    it('reports a deleted session as missing rather than its old place', async () => {
      const oldPath = await writeSession('project-a', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: oldPath });

      await fs.rm(oldPath);
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'missing' });
    });

    it('finds a session created after the projects were first walked', async () => {
      await writeSession('project-a', 'session-1');
      await locateOne('/current/vault', 'session-1');

      const later = await writeSession('project-new', 'session-2');
      await expect(locateOne('/current/vault', 'session-2'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: later });
    });

    it('still answers a session under the vault root directly, without walking', async () => {
      const vaultPath = '/current/vault';
      const direct = await writeSession(encodeVaultPathForSDK(vaultPath), 'session-1');
      await writeSession('project-a', 'session-2');

      const reads = countDirectoryReads();
      await expect(locateOne(vaultPath, 'session-1'))
        .resolves.toEqual({ availability: 'available', sessionPath: direct });
      expect(reads).not.toHaveBeenCalled();
    });

    it('still finds the sub agent records of a remembered session', async () => {
      const sessionId = '11111111-2222-3333-4444-555555555555';
      await writeSession('project-a', sessionId);
      const agents = path.join(tempDir, 'projects', 'project-a', sessionId, 'subagents');
      await fs.mkdir(agents, { recursive: true });
      await fs.writeFile(path.join(agents, 'agent-a1.jsonl'), JSON.stringify({
        type: 'assistant',
        timestamp: '2026-12-05T13:00:01.000Z',
        message: { role: 'assistant', content: [{ type: 'text', text: 'Done.' }] },
      }));
      const context = { environment: { CLAUDE_CONFIG_DIR: tempDir }, vaultPath: '/current/vault' };

      await locateOne('/current/vault', sessionId);
      const reads = countDirectoryReads();
      const listed = await new ClaudeSubagentRecordReader().list('/current/vault', [sessionId], context);

      expect(listed.records.map(record => record.lastText)).toEqual(['Done.']);
      // Only the sub agent folder itself is read; the projects are not walked again.
      expect(reads.mock.calls.map(call => call[0])).toEqual([agents]);
    });
  });

  describe('a remembered place that is no longer an ordinary file', () => {
    /**
     * Replaces a transcript with a link that leads out of the projects folder.
     * A file symlink on Windows needs Developer Mode or admin rights (EPERM);
     * there a directory junction stands in, which is also a link and also
     * followed by `access`.
     */
    async function replaceWithOutsideLink(sessionPath: string): Promise<void> {
      const outsideDir = path.join(tempDir, 'outside');
      const outsideFile = path.join(outsideDir, 'secret.jsonl');
      await fs.mkdir(outsideDir, { recursive: true });
      await fs.writeFile(outsideFile, '{}\n', 'utf8');
      await fs.rm(sessionPath);
      try {
        await fs.symlink(outsideFile, sessionPath, 'file');
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code !== 'EPERM') throw error;
        await fs.symlink(outsideDir, sessionPath, 'junction');
      }
      expect((await fs.lstat(sessionPath)).isSymbolicLink()).toBe(true);
    }

    async function replaceWithDirectory(sessionPath: string): Promise<void> {
      await fs.rm(sessionPath);
      await fs.mkdir(sessionPath);
    }

    it('does not return a remembered session that became a link out of the projects', async () => {
      const sessionPath = await writeSession('project-a', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath });

      await replaceWithOutsideLink(sessionPath);
      const location = await locateOne('/current/vault', 'session-1') as { availability: string; sessionPath?: string };
      expect(location.sessionPath).toBeUndefined();
      expect(location.availability).not.toBe('relocated');
    });

    it('does not return a remembered session that became a directory', async () => {
      const sessionPath = await writeSession('project-a', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath });

      await replaceWithDirectory(sessionPath);
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'missing' });
    });

    it('forgets the link and finds the session again where it really is', async () => {
      const oldPath = await writeSession('project-a', 'session-1');
      await locateOne('/current/vault', 'session-1');

      await replaceWithOutsideLink(oldPath);
      const newPath = await writeSession('project-c', 'session-1');
      // The walk skips the link and meets the ordinary file.
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath: newPath });
    });

    it('does not return a session from an earlier walk that became a link', async () => {
      await writeSession('project-a', 'session-1');
      const second = await writeSession('project-b', 'session-2');
      // This walk also notes session-2, which is not asked about yet.
      await locateOne('/current/vault', 'session-1');

      await replaceWithOutsideLink(second);
      const location = await locateOne('/current/vault', 'session-2') as { availability: string; sessionPath?: string };
      expect(location.sessionPath).toBeUndefined();
      expect(location.availability).not.toBe('relocated');
    });

    it('does not return a session from an earlier walk that became a directory', async () => {
      await writeSession('project-a', 'session-1');
      const second = await writeSession('project-b', 'session-2');
      await locateOne('/current/vault', 'session-1');

      await replaceWithDirectory(second);
      await expect(locateOne('/current/vault', 'session-2'))
        .resolves.toEqual({ availability: 'missing' });
    });
  });

  describe('a remembered place whose folder became a link', () => {
    /**
     * Replaces the folder holding a transcript with a link to a folder outside
     * the projects that holds a file of the same name. Checking the file alone
     * (`lstat`) sees an ordinary file; only its real place shows it is outside.
     * A directory symlink needs Developer Mode on Windows, so a junction is used.
     */
    async function replaceFolderWithOutsideLink(sessionPath: string): Promise<string> {
      const outsideDir = path.join(tempDir, 'outside-project');
      const outsideFile = path.join(outsideDir, path.basename(sessionPath));
      await fs.mkdir(outsideDir, { recursive: true });
      await fs.writeFile(outsideFile, '{"outside":true}\n', 'utf8');
      const folder = path.dirname(sessionPath);
      await fs.rm(folder, { recursive: true });
      await fs.symlink(outsideDir, folder, process.platform === 'win32' ? 'junction' : 'dir');
      expect((await fs.lstat(folder)).isSymbolicLink()).toBe(true);
      expect((await fs.lstat(sessionPath)).isFile()).toBe(true);
      return outsideFile;
    }

    it('does not return a remembered session whose folder became a link out of the projects', async () => {
      const sessionPath = await writeSession('project-a', 'session-1');
      await expect(locateOne('/current/vault', 'session-1'))
        .resolves.toEqual({ availability: 'relocated', sessionPath });

      await replaceFolderWithOutsideLink(sessionPath);
      const location = await locateOne('/current/vault', 'session-1') as { availability: string; sessionPath?: string };
      expect(location.sessionPath).toBeUndefined();
      expect(location.availability).not.toBe('relocated');
    });

    it('does not return a session from an earlier walk whose folder became a link', async () => {
      await writeSession('project-a', 'session-1');
      const second = await writeSession('project-b', 'session-2');
      // This walk also notes session-2, which is not asked about yet.
      await locateOne('/current/vault', 'session-1');

      await replaceFolderWithOutsideLink(second);
      const location = await locateOne('/current/vault', 'session-2') as { availability: string; sessionPath?: string };
      expect(location.sessionPath).toBeUndefined();
      expect(location.availability).not.toBe('relocated');
    });

    describeOnWindows('on Windows', () => {
      it('still remembers sessions when the config folder is written in another case', async () => {
        await writeSession('project-a', 'session-1');
        const context = { environment: { CLAUDE_CONFIG_DIR: tempDir.toUpperCase() } };
        const sessionPath = path.join(tempDir.toUpperCase(), 'projects', 'project-a', 'session-1.jsonl');

        await expect(locateSDKSessions('/current/vault', ['session-1'], context))
          .resolves.toEqual(new Map([['session-1', { availability: 'relocated', sessionPath }]]));
        const reads = countDirectoryReads();
        await expect(locateSDKSessions('/current/vault', ['session-1'], context))
          .resolves.toEqual(new Map([['session-1', { availability: 'relocated', sessionPath }]]));
        expect(reads).not.toHaveBeenCalled();
      });
    });

    it('still remembers sessions when the config folder itself is reached through a link', async () => {
      const realConfig = tempDir;
      const linkedConfig = path.join(os.tmpdir(), `${path.basename(tempDir)}-link`);
      await fs.symlink(realConfig, linkedConfig, process.platform === 'win32' ? 'junction' : 'dir');
      try {
        const sessionPath = path.join(linkedConfig, 'projects', 'project-a', 'session-1.jsonl');
        await writeSession('project-a', 'session-1');
        const context = { environment: { CLAUDE_CONFIG_DIR: linkedConfig } };

        await expect(locateSDKSessions('/current/vault', ['session-1'], context))
          .resolves.toEqual(new Map([['session-1', { availability: 'relocated', sessionPath }]]));
        const reads = countDirectoryReads();
        await expect(locateSDKSessions('/current/vault', ['session-1'], context))
          .resolves.toEqual(new Map([['session-1', { availability: 'relocated', sessionPath }]]));
        expect(reads).not.toHaveBeenCalled();
      } finally {
        await fs.unlink(linkedConfig).catch(() => fs.rmdir(linkedConfig));
      }
    });
  });
});
