/**
 * The folder a project's turns run in, for every provider that starts its CLI
 * there. `null` means the vault root. A folder that is configured and cannot be
 * used refuses the turn: running it at the root instead would be a different
 * turn from the one asked for.
 */
import * as fs from 'fs/promises';
import * as path from 'path';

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

export async function isDirectory(target: string): Promise<boolean> {
  try {
    return (await fs.stat(target)).isDirectory();
  } catch {
    return false;
  }
}
