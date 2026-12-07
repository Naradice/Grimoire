import { noticeNewInboxItem } from '@/features/chat/inbox/inboxNotice';

const item = { question: 'Which retry policy?' };

function host(options: { setting?: boolean; visible?: boolean }) {
  return {
    settings: options.setting === undefined ? {} : { humanInboxNotice: options.setting },
    isInboxViewVisible: () => options.visible === true,
    notify: jest.fn(),
  };
}

describe('the notice for a new inbox item (docs/inbox-design.md §5.2)', () => {
  it('says nothing by default', () => {
    const quiet = host({});

    noticeNewInboxItem(quiet, item);

    expect(quiet.notify).not.toHaveBeenCalled();
  });

  it('when turned on, says a thread asked something, with the question', () => {
    const on = host({ setting: true });

    noticeNewInboxItem(on, item);

    expect(on.notify).toHaveBeenCalledWith('A thread asked you something: Which retry policy?');
  });

  it('says nothing while the Inbox view is in sight: the row is already there', () => {
    const seen = host({ setting: true, visible: true });

    noticeNewInboxItem(seen, item);

    expect(seen.notify).not.toHaveBeenCalled();
  });
});
