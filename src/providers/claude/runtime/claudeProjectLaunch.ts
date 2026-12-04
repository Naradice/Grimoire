/**
 * Where a project's Claude turns run, and what the vault root still forbids
 * there.
 *
 * Claude Code reads permission settings from its working directory only, so a
 * turn started in a project folder would drop every rule written at the vault
 * root. Its `deny` and `ask` rules are read here and handed to the SDK, with
 * paths re-anchored to the root. `allow` is not inherited: a project grants its
 * own. Anything that cannot be read or converted refuses the launch, because
 * the CLI accepts a malformed rule in silence.
 */
import * as fs from 'fs/promises';
import * as path from 'path';

import { normalizeWorkingFolder } from '../../../core/context/workingFolder';
import type { ContextEngineSettings } from '../../../core/types/settings';
import { t } from '../../../i18n/i18n';
import { isRecord } from '../../../utils/records';
import { ClaudeLaunchRefusedError } from './ClaudeLaunchRefusedError';

export interface ClaudeProjectLaunch {
  /** Vault-relative, with forward slashes. */
  readonly folder: string;
  readonly workingDirectory: string;
  readonly deny: readonly string[];
  readonly ask: readonly string[];
  /** Rules the folder's own local settings allow without asking. */
  readonly localAllow: readonly string[];
  /** The root has hooks, which do not run in the folder. */
  readonly skipsRootHooks: boolean;
}

const ROOT_SETTINGS = ['.claude/settings.json', '.claude/settings.local.json'];

/** The tools whose rule specifier is a path. */
const PATH_TOOLS = new Set([
  'Read', 'Edit', 'Write', 'MultiEdit', 'NotebookEdit', 'NotebookRead', 'Glob', 'Grep', 'LS',
]);

/** `null` for anything that runs at the vault root. */
export async function resolveClaudeProjectLaunch(
  settings: Pick<ContextEngineSettings, 'projectWorkspaces'> | undefined,
  projectId: string | null | undefined,
  vaultPath: string,
): Promise<ClaudeProjectLaunch | null> {
  if (!projectId) return null;
  const configured = settings?.projectWorkspaces?.find(workspace => workspace.id === projectId)
    ?.workingFolder;
  if (!configured) return null;

  const folder = normalizeWorkingFolder(configured);
  const workingDirectory = folder ? path.join(vaultPath, folder) : '';
  if (!folder || !await isDirectory(workingDirectory)) {
    throw new ClaudeLaunchRefusedError(
      t('chat.ui.projects.claudeFolderMissing', { folder: configured }),
    );
  }

  const deny = new Set<string>();
  const ask = new Set<string>();
  let skipsRootHooks = false;
  for (const file of ROOT_SETTINGS) {
    const root = await readSettings(path.join(vaultPath, file), file);
    if (!root) continue;
    if (isRecord(root.hooks) && Object.keys(root.hooks).length > 0) skipsRootHooks = true;
    for (const [list, target] of [['deny', deny], ['ask', ask]] as const) {
      for (const rule of readRules(root, list, file)) {
        for (const inherited of inheritRule(rule, vaultPath, file)) target.add(inherited);
      }
    }
  }

  return {
    folder,
    workingDirectory,
    deny: [...deny],
    ask: [...ask],
    localAllow: await readLocalAllow(workingDirectory),
    skipsRootHooks,
  };
}

/**
 * A root rule as it has to be written for a turn running elsewhere. Rules with
 * no path pass through. A `Bash` rule matches the command's text, so a relative
 * path inside one is left as written.
 */
export function inheritRule(rule: string, vaultPath: string, file: string): string[] {
  const refuse = (): never => {
    throw new ClaudeLaunchRefusedError(t('chat.ui.projects.claudeRuleUnsupported', { rule, file }));
  };
  const match = /^([A-Za-z_][A-Za-z0-9_*-]*)(?:\(([\s\S]*)\))?$/.exec(rule);
  if (!match) return refuse();
  const [, tool, spec] = match;
  if (spec === undefined) return [rule];
  if (!spec.trim()) return refuse();
  if (!PATH_TOOLS.has(tool)) return [rule];
  if (spec.startsWith('!') || /\\(?![()])/.test(spec) || !hasBalancedParentheses(spec)) {
    return refuse();
  }
  if (spec.startsWith('//') || spec === '~' || spec.startsWith('~/')) return [rule];

  const drive = /^([A-Za-z]):(\/[\s\S]*)$/.exec(spec);
  // Kept as written too: adding a second spelling can only restrict more.
  if (drive) return [rule, `${tool}(//${drive[1].toLowerCase()}${drive[2]})`];

  const root = toRootPattern(vaultPath);
  const anchored = spec.startsWith('./') ? spec.slice(2) : spec.startsWith('/') ? spec.slice(1) : null;
  const body = (anchored ?? spec).replace(/\/+$/, '');
  let converted: string;
  if (anchored !== null) {
    converted = body ? `${root}/${body}` : root;
  } else {
    if (!body || body === '.' || body === '..') return refuse();
    // A bare name matches at any depth, as it does at the root.
    converted = body.includes('/') ? `${root}/${body}` : `${root}/**/${body}`;
  }
  return [`${tool}(${spec.endsWith('/') || !body ? `${converted}/**` : converted})`];
}

/** The vault root in the form Claude Code reads as an absolute rule path. */
function toRootPattern(vaultPath: string): string {
  const posix = vaultPath.replace(/\\/g, '/').replace(/\/+$/, '');
  const drive = /^([A-Za-z]):(\/.*)?$/.exec(posix);
  // A network share has no such form, and glob characters in the vault's own
  // path would be read as a pattern.
  if (/[*?[\]]/.test(posix) || (!drive && (!posix.startsWith('/') || posix.startsWith('//')))) {
    throw new ClaudeLaunchRefusedError(t('chat.ui.projects.claudeVaultPath'));
  }
  return drive ? `//${drive[1].toLowerCase()}${drive[2] ?? ''}` : `/${posix}`;
}

function hasBalancedParentheses(spec: string): boolean {
  let depth = 0;
  for (const character of spec.replace(/\\[()]/g, '')) {
    if (character === '(') depth += 1;
    if (character === ')' && --depth < 0) return false;
  }
  return depth === 0;
}

async function isDirectory(target: string): Promise<boolean> {
  try {
    return (await fs.stat(target)).isDirectory();
  } catch {
    return false;
  }
}

function unreadable(file: string): ClaudeLaunchRefusedError {
  return new ClaudeLaunchRefusedError(t('chat.ui.projects.claudeSettingsUnreadable', { file }));
}

async function readSettings(target: string, file: string): Promise<Record<string, unknown> | null> {
  let content: string;
  try {
    content = await fs.readFile(target, 'utf-8');
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return null;
    throw unreadable(file);
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(content.replace(/^\uFEFF/, ''));
  } catch {
    throw unreadable(file);
  }
  if (!isRecord(parsed)) throw unreadable(file);
  return parsed;
}

function readRules(settings: Record<string, unknown>, list: string, file: string): string[] {
  const permissions = settings.permissions;
  if (permissions === undefined) return [];
  if (!isRecord(permissions)) throw unreadable(file);
  const rules = permissions[list];
  if (rules === undefined) return [];
  if (!Array.isArray(rules) || !rules.every((rule): rule is string => typeof rule === 'string')) {
    throw unreadable(file);
  }
  return rules;
}

/** For telling the person only; the CLI reads the file itself. */
async function readLocalAllow(workingDirectory: string): Promise<string[]> {
  const file = '.claude/settings.local.json';
  try {
    const settings = await readSettings(path.join(workingDirectory, file), file);
    return settings ? readRules(settings, 'allow', file) : [];
  } catch {
    return [];
  }
}
