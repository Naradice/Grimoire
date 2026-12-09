import { readFileSync, realpathSync } from 'node:fs';
import { homedir } from 'node:os';
import * as path from 'node:path';

/**
 * Whether Gemini CLI trusts a folder, read the way the CLI reads it.
 *
 * It matters because the CLI starts **no stdio MCP server** in a folder it does
 * not trust, and says nothing over ACP when it skips one: the servers a client
 * passes to `session/new` are merged into the config and then dropped by
 * `McpClientManager`, which returns early on an untrusted folder. The Grimoire
 * tool relay is a stdio server, so in an untrusted vault the model is told about
 * tools it was never given (T-127).
 *
 * Read from the installed CLI's source (0.73.0, `packages/core/src/utils/trust.ts`
 * and `packages/cli/src/config/trustedFolders.ts`), **not measured against a
 * running CLI**:
 *
 * - `GEMINI_RESTRICTED_MODE=true` or `GEMINI_CLI_TRUST_WORKSPACE=false` distrust;
 *   `GEMINI_CLI_TRUST_WORKSPACE=true` (also what `--skip-trust` sets) trusts.
 * - `security.folderTrust.enabled` defaults to on; off trusts every folder. The
 *   system settings file overrides the user's.
 * - Otherwise `trustedFolders.json` decides by its longest matching rule;
 *   `TRUST_PARENT` covers the rule's parent folder. No matching rule is untrusted.
 *
 * An IDE companion can also answer for trust; Grimoire launches the CLI without
 * one, so that source is not read.
 */
export interface GeminiFolderTrustSources {
  /** The environment the CLI is launched with. */
  readonly env: Readonly<Record<string, string | undefined>>;
  readonly homeDir?: string;
  readonly platform?: NodeJS.Platform;
  /** The text of a file, or undefined when it cannot be read. */
  readonly readFile?: (filePath: string) => string | undefined;
  readonly realPath?: (filePath: string) => string;
}

export function isGeminiFolderTrusted(folder: string, sources: GeminiFolderTrustSources): boolean {
  const { env } = sources;
  if (env.GEMINI_RESTRICTED_MODE === 'true' || env.GEMINI_CLI_TRUST_WORKSPACE === 'false') {
    return false;
  }
  if (env.GEMINI_CLI_TRUST_WORKSPACE === 'true') {
    return true;
  }
  const platform = sources.platform ?? process.platform;
  const readFile = sources.readFile ?? readTextFile;
  const geminiDir = path.join(env.GEMINI_CLI_HOME || sources.homeDir || homedir(), '.gemini');

  if (!folderTrustEnabled(platform, env, geminiDir, readFile)) {
    return true;
  }

  const rulesPath = env.GEMINI_CLI_TRUSTED_FOLDERS_PATH || path.join(geminiDir, 'trustedFolders.json');
  const rules = parseJsonObject(readFile(rulesPath));
  if (!rules) return false;

  const realPath = sources.realPath ?? safeRealPath;
  const location = normalize(realPath(folder), platform);
  let longest = -1;
  let level: string | undefined;
  for (const [rulePath, trustLevel] of Object.entries(rules)) {
    if (trustLevel !== 'TRUST_FOLDER' && trustLevel !== 'TRUST_PARENT' && trustLevel !== 'DO_NOT_TRUST') {
      continue;
    }
    const effective = trustLevel === 'TRUST_PARENT' ? pathFor(platform).dirname(rulePath) : rulePath;
    if (isSubpath(normalize(realPath(effective), platform), location) && rulePath.length > longest) {
      longest = rulePath.length;
      level = trustLevel;
    }
  }
  return level === 'TRUST_FOLDER' || level === 'TRUST_PARENT';
}

function folderTrustEnabled(
  platform: NodeJS.Platform,
  env: Readonly<Record<string, string | undefined>>,
  geminiDir: string,
  readFile: (filePath: string) => string | undefined,
): boolean {
  const systemPath = env.GEMINI_CLI_SYSTEM_SETTINGS_PATH || systemSettingsPath(platform);
  for (const file of [systemPath, path.join(geminiDir, 'settings.json')]) {
    const enabled = readFolderTrustSetting(parseJsonObject(readFile(file)));
    if (enabled !== undefined) return enabled;
  }
  return true;
}

function readFolderTrustSetting(settings: Record<string, unknown> | undefined): boolean | undefined {
  const security = settings?.security;
  if (!isRecord(security)) return undefined;
  const folderTrust = security.folderTrust;
  if (!isRecord(folderTrust)) return undefined;
  return typeof folderTrust.enabled === 'boolean' ? folderTrust.enabled : undefined;
}

function systemSettingsPath(platform: NodeJS.Platform): string {
  if (platform === 'darwin') return '/Library/Application Support/GeminiCli/settings.json';
  if (platform === 'win32') return 'C:\\ProgramData\\gemini-cli\\settings.json';
  return '/etc/gemini-cli/settings.json';
}

function pathFor(platform: NodeJS.Platform): typeof path.posix {
  return platform === 'win32' ? path.win32 : path.posix;
}

function normalize(location: string, platform: NodeJS.Platform): string {
  const absolute = pathFor(platform).resolve(location);
  return platform === 'win32' || platform === 'darwin' ? absolute.toLowerCase() : absolute;
}

function isSubpath(parent: string, child: string): boolean {
  if (parent === child) return true;
  const separator = parent.includes('\\') ? '\\' : '/';
  const base = parent.endsWith(separator) ? parent : parent + separator;
  return child.startsWith(base);
}

/** Comments are allowed in the CLI's settings files; line and block comments are stripped. */
function parseJsonObject(text: string | undefined): Record<string, unknown> | undefined {
  if (text === undefined) return undefined;
  try {
    const parsed: unknown = JSON.parse(stripJsonComments(text));
    return isRecord(parsed) ? parsed : undefined;
  } catch {
    return undefined;
  }
}

function stripJsonComments(text: string): string {
  let out = '';
  let inString = false;
  for (let i = 0; i < text.length; i += 1) {
    const char = text[i];
    if (inString) {
      out += char;
      if (char === '\\') {
        out += text[i + 1] ?? '';
        i += 1;
      } else if (char === '"') {
        inString = false;
      }
      continue;
    }
    if (char === '"') {
      inString = true;
      out += char;
    } else if (char === '/' && text[i + 1] === '/') {
      while (i < text.length && text[i] !== '\n') i += 1;
      out += '\n';
    } else if (char === '/' && text[i + 1] === '*') {
      i += 2;
      while (i < text.length && !(text[i] === '*' && text[i + 1] === '/')) i += 1;
      i += 1;
    } else {
      out += char;
    }
  }
  return out;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function readTextFile(filePath: string): string | undefined {
  try {
    return readFileSync(filePath, 'utf8');
  } catch {
    return undefined;
  }
}

function safeRealPath(filePath: string): string {
  try {
    return realpathSync(filePath);
  } catch {
    return filePath;
  }
}
