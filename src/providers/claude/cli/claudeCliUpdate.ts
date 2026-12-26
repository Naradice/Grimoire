import { execFile } from 'child_process';
import { requestUrl } from 'obsidian';

import type GrimoirePlugin from '../../../main';
import {
  cliPathRequiresNode,
  findNodeExecutable,
  getEnhancedPath,
  parseEnvironmentVariables,
} from '../../../utils/env';
import { beginClaudeCliUpdate, holdClaudeCli, isClaudeCliUpdating } from '../runtime/claudeProcessGate';

export { isClaudeCliUpdating };

const LATEST_VERSION_URL = 'https://registry.npmjs.org/@anthropic-ai/claude-code/latest';
const LOOKUP_TIMEOUT_MS = 10_000;
const UPDATE_TIMEOUT_MS = 5 * 60_000;

export interface ClaudeCliVersionStatus {
  /** The CLI this status describes, so that an update cannot reach another one. */
  cliPath: string;
  installed: string;
  /** Null when the registry could not be asked. */
  latest: string | null;
  updateAvailable: boolean;
}

export interface ClaudeCliUpdateResult {
  outcome: 'updated' | 'unchanged' | 'failed' | 'changed' | 'busy' | 'running';
  version: string | null;
}

function parseVersion(text: unknown): string | null {
  return typeof text === 'string' ? /\d+\.\d+\.\d+/.exec(text)?.[0] ?? null : null;
}

export function isNewerClaudeCliVersion(candidate: string, current: string): boolean {
  return candidate.localeCompare(current, 'en', { numeric: true }) > 0;
}

/** One CLI and the environment it is launched with, fixed for a whole operation. */
interface CliTarget {
  cliPath: string;
  command: string;
  prefixArgs: string[];
  env: NodeJS.ProcessEnv;
}

function resolveTarget(plugin: GrimoirePlugin): CliTarget | null {
  const cliPath = plugin.getResolvedProviderCliPath?.('claude');
  if (!cliPath) return null;

  const customEnv = parseEnvironmentVariables(plugin.getActiveEnvironmentVariables('claude'));
  const enhancedPath = getEnhancedPath(customEnv.PATH, cliPath);
  const viaNode = cliPathRequiresNode(cliPath);
  return {
    cliPath,
    command: viaNode ? findNodeExecutable(enhancedPath) ?? 'node' : cliPath,
    prefixArgs: viaNode ? [cliPath] : [],
    env: { ...process.env, ...customEnv, PATH: enhancedPath },
  };
}

function runCli(target: CliTarget, args: string[], timeout: number): Promise<string | null> {
  return new Promise((resolve) => {
    try {
      execFile(
        target.command,
        [...target.prefixArgs, ...args],
        { env: target.env, timeout, windowsHide: true },
        (error, stdout) => resolve(error ? null : String(stdout)),
      );
    } catch {
      resolve(null);
    }
  });
}

async function readInstalledVersion(target: CliTarget): Promise<string | null> {
  return parseVersion(await runCli(target, ['--version'], LOOKUP_TIMEOUT_MS));
}

async function readLatestVersion(): Promise<string | null> {
  let timer: number | undefined;
  try {
    const response = await Promise.race([
      requestUrl({ url: LATEST_VERSION_URL, method: 'GET' }),
      new Promise<null>((resolve) => {
        timer = window.setTimeout(() => resolve(null), LOOKUP_TIMEOUT_MS);
      }),
    ]);
    return parseVersion((response?.json as { version?: unknown } | undefined)?.version);
  } catch {
    return null;
  } finally {
    if (timer !== undefined) window.clearTimeout(timer);
  }
}

export async function getClaudeCliVersionStatus(
  plugin: GrimoirePlugin,
): Promise<ClaudeCliVersionStatus | null> {
  const target = resolveTarget(plugin);
  if (!target) return null;
  // Runs the CLI, so it counts like any other launch. The update's own version
  // reads run under its exclusive hold instead.
  const release = holdClaudeCli();
  if (!release) return null;
  const installed = await readInstalledVersion(target).finally(release);
  if (!installed) return null;

  const latest = await readLatestVersion();
  return {
    cliPath: target.cliPath,
    installed,
    latest,
    updateAvailable: latest !== null && isNewerClaudeCliVersion(latest, installed),
  };
}

/**
 * Runs the CLI's own updater, which knows how it was installed. It can succeed
 * without moving (a release channel, a package manager), so only a newer version
 * read afterwards counts as an update.
 */
export async function updateClaudeCli(
  plugin: GrimoirePlugin,
  expectedCliPath: string,
  /** Asked again just before the CLI is replaced, after the awaits above it. */
  canStart: () => boolean = () => true,
): Promise<ClaudeCliUpdateResult> {
  if (isClaudeCliUpdating()) return { outcome: 'busy', version: null };

  const target = resolveTarget(plugin);
  if (target?.cliPath !== expectedCliPath) return { outcome: 'changed', version: null };

  const release = beginClaudeCliUpdate();
  if (!release) return { outcome: 'running', version: null };
  try {
    const before = await readInstalledVersion(target);
    if (!canStart()) return { outcome: 'running', version: before };
    const output = await runCli(target, ['update'], UPDATE_TIMEOUT_MS);
    const version = await readInstalledVersion(target);

    if (before && version && isNewerClaudeCliVersion(version, before)) {
      return { outcome: 'updated', version };
    }
    const failed = output === null || !before || !version;
    return { outcome: failed ? 'failed' : 'unchanged', version };
  } finally {
    release();
  }
}
