import { createMockEl } from '@test/helpers/mockElement';

import type { ProviderSubagentListing, ProviderSubagentRecord } from '@/core/providers/ProviderModule';
import { subagentCardState, SubagentsPanel } from '@/features/chat/ui/SubagentsPanel';

const NOW = Date.parse('2026-12-05T13:30:00.000Z');

function record(overrides: Partial<ProviderSubagentRecord>): ProviderSubagentRecord {
  return {
    id: 'a1',
    description: 'Developer T-003',
    agentType: 'general-purpose',
    finished: false,
    startedAt: NOW - 600_000,
    lastActivityAt: NOW - 60_000,
    toolCount: 0,
    recentTools: [],
    lastText: 'Working on it.',
    lastTextAt: NOW - 120_000,
    ...overrides,
  };
}

function setup(listing: () => ProviderSubagentListing | null, showing = true) {
  const listEl = createMockEl();
  const countEl = createMockEl();
  const onSupportChange = jest.fn();
  const renderMarkdown = jest.fn(async () => {});
  const read = jest.fn(async () => listing()!);
  const selected = { value: false };
  const panel = new SubagentsPanel({
    listEl,
    countEl,
    resolveReader: async () => (listing() ? read : null),
    onSupportChange,
    isSelected: () => selected.value,
    isShowing: () => showing,
    renderMarkdown,
    now: () => NOW,
  });
  const titles = () => listEl.querySelectorAll('.grimoire-child-agent-title').map((el: any) => el.textContent);
  return { panel, listEl, countEl, onSupportChange, renderMarkdown, read, selected, titles };
}

describe('SubagentsPanel', () => {
  it('calls an unfinished agent running only while it is still writing', () => {
    expect(subagentCardState(record({}), NOW)).toBe('running');
    expect(subagentCardState(record({ lastActivityAt: NOW - 11 * 60_000 }), NOW)).toBe('quiet');
    expect(subagentCardState(record({ finished: true }), NOW)).toBe('finished');
  });

  it('lists the running agents first and drops cards whose records are gone', async () => {
    let records = [
      record({ id: 'done', description: 'QA', finished: true, startedAt: NOW - 1000 }),
      record({ id: 'live', description: 'Developer' }),
    ];
    const view = setup(() => ({ records, unreadable: 0 }));

    await view.panel.refresh();
    expect(view.titles()).toEqual(['Developer', 'QA']);

    records = [records[0]];
    await view.panel.refresh();
    expect(view.titles()).toEqual(['QA']);
  });

  it('folds away ended agents past the newest five, never a running one', async () => {
    const records = [
      ...Array.from({ length: 8 }, (_, index) => record({
        id: `done-${index}`, description: `Done ${index}`, finished: true, startedAt: NOW - index * 1000,
      })),
      record({ id: 'live', description: 'Live', startedAt: NOW - 900_000 }),
    ];
    const view = setup(() => ({ records, unreadable: 0 }));

    await view.panel.refresh();
    expect(view.titles()).toEqual(['Live', 'Done 0', 'Done 1', 'Done 2', 'Done 3', 'Done 4']);

    view.listEl.querySelector('.grimoire-child-agent-older').click();
    expect(view.titles()).toHaveLength(9);

    view.listEl.querySelector('.grimoire-child-agent-older').click();
    expect(view.titles()).toHaveLength(6);
  });

  it('shows the last tools of an agent that has written nothing for a while', async () => {
    const view = setup(() => ({
      records: [record({
        toolCount: 36,
        recentTools: [
          { name: 'Bash', input: { command: 'git status' } },
          { name: 'Bash', input: { command: 'npm test' } },
        ],
      })],
      unreadable: 0,
    }));
    await view.panel.refresh();
    expect(view.listEl.querySelector('.grimoire-child-agent-tool').textContent).toBe('Bash: npm test');

    view.listEl.querySelector('.grimoire-child-agent-header').click();
    expect(view.listEl.querySelector('.grimoire-child-agent-tools').textContent)
      .toBe(['Bash: git status', 'Bash: npm test'].join('\n'));
  });

  it('draws the report only once a card is opened, and not again until it changes', async () => {
    const view = setup(() => ({ records: [record({ finished: true })], unreadable: 0 }));
    await view.panel.refresh();
    expect(view.renderMarkdown).not.toHaveBeenCalled();

    view.listEl.querySelector('.grimoire-child-agent-header').click();
    await view.panel.refresh();

    expect(view.renderMarkdown).toHaveBeenCalledTimes(1);
    expect(view.listEl.querySelector('.grimoire-child-agent-header').getAttribute('aria-expanded')).toBe('true');
  });

  it('reads nothing while the view is not showing', async () => {
    const view = setup(() => ({ records: [record({})], unreadable: 0 }), false);
    await view.panel.refresh();

    expect(view.onSupportChange).toHaveBeenCalledWith(true);
    expect(view.read).not.toHaveBeenCalled();
  });

  it('keeps reading only while it is the open view', async () => {
    jest.useFakeTimers();
    try {
      const view = setup(() => ({ records: [], unreadable: 0 }));
      view.selected.value = true;
      await view.panel.refresh();
      await jest.advanceTimersByTimeAsync(3000);
      expect(view.read).toHaveBeenCalledTimes(2);

      view.selected.value = false;
      await jest.advanceTimersByTimeAsync(30_000);
      expect(view.read).toHaveBeenCalledTimes(3);
      expect(jest.getTimerCount()).toBe(0);
    } finally {
      jest.useRealTimers();
    }
  });

  it('withdraws the view where the provider keeps no records', async () => {
    const view = setup(() => null);
    await view.panel.refresh();

    expect(view.onSupportChange).toHaveBeenCalledWith(false);
  });

  it('says when records cannot be read', async () => {
    const view = setup(() => { throw new Error('unused'); });
    const failing = new SubagentsPanel({
      listEl: view.listEl,
      countEl: view.countEl,
      resolveReader: async () => async () => { throw new Error('EACCES'); },
      onSupportChange: jest.fn(),
      isSelected: () => false,
      isShowing: () => true,
      renderMarkdown: async () => {},
    });

    await failing.refresh();

    expect(view.listEl.querySelector('.grimoire-child-agent-note')).not.toBeNull();
  });
});
