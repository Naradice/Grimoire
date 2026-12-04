import { Menu, TFile, TFolder } from 'obsidian';

import { insertVaultMentions, registerVaultPathMenu } from '@/features/chat/vaultPathMenu';

type Handler = (menu: unknown, target: unknown) => void;
type MockMenu = Menu & { items: Array<{ clickHandler: (() => void) | null }> };

const MockedTFile = TFile as unknown as new (path: string) => TFile;
const MockedTFolder = TFolder as unknown as new (path: string) => TFolder;

describe('inserting a vault path into the composer', () => {
  it('separates the mention from the words around it', () => {
    expect(insertVaultMentions('', 0, 0, ['@finance/']))
      .toEqual({ value: '@finance/ ', cursor: 10 });
    expect(insertVaultMentions('read this', 4, 4, ['@a/']))
      .toEqual({ value: 'read @a/ this', cursor: 9 });
    expect(insertVaultMentions('read', 4, 4, ['@a/', '@b.md']))
      .toEqual({ value: 'read @a/ @b.md ', cursor: 15 });
  });
});

describe('file explorer menu', () => {
  function setup(excluded: string[] = []) {
    const handlers = new Map<string, Handler>();
    const inputEl = {
      value: '',
      selectionStart: 0,
      selectionEnd: 0,
      focus: jest.fn(),
      dispatchEvent: jest.fn(),
    };
    const attachFile = jest.fn();
    const openChatTab = jest.fn(async () => ({
      dom: { inputEl },
      ui: { fileContextManager: { attachFile, hideMentionDropdown: jest.fn() } },
    }));
    registerVaultPathMenu({
      app: { workspace: { on: (name: string, handler: Handler) => { handlers.set(name, handler); return {}; } } },
      registerEvent: jest.fn(),
      excludedFolders: () => excluded,
      openChatTab,
    } as never);
    const open = (event: string, target: unknown): MockMenu => {
      const menu = new Menu() as unknown as MockMenu;
      handlers.get(event)?.(menu, target);
      return menu;
    };
    return { open, inputEl, attachFile, openChatTab };
  }

  async function choose(menu: MockMenu): Promise<void> {
    menu.items[0].clickHandler?.();
    await new Promise(resolve => setTimeout(resolve, 0));
  }

  it('writes a folder as its path without attaching what is inside', async () => {
    const fixture = setup();

    await choose(fixture.open('file-menu', new MockedTFolder('work/finance')));

    expect(fixture.inputEl.value).toBe('@work/finance/ ');
    expect(fixture.attachFile).not.toHaveBeenCalled();
    expect(fixture.inputEl.focus).toHaveBeenCalled();
  });

  it('writes and attaches every file of a mixed selection', async () => {
    const fixture = setup();

    await choose(fixture.open('files-menu', [new MockedTFolder('a'), new MockedTFile('b/note.md')]));

    expect(fixture.inputEl.value).toBe('@a/ @b/note.md ');
    expect(fixture.attachFile.mock.calls).toEqual([['b/note.md']]);
  });

  it('offers nothing for the vault root or an excluded folder', () => {
    const fixture = setup(['private']);

    expect(fixture.open('file-menu', new MockedTFolder('/')).items).toHaveLength(0);
    expect(fixture.open('file-menu', new MockedTFolder('private/keys')).items).toHaveLength(0);
  });
});
