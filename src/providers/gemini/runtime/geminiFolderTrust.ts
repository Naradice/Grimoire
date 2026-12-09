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
 * Read from the installed CLI's source (0.73.0, `packages/core/src/utils/trust.ts`,
 * `packages/core/src/config/storage.ts`, `packages/cli/src/config/settings.ts`
 * and `sandboxConfig.ts`), **not measured against a running CLI**:
 *
 * - `GEMINI_RESTRICTED_MODE=true` or `GEMINI_CLI_TRUST_WORKSPACE=false` distrust;
 *   `GEMINI_CLI_TRUST_WORKSPACE=true` (also what `--skip-trust` sets) trusts.
 * - `security.folderTrust.enabled` defaults to on; off trusts every folder. The
 *   settings are merged schema default < system defaults < user < system. The
 *   CLI skips a system or system-defaults file whose owner or write access it
 *   finds unsafe, which on Windows' default `C:\ProgramData` is always; where
 *   such a file changes the answer, the answer is `unknown`.
 * - Otherwise `trustedFolders.json` decides by its longest matching rule, the
 *   rule's path compared after the CLI normalises it; `TRUST_PARENT` covers the
 *   rule's parent folder. No matching rule is untrusted. The file sits in the
 *   CLI's global runtime folder, `~/.cache/.gemini` under `SANDBOX=sandbox-exec`.
 *
 * Where Grimoire's reading could differ from the CLI's, the answer is
 * `unknown` rather than a guess: a file the CLI would stop on (a broken or
 * unreadable `trustedFolders.json`, a trust level it does not know), a broken
 * settings file, a setting that is not a boolean, and a sandbox the CLI would
 * start and relaunch itself in, whose trust file and paths Grimoire cannot see.
 *
 * An IDE companion can also answer for trust; Grimoire launches the CLI without
 * one, so that source is not read.
 */
export type GeminiFolderTrust = 'trusted' | 'untrusted' | 'unknown';

export interface GeminiFolderTrustSources {
  /** The environment the CLI is launched with (`buildGeminiRuntimeEnv()`). */
  readonly env: Readonly<Record<string, string | undefined>>;
  /** The home folder when the environment names none. */
  readonly homeDir?: string;
  readonly platform?: NodeJS.Platform;
  /**
   * The text of a file, or undefined when there is no such file. Throws when
   * the file is there and cannot be read.
   */
  readonly readFile?: (filePath: string) => string | undefined;
  readonly realPath?: (filePath: string) => string;
}

type Env = Readonly<Record<string, string | undefined>>;
type ReadFile = (filePath: string) => string | undefined;

class Unknown extends Error {}

export function readGeminiFolderTrust(folder: string, sources: GeminiFolderTrustSources): GeminiFolderTrust {
  try {
    return readTrust(folder, sources) ? 'trusted' : 'untrusted';
  } catch (error) {
    if (error instanceof Unknown) return 'unknown';
    throw error;
  }
}

function readTrust(folder: string, sources: GeminiFolderTrustSources): boolean {
  const { env } = sources;
  if (env.GEMINI_RESTRICTED_MODE === 'true' || env.GEMINI_CLI_TRUST_WORKSPACE === 'false') {
    return false;
  }
  if (env.GEMINI_CLI_TRUST_WORKSPACE === 'true') {
    return true;
  }
  const platform = sources.platform ?? process.platform;
  const paths = pathFor(platform);
  const readFile = sources.readFile ?? readTextFile;
  const home = cliHomeDir(env, platform, sources.homeDir);
  const geminiDir = paths.join(home, '.gemini');

  const systemPath = env.GEMINI_CLI_SYSTEM_SETTINGS_PATH || systemSettingsPath(platform);
  const systemDefaultsPath = env.GEMINI_CLI_SYSTEM_DEFAULTS_PATH
    || paths.join(paths.dirname(systemPath), 'system-defaults.json');
  const systemDefaults = readSettings(readFile, systemDefaultsPath);
  const user = readSettings(readFile, paths.join(geminiDir, 'settings.json'));
  const system = readSettings(readFile, systemPath);
  // Lowest first, as the CLI merges them for its trust check.
  const settings = [systemDefaults, user, system];

  const enabled = folderTrustEnabled(settings);
  // The CLI reads a system file only when it and every folder above it are
  // owned by an administrator and not writable by others
  // (`isFileAndDirectorySecureSync`), and treats it as empty otherwise. Windows'
  // own `C:\ProgramData` lets Users write, so there it skips them by default.
  // Checking the ACLs would mean a PowerShell per turn; where a system file
  // changes the answer, the answer is not guessed (T-131).
  if (systemDefaults !== undefined || system !== undefined) {
    const withoutSystemFiles = [
      [undefined, user, system],
      [systemDefaults, user, undefined],
      [undefined, user, undefined],
    ];
    if (withoutSystemFiles.some(layers => folderTrustEnabled(layers) !== enabled)) {
      throw new Unknown();
    }
  }
  if (!enabled) {
    return true;
  }
  if (!env.SANDBOX && mayStartSandbox(env, [
    ...settings,
    // Merged only in a trusted folder; read anyway, as it could start one.
    readSettings(readFile, paths.join(folder, '.gemini', 'settings.json')),
  ])) {
    // The CLI would relaunch itself in a sandbox and decide there.
    throw new Unknown();
  }

  const runtimeDir = env.SANDBOX === 'sandbox-exec' ? paths.join(home, '.cache', '.gemini') : geminiDir;
  const rulesPath = env.GEMINI_CLI_TRUSTED_FOLDERS_PATH || paths.join(runtimeDir, 'trustedFolders.json');
  const rules = readRules(readFile, rulesPath, platform);

  const realPath = sources.realPath ?? safeRealPath;
  const location = normalize(realPath(folder), platform);
  let longest = -1;
  let level: string | undefined;
  for (const [rulePath, trustLevel] of rules) {
    const effective = trustLevel === 'TRUST_PARENT' ? paths.dirname(rulePath) : rulePath;
    if (isSubpath(normalize(realPath(effective), platform), location) && rulePath.length > longest) {
      longest = rulePath.length;
      level = trustLevel;
    }
  }
  return level === 'TRUST_FOLDER' || level === 'TRUST_PARENT';
}

/** The CLI's `homedir()`: `GEMINI_CLI_HOME`, else what `os.homedir()` reads in its process. */
function cliHomeDir(env: Env, platform: NodeJS.Platform, fallback: string | undefined): string {
  if (env.GEMINI_CLI_HOME) return env.GEMINI_CLI_HOME;
  const fromEnv = platform === 'win32' ? env.USERPROFILE : env.HOME;
  return fromEnv || fallback || homedir();
}

function folderTrustEnabled(settings: ReadonlyArray<Record<string, unknown> | undefined>): boolean {
  let enabled: unknown = true;
  for (const layer of settings) {
    const value = valueAt(layer, ['security', 'folderTrust', 'enabled']);
    if (value !== undefined) enabled = value;
  }
  if (typeof enabled !== 'boolean') throw new Unknown();
  return enabled;
}

/** Whether `loadSandboxConfig()` could choose a sandbox: the flag Grimoire never passes aside. */
function mayStartSandbox(env: Env, settings: ReadonlyArray<Record<string, unknown> | undefined>): boolean {
  const fromEnv = env.GEMINI_SANDBOX?.toLowerCase().trim() ?? '';
  if (fromEnv.length > 0) return fromEnv !== '0' && fromEnv !== 'false';
  return settings.some(layer => {
    const option = valueAt(layer, ['tools', 'sandbox']) ?? valueAt(layer, ['sandbox']);
    if (option === undefined || option === null || option === false || option === '' || option === 0) return false;
    if (option === '0' || option === 'false') return false;
    if (isRecord(option)) return option.enabled !== undefined && option.enabled !== false;
    return true;
  });
}

/** A settings file: undefined when there is none; one the CLI could not read is not guessed at. */
function readSettings(readFile: ReadFile, filePath: string): Record<string, unknown> | undefined {
  const text = readOrUnknown(readFile, filePath);
  if (text === undefined || !text.trim()) return undefined;
  const parsed = parseJson(text);
  if (!isRecord(parsed)) throw new Unknown();
  return parsed;
}

/** The rules keyed by the CLI's normalised path; anything the CLI stops on is unknown. */
function readRules(readFile: ReadFile, filePath: string, platform: NodeJS.Platform): Map<string, string> {
  const rules = new Map<string, string>();
  const text = readOrUnknown(readFile, filePath);
  if (text === undefined) return rules;
  const parsed = parseJson(text);
  if (!isRecord(parsed)) throw new Unknown();
  for (const [rawPath, trustLevel] of Object.entries(parsed)) {
    if (trustLevel !== 'TRUST_FOLDER' && trustLevel !== 'TRUST_PARENT' && trustLevel !== 'DO_NOT_TRUST') {
      throw new Unknown();
    }
    rules.set(cliNormalizePath(rawPath, platform), trustLevel);
  }
  return rules;
}

function readOrUnknown(readFile: ReadFile, filePath: string): string | undefined {
  try {
    return readFile(filePath);
  } catch {
    throw new Unknown();
  }
}

function parseJson(text: string): unknown {
  try {
    return JSON.parse(stripJsonComments(text));
  } catch {
    throw new Unknown();
  }
}

function valueAt(settings: Record<string, unknown> | undefined, keys: readonly string[]): unknown {
  let value: unknown = settings;
  for (const key of keys) {
    if (!isRecord(value)) return undefined;
    value = value[key];
  }
  return value;
}

function systemSettingsPath(platform: NodeJS.Platform): string {
  if (platform === 'darwin') return '/Library/Application Support/GeminiCli/settings.json';
  if (platform === 'win32') return 'C:\\ProgramData\\gemini-cli\\settings.json';
  return '/etc/gemini-cli/settings.json';
}

function pathFor(platform: NodeJS.Platform): typeof path.posix {
  return platform === 'win32' ? path.win32 : path.posix;
}

/** The CLI's `normalizePath()`, which it applies to every rule as it loads them. */
function cliNormalizePath(location: string, platform: NodeJS.Platform): string {
  const absolute = pathFor(platform).resolve(location).replace(/\\/g, '/');
  return platform === 'win32' || platform === 'darwin' ? absolute.toLowerCase() : absolute;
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

/** No file is undefined; a file that is there and cannot be read throws. */
function readTextFile(filePath: string): string | undefined {
  try {
    return readFileSync(filePath, 'utf8');
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === 'ENOENT' || code === 'ENOTDIR') return undefined;
    throw error;
  }
}

function safeRealPath(filePath: string): string {
  try {
    return realpathSync(filePath);
  } catch {
    return filePath;
  }
}
