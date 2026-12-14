import path from 'node:path';

import type { CoreRunProject } from '@/core/next/CoreHttpClient';
import type GrimoirePlugin from '@/main';
import { resolveClaudeProjectLaunch } from '@/providers/claude/runtime/claudeProjectLaunch';
import { resolveProjectFolder } from '@/providers/shared/projectFolder';
import { getVaultPath } from '@/utils/path';

import type { CoreRoutedProviderId } from './CoreChatExecution';

const AGENT_NAMES: Record<CoreRoutedProviderId, string> = {
  antigravity: 'Antigravity',
  claude: 'Claude',
  codex: 'Codex',
};

/**
 * Where Core runs a project's turn, as a local turn of the same provider would.
 * `undefined` for the vault root; a folder that cannot be used throws.
 */
export async function coreRunProject(
  plugin: GrimoirePlugin,
  providerId: CoreRoutedProviderId,
  projectId: string | undefined,
): Promise<CoreRunProject | undefined> {
  if (!projectId) return undefined;
  const settings = plugin.settings.contextEngine;
  const vaultPath = getVaultPath(plugin.app);
  if (!vaultPath) return undefined;

  if (providerId === 'claude') {
    const launch = await resolveClaudeProjectLaunch(
      settings, projectId, vaultPath, plugin.settings.excludedFolders,
    );
    if (!launch) return undefined;
    return {
      workingFolder: launch.folder,
      additionalFolders: launch.referenceFolders.map(
        folder => path.relative(vaultPath, folder).replace(/\\/g, '/'),
      ),
      deny: [...launch.deny],
      ask: [...launch.ask],
      rootMarker: plugin.app.vault.configDir,
    };
  }

  const project = await resolveProjectFolder(settings, projectId, vaultPath, AGENT_NAMES[providerId]);
  return project
    ? { workingFolder: project.folder, rootMarker: plugin.app.vault.configDir }
    : undefined;
}
