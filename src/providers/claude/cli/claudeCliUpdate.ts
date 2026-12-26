import { execFile } from 'child_process';
import { requestUrl } from 'obsidian';

import type GrimoirePlugin from '../../../main';
import {
  cliPathRequiresNode,
  findNodeExecutable,
  getEnhancedPath,
  parseEnvironmentVariables,
} from '../../../utils/env';

const LATEST_VERSION_URL = 'https://registry.npmjs.org/@anthropic-ai/claude-code/latest';
const LOOKUP_TIMEOUT_MS = 10_000;
const UPDATE_TIMEOUT_MS = 5 * 60_000;

export interface ClaudeCliVersionStatus {
  installed: string;
  /** Null when the registry could not be asked. */
  latest: string | null;
  updateAvailable: boolean;
}

export interface ClaudeCliUpdateResult {
  outcome: 'updated' | 'unchanged' | 'failed';
  version: string | null;
}

function parseVersion(text: unknown): string | null {
  return typeof text === 'string' ? /\d+\.\d+\.\d+/.exec(text)?.[0] ?? null : null;
}

export function isNewerClaudeCliVersion(candidate: string, current: string): boolean {
  return candidate.localeCompare(current, 'en', { numeric: true }) > 0;
}

function runCli(plugin: GrimoirePlugin, args: string[], timeout: number): Promise<string | null> {
  const cliPath = plugin.getResolvedProviderCliPath?.('claude');
  if (!cliPath) return Promise.resolve(null);

  const customEnv = parseEnvironmentVariables(plugin.getActiveEnvironmentVariables('claude'));
  const enhancedPath = getEnhancedPath(customEnv.PATH, cliPath);
  const viaNode = cliPathRequiresNode(cliPath);
  const command = viaNode ? findNodeExecutable(enhancedPath) ?? 'node' : cliPath;

  return new Promise((resolve) => {
    execFile(
      command,
      viaNode ? [cliPath, ...args] : args,
      { env: { ...process.env, ...customEnv, PATH: enhancedPath }, timeout, windowsHide: true },
      (error, stdout) => resolve(error ? null : String(stdout)),
    );
  });
}

async function readInstalledVersion(plugin: GrimoirePlugin): Promise<string | null> {
  return parseVersion(await runCli(plugin, ['--version'], LOOKUP_TIMEOUT_MS));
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
  const installed = await readInstalledVersion(plugin);
  if (!installed) return null;

  const latest = await readLatestVersion();
  return {
    installed,
    latest,
    updateAvailable: latest !== null && isNewerClaudeCliVersion(latest, installed),
  };
}

/**
 * Runs the CLI's own updater, which knows how it was installed. It can succeed
 * without moving (a release channel, a package manager), so the version read
 * afterwards is what decides the outcome.
 */
export async function updateClaudeCli(plugin: GrimoirePlugin): Promise<ClaudeCliUpdateResult> {
  const before = await readInstalledVersion(plugin);
  const output = await runCli(plugin, ['update'], UPDATE_TIMEOUT_MS);
  const version = await readInstalledVersion(plugin);

  if (version && version !== before) return { outcome: 'updated', version };
  return { outcome: output === null ? 'failed' : 'unchanged', version };
}
