/**
 * The fields of one project. The settings page and the dialog opened from a
 * project's tab both draw these, so neither can offer less than the other.
 */
import { Setting } from 'obsidian';

import type { ProjectWorkspace } from '../../core/context/types';
import { t } from '../../i18n/i18n';

export function parseProjectList(value: string): string[] {
  return value
    .split(/[,\n]/)
    .map((entry) => entry.trim())
    .filter((entry) => entry.length > 0);
}

function addTextSetting(
  container: HTMLElement,
  label: string,
  value: string,
  onChange: (value: string) => void | Promise<void>,
  placeholder = '',
): void {
  new Setting(container)
    .setName(label)
    .addText((text) => {
      text.inputEl.setAttribute('aria-label', label);
      text.setValue(value);
      if (placeholder) {
        text.setPlaceholder(placeholder);
      }
      text.onChange(onChange);
    });
}

function addTextAreaSetting(
  container: HTMLElement,
  label: string,
  value: string,
  onChange: (value: string) => void | Promise<void>,
  description?: string,
): void {
  const setting = new Setting(container)
    .setName(label)
    .addTextArea((textArea) => {
      textArea.inputEl.setAttribute('aria-label', label);
      textArea.inputEl.rows = 3;
      textArea.setValue(value).onChange(onChange);
    });
  if (description) setting.setDesc(description);
  setting.settingEl.addClass('grimoire-settings-textarea-row');
}

export function renderProjectWorkspaceFields(
  container: HTMLElement,
  workspace: ProjectWorkspace,
  onChange: (patch: Partial<ProjectWorkspace>) => void | Promise<void>,
): void {
  addTextSetting(container, t('settings.projectWorkspaces.workspaceName'), workspace.name,
    (value) => onChange({ name: value }), t('settings.projectWorkspaces.new'));
  addTextSetting(container, t('settings.projectWorkspaces.workingFolder'), workspace.workingFolder ?? '',
    (value) => onChange({ workingFolder: value }), t('settings.projectWorkspaces.workingFolderPlaceholder'));
  addTextAreaSetting(container, t('settings.projectWorkspaces.systemPrompt'), workspace.systemPrompt,
    (value) => onChange({ systemPrompt: value }));
  addTextAreaSetting(container, t('settings.projectWorkspaces.vaultFolders'), workspace.vaultFolders.join('\n'),
    (value) => onChange({ vaultFolders: parseProjectList(value) }),
    t('settings.projectWorkspaces.vaultFoldersDesc'));
  addTextAreaSetting(container, t('settings.projectWorkspaces.vaultFiles'), workspace.vaultFiles.join('\n'),
    (value) => onChange({ vaultFiles: parseProjectList(value) }));
  addTextAreaSetting(container, t('settings.projectWorkspaces.tags'), workspace.tags.join('\n'),
    (value) => onChange({ tags: parseProjectList(value) }));
  addTextAreaSetting(container, t('settings.projectWorkspaces.externalPaths'),
    workspace.externalContextPaths.join('\n'),
    (value) => onChange({ externalContextPaths: parseProjectList(value) }),
    t('settings.projectWorkspaces.externalPathsDesc'));
  addTextSetting(container, t('settings.projectWorkspaces.provider'), workspace.providerId ?? '',
    (value) => onChange({ providerId: value }));
  addTextSetting(container, t('settings.projectWorkspaces.model'), workspace.model ?? '',
    (value) => onChange({ model: value }));
}
