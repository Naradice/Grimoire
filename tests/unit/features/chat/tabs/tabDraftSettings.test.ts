import { applyBlankDraftSettings } from '@/features/chat/tabs/tabProviderUI';

describe('a draft that is the tab\'s alone', () => {
  it('is not saved as the person\'s choice when the tab starts', async () => {
    const plugin = { settings: { model: 'sonnet' }, saveSettings: jest.fn() };
    const tab = { lifecycleState: 'blank', draftSettings: { model: 'opus' }, keepSavedSettings: true };

    await applyBlankDraftSettings(tab as never, plugin as never, 'claude');

    expect(plugin.settings).toEqual({ model: 'sonnet' });
    expect(plugin.saveSettings).not.toHaveBeenCalled();
  });
});
