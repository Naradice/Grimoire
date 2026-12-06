import { sortThreads, type ThreadListItem } from '@/features/chat/ui/ThreadsPanel';

const item = (id: string, state: ThreadListItem['state']): ThreadListItem => (
  { id, title: id, state, isActive: false }
);

describe('the list of threads', () => {
  it('puts what waits on the reader first and keeps tab order within a state', () => {
    const sorted = sortThreads([
      item('a', 'idle'), item('b', 'working'), item('c', 'unread'),
      item('d', 'attention'), item('e', 'working'),
    ]);

    expect(sorted.map(entry => entry.id)).toEqual(['d', 'c', 'b', 'e', 'a']);
  });
});
