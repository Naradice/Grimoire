import { spawn } from 'child_process';
import { EventEmitter } from 'events';

import { beginClaudeCliUpdate } from '@/providers/claude/runtime/claudeProcessGate';
import { createCustomSpawnFunction } from '@/providers/claude/runtime/customSpawn';

jest.mock('child_process', () => ({ spawn: jest.fn() }));

const mockSpawn = spawn as unknown as jest.Mock;

function launch(): EventEmitter {
  const child = Object.assign(new EventEmitter(), { stdin: {}, stdout: {}, kill: jest.fn() });
  mockSpawn.mockReturnValueOnce(child);
  createCustomSpawnFunction('/bin')({ command: '/bin/claude', args: [], env: {} } as any);
  return child;
}

describe('claudeProcessGate', () => {
  beforeEach(() => jest.clearAllMocks());

  it('refuses an update until every launched process has closed', () => {
    const first = launch();
    const second = launch();
    expect(beginClaudeCliUpdate()).toBeNull();

    first.emit('close');
    expect(beginClaudeCliUpdate()).toBeNull();

    second.emit('close');
    const release = beginClaudeCliUpdate();
    expect(release).not.toBeNull();
    release?.();
  });

  it('launches nothing while an update runs, and again afterwards', () => {
    const release = beginClaudeCliUpdate();
    expect(release).not.toBeNull();

    expect(() => launch()).toThrow('being updated');
    expect(mockSpawn).not.toHaveBeenCalled();
    expect(beginClaudeCliUpdate()).toBeNull();

    release?.();
    mockSpawn.mockReset();
    launch().emit('close');
    expect(mockSpawn).toHaveBeenCalledTimes(1);
  });
});
