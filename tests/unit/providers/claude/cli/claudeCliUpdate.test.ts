import { execFile } from 'child_process';
import { requestUrl } from 'obsidian';

import {
  getClaudeCliVersionStatus,
  isClaudeCliUpdating,
  isNewerClaudeCliVersion,
  updateClaudeCli,
} from '@/providers/claude/cli/claudeCliUpdate';
import { assertClaudeCliNotUpdating, trackClaudeProcess } from '@/providers/claude/runtime/claudeProcessGate';

jest.mock('child_process', () => ({ execFile: jest.fn() }));
jest.mock('obsidian', () => ({ requestUrl: jest.fn() }));

const mockExecFile = execFile as unknown as jest.Mock;
const mockRequestUrl = requestUrl as unknown as jest.Mock;

type ExecCallback = (error: Error | null, stdout: string, stderr: string) => void;

/** Answers `--version` from a queue and lets every other command succeed or fail. */
function answerCli(versions: string[], updateError: Error | null = null): void {
  mockExecFile.mockImplementation((_file: string, args: string[], _options: unknown, done: ExecCallback) => {
    if (args[args.length - 1] === '--version') {
      done(null, `${versions.shift() ?? ''} (Claude Code)\n`, '');
    } else {
      done(updateError, '', '');
    }
  });
}

function createPlugin(cliPath: string | null = '/bin/claude'): any {
  return {
    getResolvedProviderCliPath: () => cliPath,
    getActiveEnvironmentVariables: () => '',
  };
}

describe('claudeCliUpdate', () => {
  beforeEach(() => {
    jest.clearAllMocks();
    mockRequestUrl.mockResolvedValue({ status: 200, json: { version: '2.1.358' } });
  });

  it('compares versions by number, not by text', () => {
    expect(isNewerClaudeCliVersion('2.1.100', '2.1.99')).toBe(true);
    expect(isNewerClaudeCliVersion('2.2.0', '2.1.999')).toBe(true);
    expect(isNewerClaudeCliVersion('2.1.353', '2.1.353')).toBe(false);
    expect(isNewerClaudeCliVersion('2.1.352', '2.1.353')).toBe(false);
  });

  it('reports the installed version and the published one', async () => {
    answerCli(['2.1.353']);

    await expect(getClaudeCliVersionStatus(createPlugin())).resolves.toEqual({
      cliPath: '/bin/claude',
      installed: '2.1.353',
      latest: '2.1.358',
      updateAvailable: true,
    });
  });

  it('keeps the installed version when the registry cannot be reached', async () => {
    answerCli(['2.1.353']);
    mockRequestUrl.mockRejectedValue(new Error('offline'));

    await expect(getClaudeCliVersionStatus(createPlugin())).resolves.toEqual({
      cliPath: '/bin/claude',
      installed: '2.1.353',
      latest: null,
      updateAvailable: false,
    });
  });

  it('reports nothing when there is no CLI', async () => {
    await expect(getClaudeCliVersionStatus(createPlugin(null))).resolves.toBeNull();
    expect(mockExecFile).not.toHaveBeenCalled();
    expect(mockRequestUrl).not.toHaveBeenCalled();
  });

  it('runs the CLI update command and reports the version it moved to', async () => {
    answerCli(['2.1.353', '2.1.358']);

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toEqual({
      outcome: 'updated',
      version: '2.1.358',
    });
    expect(mockExecFile.mock.calls[1][1]).toEqual(['update']);
  });

  it('does not claim an update that left the version where it was', async () => {
    answerCli(['2.1.353', '2.1.353']);

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toEqual({
      outcome: 'unchanged',
      version: '2.1.353',
    });
  });

  it('reports a failing update command', async () => {
    answerCli(['2.1.353', '2.1.353'], new Error('denied'));

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toEqual({
      outcome: 'failed',
      version: '2.1.353',
    });
  });

  it.each([
    ['a downgrade', ['2.1.358', '2.1.353'], 'unchanged'],
    ['an unknown version before', ['', '2.1.358'], 'failed'],
    ['an unknown version after', ['2.1.353', ''], 'failed'],
  ])('does not call %s an update', async (_case, versions, outcome) => {
    answerCli([...versions]);

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome });
  });

  it('counts a newer version even when the update command exits with an error', async () => {
    answerCli(['2.1.353', '2.1.358'], new Error('exit 1'));

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'updated' });
  });

  it('does not update another CLI than the one that was shown', async () => {
    await expect(updateClaudeCli(createPlugin('/other/claude'), '/bin/claude'))
      .resolves.toMatchObject({ outcome: 'changed' });
    expect(mockExecFile).not.toHaveBeenCalled();
  });

  it('keeps one target when the setting changes during the update', async () => {
    const paths = ['/bin/claude', '/other/claude'];
    const plugin = createPlugin();
    plugin.getResolvedProviderCliPath = () => paths.shift();
    answerCli(['2.1.353', '2.1.358']);

    await updateClaudeCli(plugin, '/bin/claude');

    expect(mockExecFile.mock.calls.map(call => call[0])).toEqual(['/bin/claude', '/bin/claude', '/bin/claude']);
  });

  it('runs one update at a time, and another after a failure', async () => {
    answerCli(['2.1.353', '2.1.353', '2.1.353', '2.1.358'], new Error('denied'));

    const first = updateClaudeCli(createPlugin(), '/bin/claude');
    expect(isClaudeCliUpdating()).toBe(true);
    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'busy' });
    await expect(first).resolves.toMatchObject({ outcome: 'failed' });

    expect(isClaudeCliUpdating()).toBe(false);
    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'updated' });
  });

  it('does not update while a launched process is alive', async () => {
    let close = (): void => {};
    trackClaudeProcess({ once: (_event, listener) => { close = listener; } });

    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'running' });
    expect(mockExecFile).not.toHaveBeenCalled();
    close();
  });

  it('blocks launches from the moment it is admitted until it ends', async () => {
    const pending: ExecCallback[] = [];
    mockExecFile.mockImplementation((_file: string, _args: string[], _options: unknown, done: ExecCallback) => {
      pending.push(done);
    });
    const answer = async (stdout: string): Promise<void> => {
      pending.shift()?.(null, stdout, '');
      await new Promise<void>((resolve) => setImmediate(resolve));
    };

    const update = updateClaudeCli(createPlugin(), '/bin/claude');
    expect(() => assertClaudeCliNotUpdating()).toThrow();
    await answer('2.1.353');
    expect(() => assertClaudeCliNotUpdating()).toThrow();
    await answer('');
    await answer('2.1.358');

    await expect(update).resolves.toMatchObject({ outcome: 'updated' });
    expect(() => assertClaudeCliNotUpdating()).not.toThrow();
  });

  it('asks again just before replacing the CLI', async () => {
    answerCli(['2.1.353']);

    await expect(updateClaudeCli(createPlugin(), '/bin/claude', () => false))
      .resolves.toMatchObject({ outcome: 'running' });
    expect(mockExecFile).toHaveBeenCalledTimes(1);
    expect(isClaudeCliUpdating()).toBe(false);
  });

  it('does not admit an update while a version check is running', async () => {
    let finish: ExecCallback = () => {};
    mockExecFile.mockImplementationOnce((_file: string, _args: string[], _options: unknown, done: ExecCallback) => {
      finish = done;
    });

    const status = getClaudeCliVersionStatus(createPlugin());
    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'running' });
    expect(mockExecFile).toHaveBeenCalledTimes(1);

    finish(null, '2.1.353', '');
    await status;
    answerCli(['2.1.353', '2.1.358']);
    await expect(updateClaudeCli(createPlugin(), '/bin/claude')).resolves.toMatchObject({ outcome: 'updated' });
  });

  it('does not check the version while an update is running', async () => {
    let finish: ExecCallback = () => {};
    mockExecFile.mockImplementationOnce((_file: string, _args: string[], _options: unknown, done: ExecCallback) => {
      finish = done;
    });

    const update = updateClaudeCli(createPlugin(), '/bin/claude');
    await expect(getClaudeCliVersionStatus(createPlugin())).resolves.toBeNull();
    expect(mockExecFile).toHaveBeenCalledTimes(1);

    answerCli(['2.1.358']);
    finish(null, '2.1.353', '');
    await expect(update).resolves.toMatchObject({ outcome: 'updated' });
  });
});
