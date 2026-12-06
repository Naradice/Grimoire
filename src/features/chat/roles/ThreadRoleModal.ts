import { type App, FuzzySuggestModal, Modal, Setting, type TFile } from 'obsidian';

import { normalizeThreadRole, type ThreadRole } from '../../../core/context/threadRole';
import { t } from '../../../i18n/i18n';

/** Whether a note says it describes a role, which puts it first in the list. */
function isTaggedRole(app: App, file: TFile): boolean {
  const tags: unknown = app.metadataCache.getFileCache(file)?.frontmatter?.tags;
  const list: unknown[] = Array.isArray(tags) ? tags : typeof tags === 'string' ? tags.split(/[,\s]+/) : [];
  return list.some(tag => tag === 'role' || tag === '#role');
}

class RoleNotePicker extends FuzzySuggestModal<TFile> {
  constructor(app: App, private readonly onPick: (path: string) => void) {
    super(app);
    this.setPlaceholder(t('chat.ui.roles.chooseNote'));
  }

  getItems(): TFile[] {
    const files = this.app.vault.getMarkdownFiles();
    const tagged = new Set(files.filter(file => isTaggedRole(this.app, file)));
    return [...files].sort((a, b) => Number(tagged.has(b)) - Number(tagged.has(a))
      || a.path.localeCompare(b.path));
  }

  getItemText(file: TFile): string {
    return file.path;
  }

  onChooseItem(file: TFile): void {
    this.onPick(file.path);
  }
}

/** What one thread is there to do, kept as a draft until it is saved. */
export class ThreadRoleModal extends Modal {
  private notePath: string;
  private instructions: string;

  constructor(
    app: App,
    private readonly role: ThreadRole | undefined,
    private readonly onSave: (role: ThreadRole | undefined) => void,
  ) {
    super(app);
    this.notePath = role?.notePath ?? '';
    this.instructions = role?.instructions ?? '';
  }

  onOpen(): void {
    this.setTitle(t('chat.ui.roles.title'));
    const fieldsEl = this.contentEl.createDiv({ cls: 'grimoire-settings' });
    fieldsEl.createEl('p', { cls: 'setting-item-description', text: t('chat.ui.roles.desc') });

    const note = new Setting(fieldsEl).setName(t('chat.ui.roles.note'));
    const describe = () => note.setDesc(this.notePath || t('chat.ui.roles.noNote'));
    describe();
    note
      .addButton(button => button.setButtonText(t('chat.ui.roles.chooseNote')).onClick(() => {
        new RoleNotePicker(this.app, (path) => {
          this.notePath = path;
          describe();
        }).open();
      }))
      .addButton(button => button.setButtonText(t('chat.ui.roles.removeNote')).onClick(() => {
        this.notePath = '';
        describe();
      }));
    new Setting(fieldsEl)
      .setName(t('chat.ui.roles.instructions'))
      .addTextArea((area) => {
        area.inputEl.rows = 5;
        area.inputEl.setAttribute('aria-label', t('chat.ui.roles.instructions'));
        area.setValue(this.instructions).onChange(value => { this.instructions = value; });
      })
      .settingEl.addClass('grimoire-settings-textarea-row');

    new Setting(this.contentEl)
      .addButton(button => button.setButtonText(t('common.cancel')).onClick(() => this.close()))
      .addButton(button => button.setButtonText(t('common.save')).setCta().onClick(() => {
        this.onSave(this.draft());
        this.close();
      }));
  }

  /** What saving would give the thread. An unchanged role keeps what it has been told. */
  draft(): ThreadRole | undefined {
    return normalizeThreadRole({
      notePath: this.notePath,
      instructions: this.instructions,
      delivered: this.role?.delivered,
    });
  }

  onClose(): void {
    this.contentEl.empty();
  }
}

export function editThreadRole(
  app: App,
  role: ThreadRole | undefined,
  onSave: (role: ThreadRole | undefined) => void,
): void {
  new ThreadRoleModal(app, role, onSave).open();
}
