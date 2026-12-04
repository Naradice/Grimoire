import type { Conversation } from '../types';
import type { ContextEngineSettings } from '../types/settings';
import { ProjectWorkspaceStore } from './ProjectWorkspaceStore';
import type { ProjectWorkspace } from './types';
import { normalizeWorkingFolder } from './workingFolder';

/**
 * A project is a workspace that names a working folder. Conversations started
 * under one belong to it for good; a workspace without a folder stays what it
 * was, extra context for whatever is being written.
 */
type ProjectSettings = Pick<ContextEngineSettings, 'projectWorkspaces' | 'activeProjectWorkspaceId'>;

function isOpenProject(workspace: ProjectWorkspace | null | undefined): workspace is ProjectWorkspace {
  return !!workspace?.workingFolder && !workspace.closed;
}

/** The projects that have a tab, in the order they were added. */
export function getOpenProjects(settings: ProjectSettings | undefined): ProjectWorkspace[] {
  if (!settings) return [];
  return ProjectWorkspaceStore.normalizeWorkspaceList(settings.projectWorkspaces).filter(isOpenProject);
}

export function getActiveProject(settings: ProjectSettings | undefined): ProjectWorkspace | null {
  if (!settings) return null;
  const active = new ProjectWorkspaceStore(settings).getActiveWorkspace();
  return isOpenProject(active) ? active : null;
}

/**
 * Where something filed under `projectId` is shown. A project that is gone, or
 * has no tab, leaves it with the whole vault.
 */
export function resolveProjectScope(
  settings: ProjectSettings | undefined,
  projectId: string | null | undefined,
): string | null {
  if (!settings || !projectId) return null;
  return getOpenProjects(settings).some(project => project.id === projectId) ? projectId : null;
}

/** What a project is called where a name has to be shown. */
export function getProjectLabel(project: ProjectWorkspace): string {
  return project.name || project.workingFolder?.split('/').pop() || project.id;
}

/**
 * Moves the selection to a scope. Going to the whole vault keeps a selected
 * workspace that is not a project: it was never a tab.
 */
export function selectProjectScope(settings: ProjectSettings, projectId: string | null): boolean {
  const next = projectId ?? (getActiveProject(settings) ? '' : settings.activeProjectWorkspaceId);
  if (next === settings.activeProjectWorkspaceId) return false;
  settings.activeProjectWorkspaceId = next;
  return true;
}

/**
 * Gives a folder a project tab: the one it had if there is one, a new one
 * otherwise. Answers its id, or `null` for a folder that cannot be a project.
 */
export function openProjectForFolder(settings: ProjectSettings, folder: string): string | null {
  const workingFolder = normalizeWorkingFolder(folder);
  if (!workingFolder) return null;
  const existing = settings.projectWorkspaces.find(workspace => workspace.workingFolder === workingFolder);
  if (existing) {
    delete existing.closed;
    return existing.id;
  }
  const workspace = ProjectWorkspaceStore.normalizeWorkspace({ workingFolder });
  settings.projectWorkspaces.push(workspace);
  return workspace.id;
}

/** `null` is the whole-vault scope: the conversations that belong to no project. */
export function isInProjectScope(
  conversation: Pick<Conversation, 'projectId'>,
  projectId: string | null,
): boolean {
  return projectId ? conversation.projectId === projectId : !conversation.projectId;
}

/**
 * The workspace whose context goes with the next turn. A conversation that
 * exists keeps its own project; the selection only speaks for one that has not
 * been created yet, or through a workspace that is not a project.
 */
export function resolveTurnWorkspace(
  settings: ProjectSettings | undefined,
  conversation: Pick<Conversation, 'projectId'> | null | undefined,
): ProjectWorkspace | null {
  if (!settings) return null;
  const store = new ProjectWorkspaceStore(settings);
  if (conversation?.projectId) return store.getWorkspaceById(conversation.projectId);
  const active = store.getActiveWorkspace();
  return conversation && active?.workingFolder ? null : active;
}

/** Follows a renamed folder, in place. Answers whether anything moved. */
export function renameWorkingFolders(
  workspaces: ProjectWorkspace[],
  oldPath: string,
  newPath: string,
): boolean {
  let moved = false;
  for (const workspace of workspaces) {
    const folder = workspace.workingFolder;
    if (!folder || (folder !== oldPath && !folder.startsWith(`${oldPath}/`))) continue;
    workspace.workingFolder = `${newPath}${folder.slice(oldPath.length)}`;
    moved = true;
  }
  return moved;
}
