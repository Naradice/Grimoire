import { buildThreadRows, sortThreads, type ThreadListItem } from '@/features/chat/ui/ThreadsPanel';

const item = (
  id: string,
  state: ThreadListItem['state'],
  extra: Partial<ThreadListItem> = {},
): ThreadListItem => ({ id, title: id, state, isActive: false, ...extra });

const ids = (rows: { item: ThreadListItem; depth: number }[]) => rows.map(row => `${row.depth}:${row.item.id}`);

describe('the list of threads', () => {
  it('puts what waits on the reader first and keeps tab order within a state', () => {
    const sorted = sortThreads([
      item('a', 'idle'), item('b', 'working'), item('c', 'unread'),
      item('d', 'attention'), item('e', 'working'),
    ]);

    expect(sorted.map(entry => entry.id)).toEqual(['d', 'c', 'b', 'e', 'a']);
  });

  it('draws a thread under the one that started it', () => {
    const rows = buildThreadRows([
      item('pm', 'working'),
      item('dev', 'working', { parentId: 'pm' }),
      item('qa', 'unread', { parentId: 'pm' }),
      item('other', 'working'),
    ], { showAll: false });

    expect(ids(rows)).toEqual(['0:pm', '1:qa', '1:dev', '0:other']);
  });

  it('keeps a quiet parent for the sake of a working child, and nothing else quiet', () => {
    const rows = buildThreadRows([
      item('pm', 'idle'),
      item('dev', 'working', { parentId: 'pm' }),
      item('old', 'idle'),
    ], { showAll: false });

    expect(ids(rows)).toEqual(['0:pm', '1:dev']);
    expect(ids(buildThreadRows([item('old', 'idle')], { showAll: true }))).toEqual(['0:old']);
  });

  it('draws a child whose parent is not in view at the top', () => {
    const rows = buildThreadRows([
      item('dev', 'working', { parentId: 'gone', projectId: 'p1' }),
    ], { showAll: false });

    expect(ids(rows)).toEqual(['0:dev']);
  });

  it('limits the list to one project, the vault being null', () => {
    const items = [
      item('a', 'working', { projectId: 'p1' }),
      item('b', 'working', { projectId: null }),
      item('c', 'working'),
    ];

    expect(ids(buildThreadRows(items, { showAll: false, projectId: 'p1' }))).toEqual(['0:a']);
    expect(ids(buildThreadRows(items, { showAll: false, projectId: null }))).toEqual(['0:b', '0:c']);
    expect(buildThreadRows(items, { showAll: false })).toHaveLength(3);
  });

  it('stops at a cycle and caps how deep a line is drawn', () => {
    const cycle = buildThreadRows([
      item('a', 'working', { parentId: 'b' }),
      item('b', 'working', { parentId: 'a' }),
    ], { showAll: false });
    expect(cycle.length).toBeLessThanOrEqual(2);

    const deep = buildThreadRows([
      item('1', 'working'),
      item('2', 'working', { parentId: '1' }),
      item('3', 'working', { parentId: '2' }),
      item('4', 'working', { parentId: '3' }),
      item('5', 'working', { parentId: '4' }),
    ], { showAll: false });
    expect(Math.max(...deep.map(row => row.depth))).toBe(3);
  });
});
