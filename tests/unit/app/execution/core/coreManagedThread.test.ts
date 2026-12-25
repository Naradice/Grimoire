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
    publishRoleChoices: jest.fn(async () => undefined),
    spawnThread: jest.fn(async () => ({ taskId: 'task-1' })),
    reportPersonWrote: jest.fn(async () => undefined),
    createThread: jest.fn(async () => ({})),
    createProject: jest.fn(async () => { throw new Error('exists'); }),
    updateProject: jest.fn(async () => ({})),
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

  it('registers a project by the name a person sees, and renames one Core already has', async () => {
    const client = fakeClient(true);

    await registerManagedThread(client, vault, {
      ...thread, conversationId: 'conv-6', projectId: 'workspace-abc-123', projectName: 'Research',
    });

    expect(client.createProject).toHaveBeenCalledWith({ id: expect.stringMatching(/^project-/), name: 'Research' });
    expect(client.updateProject).toHaveBeenCalledWith(expect.stringMatching(/^project-/), { name: 'Research' });
  });

  it('publishes the roles, the delegation the note allows, and binds the thread to its agent', async () => {
    const client = fakeClient(true);

    const note = await registerManagedThread(client, vault, thread);

    expect(client.publishRoleInstructions).toHaveBeenCalledWith(expect.any(String), expect.stringMatching(/^You manage\.\n\n.*delegate_task.*\(developer\)/));
    expect(client.publishRoleInstructions).toHaveBeenCalledWith(expect.any(String), 'You build.');
    const [, policy] = client.publishRolePolicy.mock.calls[0] as unknown as [string, {
      document: { delegation: { allowed_roles: { role: string; max: number }[] } };
    }];
    expect(policy.document.delegation.allowed_roles).toEqual([{ role: expect.stringMatching(/^role-/), max: 2 }]);
    expect(client.bindThreadAgent).toHaveBeenCalledWith(thread.threadId, expect.stringMatching(/^agent-/));
    expect(note).toContain('(developer)');
    expect(isRegisteredManagedThread('conv-1')).toBe(true);
  });

  it('allows delegating to a registered external agent the note names, and no other', async () => {
    NOTES['roles/outward.md'] = '---\nspawn:\n  - role: a2a:helper\n    max: 3\n  - role: a2a:unknown\n---\nYou ask around.';
    const client = fakeClient(true);
    (client as CoreManagedClient).getRemoteAgents = jest.fn(async () => [
      { name: 'helper', agentId: 'agent-a2a-remote-1', roleId: 'role-a2a-remote-1', cardUrl: '', endpointUrl: '' },
    ]);

    const note = await registerManagedThread(client, vault, { ...thread, conversationId: 'conv-3', rolePath: 'roles/outward.md' });

    const [, policy] = client.publishRolePolicy.mock.calls[0] as unknown as [string, {
      document: { delegation: { allowed_roles: unknown[] } };
    }];
    expect(policy.document.delegation.allowed_roles).toEqual([{ role: 'role-a2a-remote-1', max: 3 }]);
    expect(note).toContain('agent-a2a-remote-1 (helper, external agent)');
    expect(note).not.toContain('unknown');
    // Core made the agent and its role when the person registered it.
    expect(client.createAgent).toHaveBeenCalledTimes(1);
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

  it('publishes what a delegation may name with each role the note allows', async () => {
    const client = fakeClient(true);
    const delegateChoices = [{
      provider: 'codex', execution: { providerId: 'codex', permissionMode: 'approval_required' as const }, models: [],
    }];

    await registerManagedThread(client, vault, { ...thread, conversationId: 'conv-5', delegateChoices });

    expect(client.publishRoleChoices).toHaveBeenCalledWith(expect.stringMatching(/^role-/), delegateChoices);
  });

  it('tells the thread when Core refuses the registration, instead of leaving it without tools unsaid', async () => {
    const client = fakeClient(true);
    client.publishRoleInstructions.mockRejectedValueOnce(new Error('invalid instructions'));
    const onFailure = jest.fn();

    const note = await registerManagedThread(client, vault, { ...thread, conversationId: 'conv-4' }, onFailure);

    expect(note).toContain('invalid instructions');
    expect(note).toContain('Tell the person');
    expect(onFailure).toHaveBeenCalled();
    expect(isRegisteredManagedThread('conv-4')).toBe(false);
  });

  it('registers a shadowed thread without telling it to delegate through Core', async () => {
    const client = fakeClient(false, true);

    await expect(registerManagedThread(client, vault, { ...thread, conversationId: 'conv-3' })).resolves.toBeNull();

    expect(client.bindThreadAgent).toHaveBeenCalled();
  });

  it('publishes the policy of every role it can reach, with its handoff and synchronization', async () => {
    const notes: Record<string, string> = {
      'roles/pm.md': '---\nspawn:\n  - role: roles/developer.md\ngroup_sync: any\nwake_debounce_ms: 2000\n---\nYou manage.',
      'roles/developer.md': '---\nhandoff_to: roles/qa\nhandoff_brief: Test it.\n---\nYou build.',
      'roles/qa.md': '---\nspawn:\n  - role: roles/developer.md\n---\nYou test.',
    };
    const vaultOf = {
      getFileByPath: (path: string) => (path in notes ? { path } : null),
      cachedRead: async (file: { path: string }) => notes[file.path],
    } as never;
    const client = fakeClient(true);

    await registerManagedThread(client, vaultOf, thread);

    const published = client.publishRolePolicy.mock.calls as unknown as [string, {
      sourcePath: string;
      document: Record<string, unknown> & { delegation: { allowed_roles: unknown[] } };
    }][];
    expect(published.map(([, policy]) => policy.sourcePath))
      .toEqual(['roles/pm.md', 'roles/developer.md', 'roles/qa.md']);
    const [[, pm], [developerRole, developer], [qaRole]] = published;
    expect(pm.document).toMatchObject({ synchronization: { default: 'any' }, wake: { debounce_ms: 2000 } });
    expect(developer.document.routing).toEqual({ on_complete: { assigneeRole: qaRole, instruction: 'Test it.' } });
    expect(developer.document.delegation.allowed_roles).toEqual([{ role: qaRole, max: 1 }]);
    const words = client.publishRoleInstructions.mock.calls as unknown as [string, string][];
    expect(words.filter(([roleId]) => roleId === developerRole)).toEqual([[developerRole, expect.stringContaining('(qa)')]]);
  });
});
