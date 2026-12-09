import type { InboxEntry, InboxItem } from '@/core/inbox/types';
import {
  buildInboxLanes,
  countCollapsed,
  countHeld,
  countUnanswered,
  countUnread,
  inboxRowState,
  isInboxItemAwaitingDelivery,
  isInboxItemListed,
  isInboxItemUnread,
} from '@/features/chat/inbox/inboxList';

const TODAY = '2026-12-07';

function item(id: string, extra: Partial<InboxItem> = {}): InboxItem {
  return {
    id,
    kind: 'decision',
    status: 'open',
    title: id,
    question: `Question ${id}?`,
    allowFreeform: true,
    createdAt: 0,
    origin: { conversationId: 'c', providerId: 'claude', threadTitle: 'PM' },
    ...extra,
  };
}

const entry = (value: InboxItem, updatedAt = value.createdAt): InboxEntry => ({ item: value, updatedAt });

const pending = { state: 'pending', attempts: 0, lastAttemptAt: 0, deliveredAt: 0 } as const;
const answered = (id: string, extra: Partial<InboxItem> = {}) => item(id, {
  status: 'answered',
  answer: { text: 'yes', answeredAt: 5 },
  delivery: pending,
  ...extra,
});

const labels = { projectLabel: (id: string) => ({ p1: 'Alpha', p2: 'Beta' } as Record<string, string>)[id], vaultLabel: 'Vault' };

function laneIds(entries: InboxEntry[], showAll = false) {
  return buildInboxLanes(entries, { ...labels, showAll, today: TODAY })
    .map(lane => `${lane.label}:${lane.items.map(value => value.id).join(',')}`);
}

describe('the inbox list', () => {
  it('orders open items by due date, overdue first and undated last, then by when they were asked', () => {
    const lanes = laneIds([
      entry(item('undated-old', { createdAt: 1 })),
      entry(item('later', { dueAt: '2026-12-20', createdAt: 2 })),
      entry(item('undated-new', { createdAt: 3 })),
      entry(item('overdue', { dueAt: '2026-12-01', createdAt: 4 })),
      entry(item('soon-b', { dueAt: '2026-12-08', createdAt: 6 })),
      entry(item('soon-a', { dueAt: '2026-12-08', createdAt: 5 })),
    ]);

    expect(lanes).toEqual(['Vault:overdue,soon-a,soon-b,later,undated-old,undated-new']);
  });

  it('splits items into a lane per project, the vault\'s own scope in a lane of its own', () => {
    const lanes = laneIds([
      entry(item('v1', { createdAt: 3 })),
      entry(item('a1', { dueAt: '2026-12-09', origin: { ...item('x').origin, projectId: 'p1' } })),
      entry(item('b1', { dueAt: '2026-12-08', origin: { ...item('x').origin, projectId: 'p2' } })),
      entry(item('a2', { createdAt: 9, origin: { ...item('x').origin, projectId: 'p1' } })),
    ]);

    // The lane holding the most pressing item comes first.
    expect(lanes).toEqual(['Beta:b1', 'Alpha:a1,a2', 'Vault:v1']);
  });

  it('names a lane by its id when the project is gone, rather than losing its items', () => {
    const lanes = laneIds([entry(item('z', { origin: { ...item('x').origin, projectId: 'deleted' } }))]);

    expect(lanes).toEqual(['deleted:z']);
  });

  it('keeps an answer that has not reached its thread in view, under the open items', () => {
    const lanes = laneIds([
      entry(answered('saved'), 10),
      entry(item('open')),
      entry(item('dismissed', { status: 'withdrawn', withdrawn: { at: 4, by: 'person' }, delivery: pending }), 11),
      entry(answered('failed', { delivery: { ...pending, state: 'failed', lastError: 'x' } }), 9),
    ]);

    expect(lanes).toEqual(['Vault:open,dismissed,saved,failed']);
  });

  it('collapses what is finished, and collapses a lane with nothing left in it', () => {
    const entries = [
      entry(item('open', { origin: { ...item('x').origin, projectId: 'p1' } })),
      entry(answered('delivered', { delivery: { ...pending, state: 'delivered', deliveredAt: 7 } }), 7),
      entry(item('withdrawn', { status: 'withdrawn', withdrawn: { at: 3, by: 'thread' } }), 3),
      entry(item('orphaned', { status: 'orphaned' }), 2),
    ];

    expect(laneIds(entries)).toEqual(['Alpha:open']);
    expect(countCollapsed(entries.map(value => value.item))).toBe(3);
    expect(laneIds(entries, true)).toEqual(['Alpha:open', 'Vault:delivered,withdrawn,orphaned']);
  });

  it('counts only what waits for an answer', () => {
    expect(countUnanswered([
      item('a'),
      item('b', { kind: 'task' }),
      answered('c'),
      item('d', { status: 'orphaned' }),
    ])).toBe(2);
  });

  it('lists an item while it is open or its delivery is unfinished', () => {
    expect(isInboxItemListed(item('a'))).toBe(true);
    expect(isInboxItemListed(answered('b'))).toBe(true);
    expect(isInboxItemListed(answered('c', { delivery: { ...pending, state: 'skipped' } }))).toBe(false);
    expect(isInboxItemListed(item('d', { status: 'withdrawn', withdrawn: { at: 1, by: 'thread' } }))).toBe(false);
  });

  it('says in words where every item stands', () => {
    const states = [
      item('open'),
      item('overdue', { dueAt: '2026-12-06' }),
      item('due-today', { dueAt: TODAY }),
      answered('saved'),
      item('dismissed', { status: 'withdrawn', withdrawn: { at: 1, by: 'person' }, delivery: pending }),
      answered('sending', { delivery: { ...pending, state: 'delivering' } }),
      answered('sent', { delivery: { ...pending, state: 'delivered' } }),
      answered('failed', { delivery: { ...pending, state: 'failed' } }),
      answered('skipped', { delivery: { ...pending, state: 'skipped' } }),
      item('withdrawn', { status: 'withdrawn', withdrawn: { at: 1, by: 'thread' } }),
      item('orphaned', { status: 'orphaned' }),
    ].map(value => inboxRowState(value, TODAY));

    expect(states).toEqual([
      'open', 'overdue', 'open', 'saved', 'dismissed', 'sending', 'sent', 'failed', 'skipped', 'withdrawn', 'orphaned',
    ]);
  });

  it('quiets only what waits for the thread, never what still needs the person', () => {
    const byId = (value: InboxItem) => [value.id, isInboxItemAwaitingDelivery(value)] as const;
    const states = Object.fromEntries([
      item('open'),
      item('overdue', { dueAt: '2026-12-06' }),
      answered('saved'),
      item('dismissed', { status: 'withdrawn', withdrawn: { at: 1, by: 'person' }, delivery: pending }),
      answered('sending', { delivery: { ...pending, state: 'delivering' } }),
      answered('failed', { delivery: { ...pending, state: 'failed', lastError: 'closed' } }),
      answered('unreadable', { delivery: { ...pending, state: 'failed', lastError: 'unreadable' } }),
      answered('sent', { delivery: { ...pending, state: 'delivered' } }),
      answered('skipped', { delivery: { ...pending, state: 'skipped' } }),
      item('withdrawn', { status: 'withdrawn', withdrawn: { at: 1, by: 'thread' } }),
      item('orphaned', { status: 'orphaned' }),
    ].map(byId));

    expect(states).toEqual({
      open: false,
      overdue: false,
      saved: true,
      dismissed: true,
      sending: true,
      failed: false,
      unreadable: false,
      sent: false,
      skipped: false,
      withdrawn: false,
      orphaned: false,
    });
  });

  it('keeps a quieted answer in the list, under the open items and with a failed one', () => {
    const entries = [
      entry(answered('saved'), 10),
      entry(item('open')),
      entry(answered('failed', { delivery: { ...pending, state: 'failed', lastError: 'x' } }), 9),
    ];

    expect(laneIds(entries)).toEqual(['Vault:open,saved,failed']);
    expect(countCollapsed(entries.map(value => value.item))).toBe(0);
  });
});

describe('held answers in the list (docs/inbox-design.md §6.6)', () => {
  const held = { ...pending, held: true } as const;
  const dev = { conversationId: 'dev', providerId: 'claude', threadTitle: 'Developer' };
  const qa = { conversationId: 'qa', providerId: 'claude', threadTitle: 'QA' };

  it('says a held answer is not sent yet, and a held dismissal too', () => {
    expect(inboxRowState(answered('a', { delivery: held }), TODAY)).toBe('held');
    expect(inboxRowState(item('d', {
      status: 'withdrawn',
      withdrawn: { at: 5, by: 'person' },
      delivery: held,
    }), TODAY)).toBe('heldDismissed');
    // A pending answer an earlier build saved still reads as waiting to be sent.
    expect(inboxRowState(answered('p'), TODAY)).toBe('saved');
  });

  it('says a delivery waits in a paused queue only when the deliverer knows it does (T-033)', () => {
    const delivering = { state: 'delivering', attempts: 1, lastAttemptAt: 5, deliveredAt: 0 } as const;
    const value = answered('a', { delivery: delivering });

    expect(inboxRowState(value, TODAY)).toBe('sending');
    expect(inboxRowState(value, TODAY, id => id === 'a')).toBe('waitingPaused');
    expect(inboxRowState(value, TODAY, () => false)).toBe('sending');
    // Only a delivery under way waits in a queue.
    expect(inboxRowState(answered('h', { delivery: held }), TODAY, () => true)).toBe('held');
  });

  it('lists a held answer, quieted: nothing is left to answer', () => {
    const value = answered('a', { delivery: held });

    expect(isInboxItemListed(value)).toBe(true);
    expect(isInboxItemAwaitingDelivery(value)).toBe(true);
  });

  it('counts held answers on the header button with the unanswered ones', () => {
    const items = [item('open'), answered('h1', { delivery: held }), answered('h2', { delivery: held }), answered('p')];

    expect(countUnanswered(items)).toBe(1);
    expect(countHeld(items)).toBe(2);
  });

  it('names each thread of a lane that has held answers, with how many, in the order its rows are drawn', () => {
    const [lane] = buildInboxLanes([
      entry(answered('qa-1', { origin: qa, delivery: held }), 30),
      entry(answered('dev-1', { origin: dev, delivery: held }), 10),
      entry(answered('dev-2', { origin: dev, delivery: held }), 20),
      entry(answered('dev-sent', { origin: dev, delivery: { ...pending, state: 'delivering' } }), 40),
      entry(item('dev-open', { origin: dev })),
    ], { ...labels, showAll: false, today: TODAY });

    expect(lane.heldThreads).toEqual([
      { conversationId: 'qa', threadTitle: 'QA', count: 1 },
      { conversationId: 'dev', threadTitle: 'Developer', count: 2 },
    ]);
  });
});

describe('unread items (docs/inbox-design.md §6.7, T-078)', () => {
  const explained = (id: string, at: number) => item(id, {
    clarifications: [
      { by: 'person', text: 'What is B?', at: at - 10 },
      { by: 'thread', text: 'B skips the retry.', at },
    ],
  });

  it('is unread while open and never opened, read once opened', () => {
    expect(isInboxItemUnread(item('a'), new Map())).toBe(true);
    expect(isInboxItemUnread(item('a'), new Map([['a', 5]]))).toBe(false);
  });

  it('is unread again when the thread explains after the person last opened it', () => {
    expect(isInboxItemUnread(explained('a', 100), new Map([['a', 50]]))).toBe(true);
    expect(isInboxItemUnread(explained('a', 100), new Map([['a', 150]]))).toBe(false);
  });

  it('is not made unread by the person\'s own question', () => {
    const asked = item('a', { clarifications: [{ by: 'person', text: 'What is B?', at: 100 }] });
    expect(isInboxItemUnread(asked, new Map([['a', 50]]))).toBe(false);
  });

  it('is never unread once it is not open', () => {
    expect(isInboxItemUnread({ ...explained('a', 100), status: 'answered' }, new Map())).toBe(false);
  });

  it('counts the unread items', () => {
    expect(countUnread([
      item('new'),
      explained('explained', 100),
      item('read'),
      { ...item('done'), status: 'withdrawn' },
    ], new Map([['explained', 50], ['read', 50]]), -1)).toBe(2);
  });

  it('counts as new only what came after the start: a new item, or an explanation (T-083)', () => {
    const START = 1000;
    const before = (id: string) => item(id, { createdAt: 10 });
    const explainedBefore = (id: string, at: number) => ({ ...explained(id, at), createdAt: 10 });
    const count = (value: InboxItem, readAt: ReadonlyMap<string, number> = new Map()) => countUnread([value], readAt, START);

    // There at the start and never opened: unread (the dot), but not new.
    expect(isInboxItemUnread(before('old'), new Map())).toBe(true);
    expect(count(before('old'))).toBe(0);
    expect(count(explainedBefore('old', 500))).toBe(0);
    // Created after the start.
    expect(count(item('fresh', { createdAt: 1500 }))).toBe(1);
    // There at the start, explained after it: new whether or not it was opened before.
    expect(count(explainedBefore('later', 1500))).toBe(1);
    expect(count(explainedBefore('later', 1500), new Map([['later', 1200]]))).toBe(1);
    // Opened after the explanation: read.
    expect(count(explainedBefore('later', 1500), new Map([['later', 1600]]))).toBe(0);
    expect(count(item('fresh', { createdAt: 1500 }), new Map([['fresh', 1600]]))).toBe(0);
  });
});
