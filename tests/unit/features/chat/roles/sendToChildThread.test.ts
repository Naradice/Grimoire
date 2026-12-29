import { sendToChildThread } from '@/features/chat/roles/sendToChildThread';
import { resetSpawnBudget } from '@/features/chat/roles/spawnChildThread';
import { startCoreChildTurn } from '@/features/chat/roles/startCoreChild';

jest.mock('@/features/chat/roles/startCoreChild', () => ({ startCoreChildTurn: jest.fn() }));
jest.mock('@/features/chat/tabs/Tab', () => ({
  getTabTitle: (tab: { title?: string }) => tab.title ?? '',
}));

const PM_NOTE = '---\nspawn:\n  - role: Roles/Developer.md\n    max: 1\nspawn_budget: 2\n---\n# PM';

let pmNote = PM_NOTE;

beforeEach(() => {
  pmNote = PM_NOTE;
  resetSpawnBudget('conv-parent');
});

function childTab(id: string, title: string, overrides: { bound?: boolean; streaming?: boolean } = {}) {
  const conversationId = `conv-${id}`;
  const state = {
    currentConversationId: overrides.bound === false ? null as string | null : conversationId,
    isStreaming: overrides.streaming === true,
    isSwitchingConversation: false,
    isCreatingConversation: false,
    queue: { size: 0 },
  };
  const sendMessage = jest.fn(async (_options: { content: string }) => {
    state.isStreaming = true;
  });
  const switchTo = jest.fn(async (next: string) => { state.currentConversationId = next; });
  return {
    id: `tab-${id}`,
    title,
    conversationId,
    state,
    role: { notePath: 'Roles/Developer.md', parent: { conversationId: 'conv-parent' } },
    controllers: { inputController: { sendMessage }, conversationController: { switchTo } },
    sendMessage,
    switchTo,
  };
}

function setup(children = [childTab('dev', 'T-001')]) {
  const parent = {
    id: 'tab-parent',
    conversationId: 'conv-parent',
    role: { notePath: 'Roles/PM.md' },
    state: { currentConversationId: 'conv-parent', isStreaming: true },
  };
  const stranger = { ...childTab('other', 'Other'), role: { notePath: 'Roles/Developer.md' } };
  const manager = {
    getAllTabs: () => [parent, stranger, ...children],
    isWorkingInBackground: () => false,
  };
  const plugin = {
    settings: { threadsAllowWithoutApprovals: true },
    app: {
      vault: {
        getFileByPath: (path: string) => ({ path }),
        cachedRead: async () => pmNote,
      },
    },
    getAllViews: () => [{ getTabManager: () => manager }],
    getConversationSync: () => null,
    getApplicationRuntimeOrNull: jest.fn((): unknown => null),
  };
  const send = (thread: string, message = 'QA failed: fix it') => (
    sendToChildThread(plugin as never, parent as never, { thread, message })
  );
  return { send, stranger, child: children[0], plugin };
}

describe('writing to a thread this one started', () => {
  it('sends the message into the child as a notice, not as the person', async () => {
    const { send, child } = setup();

    expect(await send('conv-dev')).toEqual({ ok: true, title: 'T-001' });
    expect(child.sendMessage).toHaveBeenCalledWith({
      content: '[Grimoire] A follow-up from the thread that started you (an agent, not the person):\n\nQA failed: fix it',
    });
  });

  it('loads a child that has not read its conversation before sending', async () => {
    const { send, child } = setup([childTab('dev', 'T-001', { bound: false })]);

    expect(await send('t-001')).toMatchObject({ ok: true });
    expect(child.switchTo).toHaveBeenCalledWith('conv-dev');
    expect(child.sendMessage).toHaveBeenCalled();
  });

  it('starts no new turn on a short plan, and only warns where Core only warns', async () => {
    const { send, child, plugin } = setup();
    const corePlanGate = jest.fn(async () => ({ action: 'refuse', message: 'short' }));
    plugin.getApplicationRuntimeOrNull.mockReturnValue({ corePlanGate });

    expect(await send('conv-dev')).toEqual({ ok: false, reason: 'usage', message: 'Nothing was sent: short.' });
    expect(child.sendMessage).not.toHaveBeenCalled();

    corePlanGate.mockResolvedValue({ action: 'warn', message: 'short' });
    expect(await send('conv-dev')).toEqual({ ok: true, title: 'T-001', warning: 'Plan warning: short.' });
    expect(child.sendMessage).toHaveBeenCalled();
  });

  it.each([
    ['started working', 'working', (child: ReturnType<typeof childTab>) => { child.state.isStreaming = true; }],
    ['shows another conversation', 'unavailable', (child: ReturnType<typeof childTab>) => {
      child.state.currentConversationId = 'conv-else';
    }],
    ['was closed', 'unavailable', (_child: ReturnType<typeof childTab>, close: () => void) => close()],
  ])('sends nothing where the child %s while Core was asked about its plan', async (_what, reason, change) => {
    const children = [childTab('dev', 'T-001')];
    const { send, child, plugin } = setup(children);
    plugin.getApplicationRuntimeOrNull.mockReturnValue({
      corePlanGate: async () => {
        change(child, () => { children.length = 0; });
        return null;
      },
    });
    // The manager reads the list as it is now.
    expect(await send('conv-dev')).toMatchObject({ ok: false, reason });
    expect(child.sendMessage).not.toHaveBeenCalled();
  });

  it('keeps the reason Core refused a follow-up with', async () => {
    const { send, plugin } = setup();
    Object.assign(plugin, { coreThreadMode: async () => ({ enabled: true, shadow: false }) });

    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: false, reason: 'usage', message: 'Over budget' });
    expect(await send('conv-dev')).toEqual({ ok: false, reason: 'usage', message: 'Over budget' });
    jest.mocked(startCoreChildTurn).mockResolvedValue({ ok: false, reason: 'managed-off', message: 'Off' });
    expect(await send('conv-dev')).toEqual({ ok: false, reason: 'unavailable', message: 'Off' });
  });

  it('refuses a thread it did not start', async () => {
    const { send, stranger } = setup();

    expect(await send('Other')).toMatchObject({ ok: false, reason: 'not-yours' });
    expect(stranger.sendMessage).not.toHaveBeenCalled();
  });

  it('refuses a child that is working', async () => {
    const { send, child } = setup([childTab('dev', 'T-001', { streaming: true })]);

    expect(await send('conv-dev')).toMatchObject({ ok: false, reason: 'working' });
    expect(child.sendMessage).not.toHaveBeenCalled();
  });

  it('sends once when asked twice at the same time', async () => {
    const { send, child } = setup();

    const outcomes = await Promise.all([send('conv-dev'), send('conv-dev')]);

    expect(outcomes.filter(outcome => outcome.ok)).toHaveLength(1);
    expect(child.sendMessage).toHaveBeenCalledTimes(1);
  });

  it('holds to the role limit on threads working at once', async () => {
    const second = childTab('dev2', 'T-002');
    const { send } = setup([childTab('dev', 'T-001', { streaming: true }), second]);

    expect(await send('conv-dev2')).toMatchObject({ ok: false, reason: 'limit' });
    expect(second.sendMessage).not.toHaveBeenCalled();
  });

  it('spends the spawn budget', async () => {
    const { send, child } = setup();

    for (let i = 0; i < 2; i++) {
      expect(await send('conv-dev')).toMatchObject({ ok: true });
      child.state.isStreaming = false;
    }

    expect(await send('conv-dev')).toMatchObject({ ok: false, reason: 'budget' });
  });

  it('refuses once the parent role no longer allows the child role', async () => {
    pmNote = '# PM';
    const { send } = setup();

    expect(await send('conv-dev')).toMatchObject({ ok: false, reason: 'not-allowed' });
  });
});
