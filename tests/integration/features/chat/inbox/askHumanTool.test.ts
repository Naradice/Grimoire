import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { InboxStore } from '@/core/inbox/InboxStore';
import type { GrimoireSettings } from '@/core/types/settings';
import { childInboxReaderFor, humanAskerFor } from '@/features/chat/inbox/registerInboxItem';
import { ClaudeExecutionRequests } from '@/providers/claude/execution/ClaudeExecutionRequests';
import type { QueryOptionsContext } from '@/providers/claude/runtime/ClaudeQueryOptionsBuilder';

interface FakeTool {
  name: string;
  handler: (args: Record<string, unknown>) => Promise<{ content: { text: string }[]; isError?: boolean }>;
}

function claudeContext(): QueryOptionsContext {
  return {
    vaultPath: '/vault',
    cliPath: '/mock/claude',
    settings: {
      permissions: [],
      permissionMode: 'normal',
      systemPrompt: '',
      model: 'claude-sonnet-4-5',
      thinkingBudget: 'off',
      excludedTags: [],
      excludedFolders: [],
      environmentVariables: '',
      providerConfigs: { claude: { loadUserSettings: false } },
      envSnippets: [],
      claudeCliPath: '',
      enableChrome: false,
    } as unknown as GrimoireSettings,
    customEnv: {},
    enhancedPath: '/usr/bin',
    mcpManager: {
      getAllDisallowedMcpTools: () => [],
      getActiveServers: () => ({}),
      getDisallowedMcpTools: () => [],
    } as never,
    pluginManager: { getPluginsKey: () => '' } as never,
  };
}

async function vaultWithInbox(settings: Record<string, unknown>, role?: unknown) {
  const adapter = createDurableInMemoryVaultAdapter();
  const inbox = new InboxStore(new VaultDurableStorage(adapter));
  await inbox.load();
  const plugin = {
    settings,
    inbox,
    getConversationSync: (id: string) => ({ id, title: 'A thread' }),
  };
  const tab = {
    id: 'tab-1',
    providerId: 'claude',
    conversationId: 'conv-1',
    state: { currentConversationId: 'conv-1' },
    ...(role ? { role } : {}),
  };
  return { adapter, plugin, tab };
}

/** Resolves a turn the way the backend does, and returns its fingerprint and SDK options. */
async function startTurn(plugin: unknown, tab: unknown) {
  let next = 0;
  const requests = new ClaudeExecutionRequests(
    () => `ref-${next++}`,
    async () => ({ context: claudeContext(), hooks: {} }),
  );
  const humanAsker = humanAskerFor(plugin as never, tab as never);
  const childInboxReader = childInboxReaderFor(plugin as never, tab as never);
  const ref = requests.reference({
    prompt: 'hello',
    session: () => ({ kind: 'new' }),
    ...(humanAsker ? { humanAsker } : {}),
    ...(childInboxReader ? { childInboxReader } : {}),
  });
  const invocation = await requests.resolve(ref);
  const options = await requests.resolveStartupOptions(invocation.startupRef, new AbortController().signal);
  return { fingerprint: invocation.restartFingerprint, options };
}

describe('ask_human in a Claude turn', () => {
  it('is exposed to a thread with no role, without start_thread, and registers a file in .grimoire/inbox', async () => {
    const { adapter, plugin, tab } = await vaultWithInbox({});

    const { options } = await startTurn(plugin, tab);

    expect(options.allowedTools).toContain('mcp__grimoire__ask_human');
    expect(options.allowedTools).not.toContain('mcp__grimoire__start_thread');
    expect(options.allowedTools).not.toContain('mcp__grimoire__inbox_status');

    const server = options.mcpServers?.grimoire as unknown as { tools: FakeTool[] };
    const askHuman = server.tools.find(tool => tool.name === 'ask_human')!;
    const result = await askHuman.handler({ kind: 'task', question: 'Sign in to the dashboard' });

    expect(result.isError).toBeUndefined();
    const id = /inbox item (\S+) /.exec(result.content[0].text)![1];
    const record = JSON.parse(adapter.files.get(`.grimoire/inbox/${id}.json`)!);
    expect(record).toMatchObject({
      schemaVersion: 1,
      payload: { status: 'open', question: 'Sign in to the dashboard', origin: { conversationId: 'conv-1' } },
    });
  });

  it('offers inbox_status to a thread with a role note', async () => {
    const { plugin, tab } = await vaultWithInbox({}, { notePath: 'Roles/PM.md' });

    const { options } = await startTurn(plugin, tab);

    expect(options.allowedTools).toContain('mcp__grimoire__inbox_status');
  });

  it('restarts the query when the Human inbox setting is toggled', async () => {
    const on = await vaultWithInbox({ humanInboxEnabled: true });
    const off = await vaultWithInbox({ humanInboxEnabled: false });

    const withInbox = await startTurn(on.plugin, on.tab);
    const withoutInbox = await startTurn(off.plugin, off.tab);

    expect(withoutInbox.options.mcpServers?.grimoire).toBeUndefined();
    expect(withoutInbox.options.allowedTools).not.toContain('mcp__grimoire__ask_human');
    expect(withInbox.fingerprint).not.toBe(withoutInbox.fingerprint);
  });
});
