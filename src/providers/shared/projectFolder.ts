/**
 * The folder a project's turns run in, for every provider that starts its CLI
 * there. `null` means the vault root. A folder that is configured and cannot be
 * used refuses the turn: running it at the root instead would be a different
 * turn from the one asked for.
 */
import * as fs from 'fs/promises';
import * as path from 'path';

import { isPathInExcludedFolder } from '../../core/context/exclusions';
import { normalizeWorkingFolder } from '../../core/context/workingFolder';
import type { ContextEngineSettings } from '../../core/types/settings';
import { t } from '../../i18n/i18n';

/**
 * A turn Grimoire will not start, for a reason the person can act on. The
 * message is written for them, so it may reach the chat.
 */
export class ProjectLaunchRefusedError extends Error {}

export interface ProjectFolder {
  /** Vault-relative, with forward slashes. */
  readonly folder: string;
  readonly workingDirectory: string;
}

export async function resolveProjectFolder(
  settings: Pick<ContextEngineSettings, 'projectWorkspaces'> | undefined,
  projectId: string | null | undefined,
  vaultPath: string,
  agent: string,
): Promise<ProjectFolder | null> {
  if (!projectId) return null;
  const configured = settings?.projectWorkspaces?.find(workspace => workspace.id === projectId)
    ?.workingFolder;
  if (!configured) return null;

  const folder = normalizeWorkingFolder(configured);
  const workingDirectory = folder ? path.join(vaultPath, folder) : '';
  if (!folder || !await isDirectory(workingDirectory)) {
    throw new ProjectLaunchRefusedError(
      t('chat.ui.projects.folderMissing', { folder: configured, agent }),
    );
  }
  return { folder, workingDirectory };
}

/**
 * The workspace's vault folders, as places a CLI started in the project folder
 * may be given. A missing or excluded one is left out, and so is one the working
 * folder already holds.
 */
export async function projectReferenceFolders(
  settings: Pick<ContextEngineSettings, 'projectWorkspaces'> | undefined,
  projectId: string | null | undefined,
  vaultPath: string,
  workingFolder: string,
  excludedFolders: readonly string[] | undefined,
): Promise<string[]> {
  const configured = settings?.projectWorkspaces?.find(workspace => workspace.id === projectId)
    ?.vaultFolders ?? [];
  const found = new Set<string>();
  for (const entry of configured) {
    const folder = normalizeWorkingFolder(entry);
    if (!folder
      || isPathInExcludedFolder(folder, [workingFolder])
      || isPathInExcludedFolder(folder, [...excludedFolders ?? []])) continue;
    const target = path.join(vaultPath, folder);
    if (await isDirectory(target)) found.add(target);
  }
  return [...found];
}

/** Whether the vault root holds any of these instruction files or filled folders. */
export async function vaultRootHasInstructions(
  vaultPath: string,
  files: readonly string[],
  folders: readonly string[] = [],
): Promise<boolean> {
  for (const file of files) {
    try {
      if ((await fs.stat(path.join(vaultPath, file))).isFile()) return true;
    } catch {
      // Not there.
    }
  }
  for (const folder of folders) {
    try {
      if ((await fs.readdir(path.join(vaultPath, folder))).length > 0) return true;
    } catch {
      // Not there.
    }
  }
  return false;
}

export async function isDirectory(target: string): Promise<boolean> {
  try {
    return (await fs.stat(target)).isDirectory();
  } catch {
    return false;
  }
}
