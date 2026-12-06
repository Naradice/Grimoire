import { type App, FuzzySuggestModal, Modal, Notice, Setting, type TFolder } from 'obsidian';

import { ProjectWorkspaceStore } from '../../../core/context/ProjectWorkspaceStore';
import type { ProjectWorkspace } from '../../../core/context/types';
import { t } from '../../../i18n/i18n';
import { renderProjectWorkspaceFields } from '../../../shared/components/projectWorkspaceFields';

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

/** Everything about one project, kept as a draft until it is saved. */
export class ProjectEditModal extends Modal {
  constructor(
    app: App,
    private readonly project: ProjectWorkspace,
    private readonly onSave: (project: ProjectWorkspace) => void,
  ) {
    super(app);
  }

  onOpen(): void {
    this.setTitle(t('chat.ui.projects.edit'));
    let draft: ProjectWorkspace = { ...this.project };
    // The same classes as the settings page, so the fields look and stack alike.
    const fieldsEl = this.contentEl.createDiv({ cls: 'grimoire-settings grimoire-project-workspace-item' });
    renderProjectWorkspaceFields(fieldsEl, draft, (patch) => {
      draft = { ...draft, ...patch };
    });
    new Setting(this.contentEl)
      .addButton(button => button.setButtonText(t('common.cancel')).onClick(() => this.close()))
      .addButton(button => button.setButtonText(t('common.save')).setCta().onClick(() => {
        const next = ProjectWorkspaceStore.normalizeWorkspace(draft);
        // Without a folder it would stop being a project, and its tab would go
        // from under whoever is editing it.
        if (!next.workingFolder || !this.app.vault.getFolderByPath(next.workingFolder)) {
          new Notice(t('chat.ui.projects.folderRequired'));
          return;
        }
        this.onSave(next);
        this.close();
      }));
  }

  onClose(): void {
    this.contentEl.empty();
  }
}

export function editProject(
  app: App,
  project: ProjectWorkspace,
  onSave: (project: ProjectWorkspace) => void,
): void {
  new ProjectEditModal(app, project, onSave).open();
}
