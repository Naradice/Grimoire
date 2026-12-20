import '@/providers';

import GrimoirePlugin from '@/main';

/** The tab of a delegated task opens on what the delegation chose. */
function setup() {
  const plugin = new GrimoirePlugin({ workspace: { getLeavesOfType: () => [] } } as never, {} as never);
  const create = jest.spyOn(plugin, 'createConversation')
    .mockImplementation(async options => ({ id: options!.id } as never));
  jest.spyOn(plugin, 'updateConversation').mockResolvedValue(undefined);
  const open = (task: Record<string, unknown>) => (plugin as any).createTaskConversation('conv-a2a-1', {
    threadId: 't', runId: 'r', providerId: 'codex', name: 'Developer', ...task,
  });
  return { create, open };
}

test('takes the provider, model and reasoning of the task', async () => {
  const { create, open } = setup();

  await expect(open({ model: 'gpt-x', reasoning: 'high' })).resolves.toBe(true);

  expect(create).toHaveBeenCalledWith(expect.objectContaining({
    providerId: 'codex', model: 'gpt-x', reasoning: 'high',
  }));
});

test('leaves the model to the provider where the delegation named none', async () => {
  const { create, open } = setup();

  await open({ model: null, reasoning: null });

  expect(create.mock.calls[0][0]).not.toHaveProperty('model');
  expect(create.mock.calls[0][0]).not.toHaveProperty('reasoning');
});
