import { CoreApprovalNotices } from '@/app/execution/core/coreApprovalNotices';

function setup(inFront = false) {
  const surface = {
    conversationFor: jest.fn((threadId: string) => (threadId === 'unknown' ? null : { id: `c-${threadId}`, title: 'Beta' })),
    isInFront: jest.fn(() => inFront),
    open: jest.fn(async () => undefined),
    notify: jest.fn((_title: string, _reveal: () => void) => 'notice'),
    dismiss: jest.fn(),
    reveal: jest.fn(),
  };
  return { surface, notices: new CoreApprovalNotices<string>(surface) };
}

describe('approvals Core runs wait on', () => {
  const waiting = [{ threadId: 't1', questionId: 'q1' }];

  it('opens the chat, says so once, leads to it, and takes the notice away when the wait ends', async () => {
    const { surface, notices } = setup();
    await notices.update(waiting);
    await notices.update(waiting);

    expect(surface.open).toHaveBeenCalledTimes(1);
    expect(surface.notify).toHaveBeenCalledTimes(1);
    expect(surface.notify.mock.calls[0][0]).toBe('Beta');
    surface.notify.mock.calls[0][1]();
    expect(surface.reveal).toHaveBeenCalledWith('c-t1');

    await notices.update([]);
    expect(surface.dismiss).toHaveBeenCalledWith('notice');
  });

  it('says nothing for the chat in front, or a thread no conversation has', async () => {
    const front = setup(true);
    await front.notices.update(waiting);
    expect(front.surface.notify).not.toHaveBeenCalled();

    const { surface, notices } = setup();
    await notices.update([{ threadId: 'unknown', questionId: 'q2' }]);
    expect(surface.open).not.toHaveBeenCalled();
    expect(surface.notify).not.toHaveBeenCalled();
  });
});
