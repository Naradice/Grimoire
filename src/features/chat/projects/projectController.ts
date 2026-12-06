import { Menu, Notice } from 'obsidian';

import { getProjectLabel, openProjectForFolder } from '../../../core/context/projectScope';
import { ProjectWorkspaceStore } from '../../../core/context/ProjectWorkspaceStore';
import { t } from '../../../i18n/i18n';
import type GrimoirePlugin from '../../../main';
import type { TabManager } from '../tabs/TabManager';
import { editProject, pickProjectFolder } from './ProjectModals';

/** Gives a folder a project tab and goes to it. */
export async function addProject(
  plugin: GrimoirePlugin,
  manager: TabManager,
  folder: string,
): Promise<void> {
  const settings = plugin.settings.contextEngine;
  if (!settings) return;
  const projectId = openProjectForFolder(settings, folder);
  if (!projectId) return;
  await plugin.saveSettings();
  plugin.refreshProjects();
  await manager.selectProject(projectId);
}

/**
 * Takes a project's tab away. Its settings, folder and conversations stay, so
 * adding the folder again brings it back. Refused while a chat of its is working
 * in any view.
 */
export async function closeProject(plugin: GrimoirePlugin, projectId: string): Promise<boolean> {
  const managers = plugin.getAllViews()
    .map(view => view.getTabManager())
    .filter((manager): manager is TabManager => !!manager);
  if (managers.some(manager => manager.isProjectBusy(projectId))) return false;
  for (const manager of managers) {
    await manager.releaseProject(projectId);
  }

  const settings = plugin.settings.contextEngine;
  const workspace = settings?.projectWorkspaces.find(candidate => candidate.id === projectId);
  if (!settings || !workspace) return false;
  workspace.closed = true;
  if (settings.activeProjectWorkspaceId === projectId) {
    settings.activeProjectWorkspaceId = '';
  }
  await plugin.saveSettings();
  plugin.refreshProjects();
  return true;
}

function showBelow(menu: Menu, anchor: HTMLElement): void {
  const rect = anchor.getBoundingClientRect?.();
  menu.showAtPosition({ x: rect?.left ?? 0, y: rect?.bottom ?? 0 });
}

function report(work: Promise<unknown>): void {
  void work.catch(() => new Notice(t('settings.projectWorkspaces.changeFailed')));
}

/** The add control: straight to the folders, unless a closed project can come back. */
export function showAddProject(plugin: GrimoirePlugin, manager: TabManager, anchor: HTMLElement): void {
  const add = (folder: string) => report(addProject(plugin, manager, folder));
  const choose = () => pickProjectFolder(plugin.app, add);
  const closed = ProjectWorkspaceStore
    .normalizeWorkspaceList(plugin.settings.contextEngine?.projectWorkspaces)
    .filter(workspace => workspace.closed && workspace.workingFolder);
  if (closed.length === 0) {
    choose();
    return;
  }

  const menu = new Menu();
  for (const project of closed) {
    menu.addItem(item => item
      .setTitle(t('chat.ui.projects.reopen', { name: getProjectLabel(project) }))
      .onClick(() => add(project.workingFolder ?? '')));
  }
  menu.addSeparator();
  menu.addItem(item => item.setTitle(t('chat.ui.projects.chooseFolder')).onClick(choose));
  showBelow(menu, anchor);
}

export function showProjectActions(plugin: GrimoirePlugin, projectId: string, anchor: HTMLElement): void {
  const find = () => plugin.settings.contextEngine?.projectWorkspaces
    .find(candidate => candidate.id === projectId);
  if (!find()) return;

  const menu = new Menu();
  menu.addItem(item => item.setTitle(t('chat.ui.projects.edit')).onClick(() => {
    const project = find();
    if (!project) return;
    editProject(plugin.app, project, (next) => {
      const settings = plugin.settings.contextEngine;
      const index = settings?.projectWorkspaces.findIndex(candidate => candidate.id === projectId) ?? -1;
      if (!settings || index < 0) return;
      settings.projectWorkspaces[index] = { ...next, id: projectId };
      plugin.refreshProjects();
      report(plugin.saveSettings());
    });
  }));
  menu.addItem(item => item.setTitle(t('chat.ui.projects.close')).onClick(() => {
    report(closeProject(plugin, projectId).then((closed) => {
      if (!closed) new Notice(t('chat.ui.projects.busy'));
    }));
  }));
  showBelow(menu, anchor);
}
