/**
 * Where a note opened from a chat goes.
 *
 * With the chat in one pane of a split main area, Obsidian opens a note in that
 * same pane, because the click made it the active one. The note then covers the
 * conversation that pointed at it and has to be dragged across by hand.
 */

import type { App, TFile, Workspace, WorkspaceLeaf } from 'obsidian';

import { VIEW_TYPE_GRIMOIRE } from '../core/types/chat';

/** The views that show a file for reading, rather than something about one. */
const FILE_VIEW_TYPES = new Set(['markdown', 'canvas', 'pdf', 'image', 'video', 'audio', 'bases']);

function activeTime(leaf: WorkspaceLeaf): number {
  // Not in the published typings; a leaf without it simply ranks last.
  return (leaf as { activeTime?: number }).activeTime ?? 0;
}

function latest(leaves: readonly WorkspaceLeaf[]): WorkspaceLeaf | null {
  return leaves.reduce<WorkspaceLeaf | null>(
    (best, leaf) => (!best || activeTime(leaf) > activeTime(best) ? leaf : best),
    null,
  );
}

/** The main-area leaves in panes without a chat, where there is a chat among the others. */
function leavesBesideChat(workspace: Workspace): WorkspaceLeaf[] {
  const leaves: WorkspaceLeaf[] = [];
  workspace.iterateRootLeaves?.((leaf) => {
    leaves.push(leaf);
  });
  const chatPanes = new Set(leaves
    .filter(leaf => leaf.getViewState().type === VIEW_TYPE_GRIMOIRE)
    .map(leaf => leaf.parent));
  // A chat docked in a sidebar covers nothing, so Obsidian's choice stands.
  if (chatPanes.size === 0) return [];
  return leaves.filter(leaf => !chatPanes.has(leaf.parent));
}

/**
 * Opens a file in a pane that has no chat in it: the tab already showing it, or
 * a new tab in the pane used last.
 *
 * Null where there is no such pane, which leaves the caller to open the file the
 * way it did before. Decided before anything is awaited, so that fallback runs
 * within the click.
 */
export function openFileBesideChat(
  app: App,
  file: TFile,
  subpath?: string,
): Promise<void> | null {
  const { workspace } = app;
  const beside = leavesBesideChat(workspace);
  const showing = latest(beside.filter((leaf) => {
    const view = leaf.getViewState();
    return FILE_VIEW_TYPES.has(view.type) && view.state?.file === file.path;
  }));
  const anchor = showing ?? latest(beside);
  if (!anchor) return null;

  // A new tab is created in the most recent leaf's pane, so make that this one.
  workspace.setActiveLeaf(anchor, { focus: false });
  const leaf = showing ?? workspace.getLeaf('tab');
  return (async (): Promise<void> => {
    await leaf.openFile(file, { active: true, ...(subpath ? { eState: { subpath } } : {}) });
    await workspace.revealLeaf(leaf);
  })();
}
