import type { Conversation } from '../types';
import type { ContextEngineSettings } from '../types/settings';
import { ProjectWorkspaceStore } from './ProjectWorkspaceStore';
import type { ProjectWorkspace } from './types';

/**
 * A project is a workspace that names a working folder. Conversations started
 * under one belong to it for good; a workspace without a folder stays what it
 * was, extra context for whatever is being written.
 */
type ProjectSettings = Pick<ContextEngineSettings, 'projectWorkspaces' | 'activeProjectWorkspaceId'>;

export function getActiveProject(settings: ProjectSettings | undefined): ProjectWorkspace | null {
  if (!settings) return null;
  const active = new ProjectWorkspaceStore(settings).getActiveWorkspace();
  return active?.workingFolder ? active : null;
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
