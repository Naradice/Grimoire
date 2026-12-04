import { type App, FuzzySuggestModal, Modal, Setting, type TFolder } from 'obsidian';

import { t } from '../../../i18n/i18n';

class ProjectFolderPicker extends FuzzySuggestModal<TFolder> {
  constructor(app: App, private readonly onPick: (folder: string) => void) {
    super(app);
    this.setPlaceholder(t('chat.ui.projects.chooseFolder'));
  }

  getItems(): TFolder[] {
    return this.app.vault.getAllFolders(false);
  }

  getItemText(folder: TFolder): string {
    return folder.path;
  }

  onChooseItem(folder: TFolder): void {
    this.onPick(folder.path);
  }
}

export function pickProjectFolder(app: App, onPick: (folder: string) => void): void {
  new ProjectFolderPicker(app, onPick).open();
}

export interface ProjectDetails {
  name: string;
  systemPrompt: string;
}

class ProjectEditModal extends Modal {
  constructor(
    app: App,
    private readonly details: ProjectDetails,
    private readonly onSave: (details: ProjectDetails) => void,
  ) {
    super(app);
  }

  onOpen(): void {
    this.setTitle(t('chat.ui.projects.edit'));
    const draft = { ...this.details };

    new Setting(this.contentEl)
      .setName(t('settings.projectWorkspaces.workspaceName'))
      .addText(text => text.setValue(draft.name).onChange(value => { draft.name = value; }));
    new Setting(this.contentEl)
      .setName(t('settings.projectWorkspaces.systemPrompt'))
      .addTextArea(area => {
        area.inputEl.rows = 6;
        area.setValue(draft.systemPrompt).onChange(value => { draft.systemPrompt = value; });
      })
      .settingEl.addClass('grimoire-settings-textarea-row');
    new Setting(this.contentEl)
      .addButton(button => button.setButtonText(t('common.cancel')).onClick(() => this.close()))
      .addButton(button => button.setButtonText(t('common.save')).setCta().onClick(() => {
        this.onSave(draft);
        this.close();
      }));
  }

  onClose(): void {
    this.contentEl.empty();
  }
}

export function editProjectDetails(
  app: App,
  details: ProjectDetails,
  onSave: (details: ProjectDetails) => void,
): void {
  new ProjectEditModal(app, details, onSave).open();
}
