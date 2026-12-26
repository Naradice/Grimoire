import { createMockEl } from '@test/helpers/mockElement';
import { App, DropdownComponent, Notice, ToggleComponent } from 'obsidian';

import type { CoreA2aSettings } from '@/core/next/CoreHttpClient';
import { renderDelegationSettings } from '@/features/settings/ui/DelegationSettings';
import { confirm } from '@/shared/modals/ConfirmModal';

jest.mock('@/shared/modals/ConfirmModal', () => ({ confirm: jest.fn() }));

const asked = confirm as jest.MockedFunction<typeof confirm>;

async function flush(): Promise<void> {
  for (let i = 0; i < 10; i++) await Promise.resolve();
}

/** The controls as last drawn: the section redraws itself after every change. */
function setup(core: Partial<CoreA2aSettings> | 'none' | 'away' = {}) {
  let settings: CoreA2aSettings = { enabled: false, shadow: false, allowFullAccess: false, ...(typeof core === 'object' ? core : {}) };
  let threads = true;
  const client = {
    getA2aSettings: jest.fn(async () => settings),
    setA2aSettings: jest.fn(async (next: CoreA2aSettings) => { settings = next; }),
  };
  const dropdowns = jest.spyOn(DropdownComponent.prototype, 'onChange');
  const shown = jest.spyOn(DropdownComponent.prototype, 'setValue');
  const toggles = jest.spyOn(ToggleComponent.prototype, 'onChange');
  const allowed = jest.spyOn(ToggleComponent.prototype, 'setValue');
  const allowThreads = jest.fn(async (value: boolean) => { threads = value; });
  renderDelegationSettings(new App(), createMockEl('div') as never, {
    threadsAllowed: () => threads,
    allowThreads,
    ...(core === 'none' ? {} : {
      connectCore: async () => {
        if (core === 'away') throw new Error('away');
        return client;
      },
    }),
  });
  return {
    client,
    allowThreads,
    dropdowns,
    mode: () => shown.mock.calls.at(-1)?.[0],
    allowed: () => allowed.mock.calls.at(-1)?.[0],
    chooseMode: async (value: string) => { dropdowns.mock.calls.at(-1)![0](value); await flush(); },
    flip: async (value: boolean) => { toggles.mock.calls.at(-1)![0](value); await flush(); },
  };
}

beforeAll(() => {
  (DropdownComponent.prototype as any).setDisabled ??= function (this: unknown) { return this; };
});

beforeEach(() => {
  jest.restoreAllMocks();
  asked.mockReset().mockResolvedValue(true);
});

test('gives each external agent, and the form for another, a folded box of its own', async () => {
  const agent = (name: string) => ({
    name, agentId: `id-${name}`, roleId: 'r', cardUrl: `https://${name}.test`, endpointUrl: `https://${name}.test/a2a`,
  });
  const container = createMockEl('div');
  renderDelegationSettings(new App(), container as never, {
    threadsAllowed: () => true,
    allowThreads: jest.fn(),
    connectCore: async () => ({
      getA2aSettings: async () => ({ enabled: true, shadow: false, allowFullAccess: false }),
      setA2aSettings: jest.fn(),
      getRemoteAgents: async () => [agent('one'), agent('two')],
    }),
  });
  await flush();

  const boxes = container.querySelectorAll('.grimoire-delegation-agent');
  expect(boxes).toHaveLength(3);
  expect(boxes.map((box: any) => box.children[0].textContent))
    .toEqual(['a2a:one', 'a2a:two', 'Add agent']);
  expect(boxes.map((box: any) => box.getAttribute('open'))).toEqual([null, null, null]);
});

test('keeps open boxes open, and closed ones closed, across a redraw', async () => {
  const agent = (name: string) => ({
    name, agentId: `id-${name}`, roleId: 'r', cardUrl: `https://${name}.test`, endpointUrl: `https://${name}.test/a2a`,
  });
  let known = [agent('one'), agent('two')];
  let settings = { enabled: true, shadow: false, allowFullAccess: true };
  const toggles = jest.spyOn(ToggleComponent.prototype, 'onChange');
  const container = createMockEl('div');
  renderDelegationSettings(new App(), container as never, {
    threadsAllowed: () => true,
    allowThreads: jest.fn(),
    connectCore: async () => ({
      getA2aSettings: async () => settings,
      setA2aSettings: async (next: CoreA2aSettings) => { settings = next; },
      getRemoteAgents: async () => known,
    }),
  });
  await flush();
  const boxes = () => container.querySelectorAll('.grimoire-delegation-agent');
  const open = () => boxes().map((box: any) => box.getAttribute('open') !== null);
  const redraw = async () => { toggles.mock.calls.at(-1)![0](false); await flush(); };

  // As the browser does on a click: the attribute changes at once, with no `toggle` event yet.
  boxes()[0].setAttribute('open', '');
  boxes()[2].setAttribute('open', '');
  await redraw();
  expect(open()).toEqual([true, false, true]);

  boxes()[0].removeAttribute('open');
  known = [...known, agent('three')];
  await redraw();
  expect(open()).toEqual([false, false, false, true]);
});

test('offers no choice of mode in a vault without Core', async () => {
  const view = setup('none');
  await flush();

  expect(view.dropdowns).not.toHaveBeenCalled();
  expect(view.allowed()).toBe(true);
});

test('shows the mode Core is in, and that mode\'s own answer about approvals', async () => {
  const view = setup({ enabled: true, allowFullAccess: false });
  await flush();

  expect(view.mode()).toBe('managed');
  expect(view.allowed()).toBe(false);
});

test('turns managed tasks on only once that is confirmed', async () => {
  const view = setup();
  await flush();
  asked.mockResolvedValueOnce(false);

  await view.chooseMode('managed');
  expect(view.client.setA2aSettings).not.toHaveBeenCalled();
  expect(view.mode()).toBe('threads');

  await view.chooseMode('managed');
  expect(view.client.setA2aSettings).toHaveBeenLastCalledWith(expect.objectContaining({ enabled: true }));
  expect(view.mode()).toBe('managed');
});

test('keeps each mode\'s permission where that mode reads it', async () => {
  const view = setup({ enabled: true });
  await flush();

  await view.flip(true);
  expect(view.client.setA2aSettings).toHaveBeenLastCalledWith(expect.objectContaining({ allowFullAccess: true }));
  expect(view.allowThreads).not.toHaveBeenCalled();

  await view.chooseMode('threads');
  await view.flip(false);
  expect(view.allowThreads).toHaveBeenCalledWith(false);
  expect(view.client.setA2aSettings).toHaveBeenLastCalledWith(expect.objectContaining({ allowFullAccess: true }));
});

test('asks before allowing work without approvals, and not before refusing it', async () => {
  const view = setup('none');
  await flush();

  await view.flip(false);
  expect(asked).not.toHaveBeenCalled();

  asked.mockResolvedValueOnce(false);
  await view.flip(true);
  expect(view.allowThreads).not.toHaveBeenCalledWith(true);
});

test('says so where Core cannot be reached', async () => {
  const view = setup('away');
  await flush();
  await view.chooseMode('threads');

  expect(Notice).toHaveBeenCalledWith(expect.stringContaining('away'));
});
