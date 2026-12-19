import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as http from 'node:http';
import * as path from 'node:path';

import { CORE_TASKS_CAPABILITY } from '@/core/next/CoreHttpClient';

/** The Core HTTP API this plugin speaks. Core reports its own at `/version`. */
export const CORE_API_VERSION = 1;

const PROBE_TIMEOUT_MS = 2000;
const POLL_MS = 250;
/** The launcher checks each provider's sign-in before it starts Core. */
const START_POLLS = 120;
/** Polls kept up after our launcher gave up, in case another one is starting Core. */
const AFTER_EXIT_POLLS = 8;
const STOP_POLLS = 60;
const LOG_LIMIT_BYTES = 1024 * 1024;
const LOG_TAIL_BYTES = 32 * 1024;

export type CoreState =
  /** The launcher has never been run for this vault, so there is nothing to start. */
  | 'unconfigured'
  | 'stopped'
  | 'starting'
  | 'running'
  /** A Core is running, but speaks another API than this plugin. */
  | 'incompatible'
  /** Something holds the address without accepting this vault's token. */
  | 'unreachable';

/** A part of the install that is older than the rest, so that something is missing without an error. */
export type CoreProblem = 'coreOutdated' | 'toolServerOutdated' | 'toolServerMissing';

function problemsOf(reported: { capabilities?: unknown; toolServer?: unknown }): CoreProblem[] {
  if (!Array.isArray(reported.capabilities) || !reported.capabilities.includes(CORE_TASKS_CAPABILITY)) {
    return ['coreOutdated'];
  }
  const tools = (reported.toolServer as { state?: unknown } | undefined)?.state;
  return tools === 'outdated' ? ['toolServerOutdated'] : tools === 'none' ? ['toolServerMissing'] : [];
}

export interface CoreStatus {
  readonly state: CoreState;
  readonly problems?: readonly CoreProblem[];
  readonly version?: string;
  readonly workDir?: string;
  readonly error?: string;
}

/** Written by the launcher into the vault's plugin folder; holds paths, no secrets. */
export interface CoreLaunchSettings {
  readonly node: string;
  readonly worktree: string;
  readonly workDir?: string;
  /** The launcher inside `worktree`; the development one when absent. */
  readonly script?: string;
  readonly env: Readonly<Record<string, string>>;
}

interface Connection {
  readonly baseUrl: string;
  readonly token: string;
  readonly workDir?: string;
}

export interface CoreLaunchCommand {
  readonly command: string;
  readonly args: string[];
  readonly cwd: string;
  readonly env: NodeJS.ProcessEnv;
}

/**
 * The one place that says how Core is started. It goes through the development
 * launcher today; starting the Core executable directly replaces only this.
 */
export function coreLaunchCommand(
  settings: CoreLaunchSettings,
  inherited: NodeJS.ProcessEnv,
): CoreLaunchCommand {
  // The launcher refuses vault auto-deployment, and its own variables come from the settings.
  const env = Object.fromEntries(Object.entries(inherited).filter(([name]) =>
    !/^(OBSIDIAN_|GRIMOIRE_CORE_|CARGO_TARGET_DIR$)/i.test(name)));
  return {
    command: settings.node,
    args: [
      path.join(settings.worktree, settings.script ?? 'scripts/next-dev-core.cjs'),
      '--workspace',
      ...(settings.workDir ? ['--work-dir', settings.workDir] : []),
    ],
    cwd: settings.worktree,
    env: { ...env, ...settings.env },
  };
}

/**
 * Starts, finds and stops the Grimoire Core of one vault. Core is detached from
 * Obsidian: nothing here runs on unload, so it and its agents outlive the plugin.
 */
export class CoreProcess {
  private pending: Promise<CoreStatus> | null = null;

  constructor(
    private readonly pluginDir: string,
    private readonly delay: (ms: number) => Promise<void>,
    private readonly inherited: NodeJS.ProcessEnv = process.env,
  ) {}

  configured(): boolean {
    return fs.existsSync(this.file('core-launch.json'));
  }

  /** Resolves once a start in progress is over, so a turn does not race it. */
  async settled(): Promise<void> {
    await this.pending?.catch(() => undefined);
  }

  async status(): Promise<CoreStatus> {
    if (this.pending) return { state: 'starting' };
    return this.probe();
  }

  /** Connects to the Core that runs already, or starts one. */
  start(): Promise<CoreStatus> {
    this.pending ??= this.launch().finally(() => { this.pending = null; });
    return this.pending;
  }

  /** Ends Core and every agent it runs. */
  async stop(): Promise<CoreStatus> {
    await this.settled();
    const before = await this.probe();
    if (before.state !== 'running' && before.state !== 'incompatible') return before;
    const connection = this.connection();
    if (!connection) return before;
    await request(connection, 'POST', '/admin/shutdown');
    let status = before;
    for (let poll = 0; poll < STOP_POLLS; poll++) {
      await this.delay(POLL_MS);
      status = await this.probe();
      if (status.state === 'stopped' || status.state === 'unconfigured') return status;
    }
    return { ...status, error: 'Core did not stop.' };
  }

  async restart(): Promise<CoreStatus> {
    const stopped = await this.stop();
    return stopped.state === 'stopped' || stopped.state === 'unconfigured' ? this.start() : stopped;
  }

  readLog(): string {
    try {
      const contents = fs.readFileSync(this.file('core.log'));
      return contents.subarray(Math.max(0, contents.length - LOG_TAIL_BYTES)).toString('utf8');
    } catch {
      return '';
    }
  }

  private file(name: string): string {
    return path.join(this.pluginDir, name);
  }

  private readJson(name: string): Record<string, unknown> | null {
    try {
      const value: unknown = JSON.parse(fs.readFileSync(this.file(name), 'utf8'));
      return value && typeof value === 'object' ? value as Record<string, unknown> : null;
    } catch {
      return null;
    }
  }

  private connection(): Connection | null {
    const value = this.readJson('core-connection.json');
    if (typeof value?.baseUrl !== 'string' || typeof value.token !== 'string') return null;
    return {
      baseUrl: value.baseUrl,
      token: value.token,
      ...(typeof value.workDir === 'string' ? { workDir: value.workDir } : {}),
    };
  }

  private launchSettings(): CoreLaunchSettings | null {
    const value = this.readJson('core-launch.json');
    if (typeof value?.node !== 'string' || typeof value.worktree !== 'string') return null;
    const env = value.env && typeof value.env === 'object' ? value.env : {};
    return {
      node: value.node,
      worktree: value.worktree,
      ...(typeof value.workDir === 'string' ? { workDir: value.workDir } : {}),
      ...(typeof value.script === 'string' ? { script: value.script } : {}),
      env: Object.fromEntries(Object.entries(env).filter((entry): entry is [string, string] =>
        typeof entry[1] === 'string')),
    };
  }

  private async probe(): Promise<CoreStatus> {
    const connection = this.connection();
    const down: CoreStatus = { state: this.configured() ? 'stopped' : 'unconfigured' };
    if (!connection) return down;
    let response: { status: number; body: string };
    try {
      response = await request(connection, 'GET', '/version');
    } catch (error) {
      return (error as NodeJS.ErrnoException).code === 'ECONNREFUSED' ? down : { state: 'unreachable' };
    }
    const workDir = connection.workDir ? { workDir: connection.workDir } : {};
    // A Core from before `/version` answers 404 to an accepted token.
    if (response.status === 404) return { state: 'incompatible', ...workDir };
    if (response.status !== 200) return { state: 'unreachable' };
    let reported: { apiVersion?: unknown; version?: unknown; capabilities?: unknown; toolServer?: unknown };
    try {
      reported = JSON.parse(response.body) as typeof reported;
    } catch {
      return { state: 'unreachable' };
    }
    const problems = reported.apiVersion === CORE_API_VERSION ? problemsOf(reported) : [];
    return {
      ...(problems.length ? { problems } : {}),
      state: reported.apiVersion === CORE_API_VERSION ? 'running' : 'incompatible',
      ...(typeof reported.version === 'string' ? { version: reported.version } : {}),
      ...workDir,
    };
  }

  private async launch(): Promise<CoreStatus> {
    const found = await this.probe();
    if (found.state === 'running' || found.state === 'incompatible') return found;
    const settings = this.launchSettings();
    if (!settings) return found;
    const command = coreLaunchCommand(settings, this.inherited);
    let exited = false;
    let failure: string | undefined;
    const log = this.openLog();
    try {
      const child = spawn(command.command, command.args, {
        cwd: command.cwd,
        env: command.env,
        detached: true,
        windowsHide: true,
        stdio: ['ignore', log, log],
      });
      child.once('error', error => { exited = true; failure = error.message; });
      child.once('exit', () => { exited = true; });
      child.unref();
    } finally {
      fs.closeSync(log);
    }
    let afterExit = 0;
    for (let poll = 0; poll < START_POLLS; poll++) {
      await this.delay(POLL_MS);
      const status = await this.probe();
      if (status.state === 'running' || status.state === 'incompatible') return status;
      if (exited && ++afterExit >= AFTER_EXIT_POLLS) break;
    }
    return { state: 'stopped', error: failure ?? (this.lastLogLine() || 'Core did not start in time.') };
  }

  private openLog(): number {
    const file = this.file('core.log');
    let flags = 'a';
    try {
      if (fs.statSync(file).size > LOG_LIMIT_BYTES) flags = 'w';
    } catch {
      // No log yet.
    }
    const log = fs.openSync(file, flags);
    fs.writeSync(log, `--- Core start ${new Date().toISOString()} ---\n`);
    return log;
  }

  private lastLogLine(): string {
    const lines = this.readLog().split('\n').map(line => line.trim())
      .filter(line => line && !line.startsWith('---'));
    return lines.at(-1) ?? '';
  }
}

function request(
  connection: Connection,
  method: string,
  route: string,
): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const outgoing = http.request(new URL(route, connection.baseUrl), {
      method,
      agent: false,
      headers: { Authorization: `Bearer ${connection.token}` },
      timeout: PROBE_TIMEOUT_MS,
    }, response => {
      let body = '';
      response.setEncoding('utf8');
      response.on('data', (chunk: string) => { body += chunk; });
      response.on('end', () => resolve({ status: response.statusCode ?? 0, body }));
      response.on('error', reject);
    });
    outgoing.on('timeout', () => outgoing.destroy(new Error('Core did not answer in time.')));
    outgoing.on('error', reject);
    outgoing.end();
  });
}
