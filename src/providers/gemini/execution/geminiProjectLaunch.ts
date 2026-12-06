/**
 * Where a Gemini turn runs when its chat is in a project with a working folder.
 *
 * Read from the source of Gemini CLI 0.72.0, not measured against a running one:
 * workspace settings, skills, commands and saved sessions all belong to the
 * directory the session is opened in, and `GEMINI.md` is looked for upward only
 * as far as a `.git`, but also in every `--include-directories` folder. So a vault
 * root with instructions is included, which brings them along, and what could not be
 * brought along either keeps the session where it was saved or stops the turn.
 */
import * as fs from 'fs/promises';
import * as path from 'path';

import type { ContextEngineSettings } from '../../../core/types/settings';
import { t } from '../../../i18n/i18n';
import {
  isDirectory,
  ProjectLaunchRefusedError,
  projectReferenceFolders,
  resolveProjectFolder,
  vaultRootHasInstructions,
} from '../../shared/projectFolder';

export interface GeminiPlacementRequest {
  readonly projectId?: string;
  /** Whether the turn continues a saved session. */
  readonly resuming: boolean;
  /** The vault-relative folder that session was opened in; absent at the root. */
  readonly sessionFolder?: string;
}

export interface GeminiPlacement {
  /** Vault-relative, with forward slashes. */
  readonly folder: string;
  readonly workingDirectory: string;
  readonly vaultPath: string;
  /** Added to the session beside the folder. */
  readonly includedFolders: readonly string[];
}

/** `null` means the vault root. */
export async function placeGeminiTurn(
  settings: Pick<ContextEngineSettings, 'projectWorkspaces'> | undefined,
  request: GeminiPlacementRequest,
  vaultPath: string,
  excludedFolders?: readonly string[],
): Promise<GeminiPlacement | null> {
  let place: { folder: string; workingDirectory: string } | null = null;
  if (request.resuming) {
    // The CLI saves a session under the directory it was opened in and cannot
    // load it from another, so a chat stays where it began.
    if (!request.sessionFolder) return null;
    const workingDirectory = path.join(vaultPath, request.sessionFolder);
    if (await isDirectory(workingDirectory)) {
      place = { folder: request.sessionFolder, workingDirectory };
    }
  }
  place ??= await resolveProjectFolder(settings, request.projectId, vaultPath, 'Gemini');
  if (!place) return null;

  const rules = await vaultRootRestrictions(vaultPath);
  if (rules.length > 0) {
    throw new ProjectLaunchRefusedError(
      t('chat.ui.projects.geminiRootRules', { rules: rules.join(', ') }),
    );
  }
  // The whole vault only where its root has instructions to bring along;
  // otherwise just the folders the project names.
  const wanted = [
    ...(await vaultRootHasInstructions(vaultPath, ['GEMINI.md', 'AGENTS.md']) ? [vaultPath] : []),
    ...await projectReferenceFolders(
      settings, request.projectId, vaultPath, place.folder, excludedFolders,
    ),
  ];
  // The CLI splits an included path at commas.
  if (wanted.length > 0 && vaultPath.includes(',')) {
    throw new ProjectLaunchRefusedError(t('chat.ui.projects.geminiVaultComma'));
  }
  const includedFolders = wanted.filter(folder => !folder.includes(','));
  return { ...place, vaultPath, includedFolders };
}

/** Settings that take something away, including the names older versions used. */
const RESTRICTING_KEYS = [
  'tools.core',
  'tools.exclude',
  'tools.confirmationRequired',
  'tools.sandbox',
  'mcp.allowed',
  'mcp.excluded',
  'security',
  'policyPaths',
  'adminPolicyPaths',
  'coreTools',
  'excludeTools',
  'sandbox',
] as const;

const SETTINGS_FILE = '.gemini/settings.json';
const IGNORE_FILE = '.geminiignore';

/**
 * What the vault root restricts that a session opened in a folder would not
 * read. A file that is there and cannot be read or understood counts: it may
 * hold exactly that.
 */
async function vaultRootRestrictions(vaultPath: string): Promise<string[]> {
  const found: string[] = [];
  try {
    const content = await readIfPresent(path.join(vaultPath, SETTINGS_FILE));
    if (content?.trim()) {
      const settings: unknown = JSON.parse(withoutComments(content));
      for (const key of RESTRICTING_KEYS) {
        if (valueAt(settings, key) !== undefined) found.push(`${SETTINGS_FILE}: ${key}`);
      }
    }
  } catch {
    found.push(SETTINGS_FILE);
  }
  try {
    const ignored = await readIfPresent(path.join(vaultPath, IGNORE_FILE));
    if (ignored?.split('\n').some(line => line.trim() && !line.trim().startsWith('#'))) {
      found.push(IGNORE_FILE);
    }
  } catch {
    found.push(IGNORE_FILE);
  }
  return found;
}

async function readIfPresent(file: string): Promise<string | null> {
  try {
    return await fs.readFile(file, 'utf-8');
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return null;
    throw error;
  }
}

/** Gemini CLI accepts comments in its settings; strings are matched first so they are kept. */
function withoutComments(json: string): string {
  return json.replace(
    /("(?:\\.|[^"\\])*")|\/\/[^\n]*|\/\*[\s\S]*?\*\//g,
    (_match, quoted: string | undefined) => quoted ?? '',
  );
}

function valueAt(root: unknown, dotted: string): unknown {
  return dotted.split('.').reduce<unknown>(
    (node, key) => (node && typeof node === 'object' ? (node as Record<string, unknown>)[key] : undefined),
    root,
  );
}
