import { createMockEl } from '@test/helpers/mockElement';

import { ProjectEditModal } from '@/features/chat/projects/ProjectModals';
import { setLocale } from '@/i18n/i18n';

describe('ProjectEditModal', () => {
  beforeEach(() => setLocale('en'));

  function find(element: any, test: (candidate: any) => boolean): any {
    if (test(element)) return element;
    for (const child of element.children) {
      const found = find(child, test);
      if (found) return found;
    }
    return null;
  }

  function open(folderExists: boolean) {
    const onSave = jest.fn();
    const app = { vault: { getFolderByPath: () => (folderExists ? {} : null) } };
    const modal = new ProjectEditModal(app as never, {
      id: 'a',
      name: 'Alpha',
      workingFolder: 'Projects/A',
      systemPrompt: '',
      vaultFolders: [],
      vaultFiles: [],
      tags: [],
      externalContextPaths: [],
    }, onSave);
    const contentEl = createMockEl();
    Object.assign(modal, { app, contentEl, setTitle: jest.fn(), close: jest.fn() });
    // The obsidian mock declares onOpen as an instance field, which shadows the method.
    ProjectEditModal.prototype.onOpen.call(modal);
    const field = (label: string) => find(contentEl, el => el.getAttribute?.('aria-label') === label);
    const save = () => find(contentEl, el => el.tagName === 'BUTTON' && el.textContent === 'Save').click();
    return { field, onSave, save };
  }

  it('offers the fields the settings page does and saves what was changed', () => {
    const view = open(true);
    for (const label of ['Workspace name', 'Working folder', 'Workspace vault folders']) {
      expect(view.field(label)).not.toBeNull();
    }

    const folders = view.field('Workspace vault folders');
    folders.value = 'Diary\nShared';
    folders.dispatchEvent(new Event('change'));
    view.save();

    expect(view.onSave).toHaveBeenCalledWith(expect.objectContaining({
      id: 'a', vaultFolders: ['Diary', 'Shared'],
    }));
  });

  it('does not save a project out of its folder', () => {
    const view = open(false);

    view.save();

    expect(view.onSave).not.toHaveBeenCalled();
  });
});
