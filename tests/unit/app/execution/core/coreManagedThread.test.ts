import {
  type CoreManagedClient,
  isRegisteredManagedThread,
  registerManagedThread,
} from '@/app/execution/core/coreManagedThread';

const NOTES: Record<string, string> = {
  'roles/pm.md': '---\nspawn:\n  - role: roles/developer.md\n    max: 2\n---\nYou manage.',
  'roles/developer.md': 'You build.',
};

const vault = {
  getFileByPath: (path: string) => (path in NOTES ? { path } : null),
  cachedRead: async (file: { path: string }) => NOTES[file.path],
} as never;

function fakeClient(enabled: boolean, shadow = false) {
  const client = {
    getA2aSettings: jest.fn(async () => ({ enabled, shadow, allowFullAccess: false })),
    publishRoleExecution: jest.fn(async () => undefined),
    spawnThread: jest.fn(async () => ({ taskId: 'task-1' })),
    reportPersonWrote: jest.fn(async () => undefined),
    createThread: jest.fn(async () => ({})),
    createProject: jest.fn(async () => { throw new Error('exists'); }),
    createRole: jest.fn(async () => ({})),
    createAgent: jest.fn(async () => ({})),
    updateAgent: jest.fn(async () => ({})),
    publishRolePolicy: jest.fn(async () => undefined),
    publishRoleInstructions: jest.fn(async () => undefined),
    bindThreadAgent: jest.fn(async () => undefined),
    getThreadManaged: jest.fn(async () => ({ managed: false })),
  };
  return client as typeof client & CoreManagedClient;
}

const thread = {
  threadId: 'chat-conversation-conv-1',
  conversationId: 'conv-1',
  projectId: undefined,
  rolePath: 'roles/pm.md',
};

describe('registerManagedThread', () => {
  it('tells Core nothing while managed tasks are off', async () => {
    const client = fakeClient(false);

    await expect(registerManagedThread(client, vault, thread)).resolves.toBeNull();

    expect(client.createRole).not.toHaveBeenCalled();
    expect(client.bindThreadAgent).not.toHaveBeenCalled();
    expect(isRegisteredManagedThread('conv-1')).toBe(false);
  });

  it('publishes the roles, the delegation the note allows, and binds the thread to its agent', async () => {
    const client = fakeClient(true);

    const note = await registerManagedThread(client, vault, thread);

    expect(client.publishRoleInstructions).toHaveBeenCalledWith(expect.any(String), 'You manage.');
    expect(client.publishRoleInstructions).toHaveBeenCalledWith(expect.any(String), 'You build.');
    const [, policy] = client.publishRolePolicy.mock.calls[0] as unknown as [string, {
      document: { delegation: { allowed_roles: { role: string; max: number }[] } };
    }];
    expect(policy.document.delegation.allowed_roles).toEqual([{ role: expect.stringMatching(/^role-/), max: 2 }]);
    expect(client.bindThreadAgent).toHaveBeenCalledWith(thread.threadId, expect.stringMatching(/^agent-/));
    expect(note).toContain('(developer)');
    expect(isRegisteredManagedThread('conv-1')).toBe(true);
  });

  it('gives the same conversation and role the same identities every time', async () => {
    const first = fakeClient(true);
    const second = fakeClient(true);

    await registerManagedThread(first, vault, thread);
    await registerManagedThread(second, vault, thread);

    expect(second.bindThreadAgent.mock.calls).toEqual(first.bindThreadAgent.mock.calls);
    expect(second.createAgent.mock.calls).toEqual(first.createAgent.mock.calls);
  });

  it('publishes every limit the note states, and how a delegated role is run', async () => {
    NOTES['roles/limited.md'] = '---\nspawn:\n  - role: roles/developer.md\nspawn_budget: 3\nspawn_max_usage: 90\n---\nYou lead.';
    const client = fakeClient(true);
    const delegateExecution = { providerId: 'claude', permissionMode: 'approval_required' as const };

    await registerManagedThread(client, vault, {
      ...thread, conversationId: 'conv-2', rolePath: 'roles/limited.md', delegateExecution,
    });

    const [, policy] = client.publishRolePolicy.mock.calls[0] as unknown as [string, {
      document: { execution: Record<string, number> };
    }];
    expect(policy.document.execution).toEqual({ spawn_budget: 3, max_usage: 90 });
    expect(client.publishRoleExecution).toHaveBeenCalledWith(expect.stringMatching(/^role-/), delegateExecution);
  });

  it('registers a shadowed thread without telling it to delegate through Core', async () => {
    const client = fakeClient(false, true);

    await expect(registerManagedThread(client, vault, { ...thread, conversationId: 'conv-3' })).resolves.toBeNull();

    expect(client.bindThreadAgent).toHaveBeenCalled();
  });
});
