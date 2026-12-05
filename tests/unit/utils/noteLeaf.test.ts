import { registerFileLinkHandler } from '@/utils/fileLink';
import { openFileBesideChat } from '@/utils/noteLeaf';

interface FakeLeaf {
  parent: string;
  activeTime: number;
  getViewState: () => { type: string; state: { file?: string } };
  openFile: jest.Mock;
}

function leaf(parent: string, type: string, activeTime: number, file?: string): FakeLeaf {
  return {
    parent,
    activeTime,
    getViewState: () => ({ type, state: { file } }),
    openFile: jest.fn(async () => {}),
  };
}

function setup(leaves: FakeLeaf[]) {
  const created = leaf('new', 'empty', 0);
  const workspace = {
    iterateRootLeaves: (visit: (item: FakeLeaf) => void) => leaves.forEach(visit),
    setActiveLeaf: jest.fn(),
    getLeaf: jest.fn(() => created),
    revealLeaf: jest.fn(async () => {}),
    openLinkText: jest.fn(async () => {}),
  };
  const file = { path: 'notes/plan.md' };
  const app = { workspace, metadataCache: { getFirstLinkpathDest: () => file } };
  return { app, created, file, workspace };
}

describe('openFileBesideChat', () => {
  it('opens a new tab in the pane used last that holds no chat', async () => {
    const older = leaf('left', 'markdown', 10, 'a.md');
    const newer = leaf('right', 'markdown', 20, 'b.md');
    const view = setup([leaf('chat', 'grimoire-view', 30), older, newer]);

    await openFileBesideChat(view.app as never, view.file as never);

    expect(view.workspace.setActiveLeaf).toHaveBeenCalledWith(newer, { focus: false });
    expect(view.workspace.getLeaf).toHaveBeenCalledWith('tab');
    expect(view.created.openFile).toHaveBeenCalledWith(view.file, { active: true });
    expect(view.workspace.revealLeaf).toHaveBeenCalledWith(view.created);
  });

  it('shows the tab that already has the file instead of opening another', async () => {
    const holding = leaf('left', 'markdown', 10, 'notes/plan.md');
    const outline = leaf('right', 'outline', 20, 'notes/plan.md');
    const view = setup([leaf('chat', 'grimoire-view', 30), holding, outline]);

    await openFileBesideChat(view.app as never, view.file as never, '#Next');

    expect(view.workspace.getLeaf).not.toHaveBeenCalled();
    expect(holding.openFile).toHaveBeenCalledWith(view.file, { active: true, eState: { subpath: '#Next' } });
  });

  it('leaves Obsidian to choose when the chat has no second pane', () => {
    const view = setup([leaf('chat', 'grimoire-view', 30), leaf('chat', 'markdown', 20, 'a.md')]);

    expect(openFileBesideChat(view.app as never, view.file as never)).toBeNull();
    expect(view.workspace.setActiveLeaf).not.toHaveBeenCalled();
  });

  it('leaves Obsidian to choose when the chat is not in the main area', () => {
    const view = setup([leaf('left', 'markdown', 20, 'a.md'), leaf('right', 'markdown', 10, 'b.md')]);

    expect(openFileBesideChat(view.app as never, view.file as never)).toBeNull();
  });

  it('is where a link clicked in a chat goes, with its heading', async () => {
    const view = setup([leaf('chat', 'grimoire-view', 30), leaf('right', 'markdown', 20, 'b.md')]);
    const link: any = { dataset: { href: 'plan#Next' }, getAttribute: jest.fn() };
    link.closest = () => link;

    registerFileLinkHandler(view.app as never, {} as HTMLElement, {
      registerDomEvent: (_el: unknown, _name: string, run: (event: unknown) => void) => {
        run({ target: link, preventDefault: jest.fn() });
      },
    } as never);
    await new Promise(resolve => setImmediate(resolve));

    expect(view.created.openFile).toHaveBeenCalledWith(view.file, { active: true, eState: { subpath: '#Next' } });
    expect(view.workspace.openLinkText).not.toHaveBeenCalled();
  });
});
