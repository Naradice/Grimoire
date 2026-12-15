import { createHash } from 'node:crypto';

import type { ManagedAcpLaunchInvocation } from '@/app/execution/acp/NodeManagedAcpProcessLauncher';
import type { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';
import {
  getGrimoireToolDefinitions,
  type GrimoireToolCapabilities,
} from '@/core/mcp/grimoireToolDefinitions';
import type { ManagedMcpServer } from '@/core/types';
import { toAcpMcpServers } from '@/providers/acp/mcp/toAcpMcpServers';
import type { AcpContentBlock } from '@/providers/acp/types';
import type { GeminiFolderTrust } from '@/providers/gemini/runtime/geminiFolderTrust';
import { ProjectLaunchRefusedError } from '@/providers/shared/projectFolder';

import type { GeminiAcpDynamicConfig } from './GeminiAcpDynamicConfig';
import type { GeminiExecutionInvocation } from './GeminiExecutionBackend';
import type { GeminiPlacement, GeminiPlacementRequest } from './geminiProjectLaunch';

/** What one Gemini turn decides, before it becomes an opaque reference. */
export interface GeminiExecutionRequest {
  readonly prompt: readonly AcpContentBlock[];
  /** The mode and model this turn runs under, applied to the session. */
  readonly dynamic?: GeminiAcpDynamicConfig;
  readonly messageId?: string;
  /** Folders outside the vault this turn may work in. */
  readonly externalDirectories?: readonly string[];
  /** Where the turn may run, decided at dispatch. */
  readonly placement?: GeminiPlacementRequest;
  /** Told the vault-relative folder the turn was placed in; absent at the root. */
  readonly onPlaced?: (placement: GeminiPlacement | undefined) => void;
  /** Told why a turn was not started, in words meant for the person. */
  readonly onRefused?: (message: string) => void;
  /** Grimoire tool capabilities (ask_human, start_thread, etc.) for this turn */
  readonly capabilities?: GrimoireToolCapabilities;
  /** Stable identifier for the calling tab or conversation, preventing cross-tab tool crosstalk */
  readonly scopeKey?: string;
  /**
   * Who registered the tools: the tab. Its close releases what it registered,
   * and nothing a later tab registered under the same key.
   */
  readonly scopeOwner?: string;
}

/**
 * Everything ambient a launched `gemini --acp` runs under, read at dispatch.
 *
 * Shorter than every other provider's, and the launch key says why: the
 * runtime this replaces restarted on a change to the command and the
 * environment text, and on nothing else. There are no launch artifacts — no managed home,
 * no config file, no system prompt written to disk — so what a turn runs under
 * is decided by a command line rather than by a directory. The `--acp` is a
 * flag, not a subcommand, which is the wave-7 difference.
 */
export interface GeminiInvocationEnvironment {
  readonly executable: string;
  readonly cwd: string;
  readonly environment: Readonly<Record<string, string>>;
  /** Everything the launch is keyed by; a change restarts the process. */
  readonly launchKey: string;
  readonly mcpServers: readonly ManagedMcpServer[];
  /** Set where the turn runs in a project's folder rather than the vault root. */
  readonly project?: GeminiPlacement;
  /** Grimoire's local MCP server for providing in-vault tools to external agents. */
  readonly grimoireMcpServer?: GrimoireMcpServer;
  /**
   * Whether Gemini CLI trusts `cwd`, so starts stdio MCP servers there. It
   * starts none in a folder it does not trust, silently (T-127), so the Grimoire
   * relay is not offered there. `unknown` (Grimoire's reading could differ from
   * the CLI's) still offers the relay and tells the model what to say if the
   * tools are missing. Absent is treated as trusted.
   */
  readonly stdioMcpTrust?: GeminiFolderTrust;
}

const DEFAULT_LIMIT = 64;
/** How many closed tabs are remembered; far more than are ever being prepared at once. */
const CLOSED_OWNER_LIMIT = 256;

/**
 * The store behind Gemini's request, startup and dynamic references.
 *
 * Three reference spaces, one object, because they are three halves of one
 * dispatch: the kernel carries `requestRef` and hands it back when the turn is
 * dispatched, the process launcher carries `startupRef` and hands it back when
 * it actually spawns, and the dynamic applier carries `dynamicRef` and hands it
 * back when the session's mode and model are set. None of them may be a copy —
 * a reference minted against one store resolves to nothing in another.
 *
 * In memory and bounded, for the reason every provider before this one is: a
 * reference that outlived a restart would promise a re-dispatch nothing can
 * make, and an unbounded map of prompts is a leak made of the most sensitive
 * thing this provider handles.
 */
export class GeminiExecutionRequests {
  private readonly pending = new Map<string, GeminiExecutionRequest>();
  private readonly startups = new Map<string, ManagedAcpLaunchInvocation>();
  private readonly dynamics = new Map<string, GeminiAcpDynamicConfig>();
  /** The Grimoire tool session release of each conversation, keyed as registered, and the tab that registered it. */
  private readonly cleanups = new Map<string, {
    readonly owner: string | undefined;
    readonly release: (options?: { readonly now?: boolean }) => void;
  }>();
  /**
   * Tabs that have closed. A turn still being prepared when its tab closed
   * (waiting on the server to start) must not register afterwards: nothing
   * would release it before unload. Tab ids are never reused; bounded anyway.
   */
  private readonly closedOwners = new Set<string>();

  constructor(
    private readonly nextReference: () => string,
    private readonly environment: (
      placement?: GeminiPlacementRequest,
    ) => Promise<GeminiInvocationEnvironment>,
    private readonly limit: number = DEFAULT_LIMIT,
  ) {}

  /** Holds a turn and returns the reference the kernel will carry. */
  reference(request: GeminiExecutionRequest): string {
    evict(this.pending, this.limit);
    const reference = this.nextReference();
    this.pending.set(reference, request);
    return reference;
  }

  async resolve(requestRef: string): Promise<GeminiExecutionInvocation> {
    const request = this.take(requestRef);
    let environment: GeminiInvocationEnvironment;
    try {
      environment = await this.environment(request.placement);
    } catch (error) {
      if (error instanceof ProjectLaunchRefusedError) {
        request.onRefused?.(error.message);
      }
      throw error;
    }
    const project = environment.project;
    request.onPlaced?.(project);
    evict(this.startups, this.limit);
    const startupRef = this.nextReference();
    // The CLI splits a value at commas, so such a folder cannot be named to it.
    const external = (request.externalDirectories ?? []).filter(folder => !folder.includes(','));
    const included = [...new Set([...project?.includedFolders ?? [], ...external])];
    this.startups.set(startupRef, {
      executable: environment.executable,
      // A flag rather than a subcommand, which is what separates this wave from
      // the four before it.
      arguments: ['--acp', ...included.flatMap(folder => ['--include-directories', folder])],
      cwd: environment.cwd,
      environment: { ...environment.environment },
    });
    let dynamicRef: string | undefined;
    if (request.dynamic) {
      evict(this.dynamics, this.limit);
      dynamicRef = this.nextReference();
      this.dynamics.set(dynamicRef, request.dynamic);
    }
    const mcpServers = toAcpMcpServers([...environment.mcpServers]);
    const sessionKey = request.scopeKey ?? requestRef;
    let toolsOffered = false;
    let toolsWithheld: 'untrusted' | 'unavailable' | undefined;
    const untrusted = environment.stdioMcpTrust === 'untrusted';
    const trustUnknown = environment.stdioMcpTrust === 'unknown';
    if (request.capabilities && environment.grimoireMcpServer) {
      const tools = getGrimoireToolDefinitions(request.capabilities);
      if (tools.length > 0 && untrusted) {
        // The CLI would drop the relay without a word; describing its tools
        // would have the model believe in tools it does not have.
        toolsWithheld = 'untrusted';
      } else if (tools.length > 0) {
        // The tools are an extra: a server that cannot start (a port, the
        // relay script) leaves this turn without them rather than failing it.
        try {
          await environment.grimoireMcpServer.start();
          if (request.scopeOwner !== undefined && this.closedOwners.has(request.scopeOwner)) {
            // The tab closed while this turn was being prepared: no tools,
            // and nothing left registered for a tab that is gone.
            throw new Error('The tab closed before its tools were registered.');
          }
          const config = environment.grimoireMcpServer.getMcpServerConfig(sessionKey);
          // One registration per conversation: a later turn replaces it, so
          // what is held does not grow with every turn.
          this.cleanups.set(sessionKey, {
            owner: request.scopeOwner,
            release: environment.grimoireMcpServer.registerSession(sessionKey, request.capabilities),
          });
          mcpServers.push({
            type: 'stdio',
            name: config.name,
            command: config.command,
            args: [...config.args],
            env: [],
          });
          toolsOffered = true;
        } catch {
          toolsOffered = false;
          toolsWithheld = 'unavailable';
        }
      }
    }
    const capabilityFingerprint = request.capabilities ? [
      Boolean(request.capabilities.threadSpawner),
      Boolean(request.capabilities.threadCloser),
      Boolean(request.capabilities.threadSender),
      Boolean(request.capabilities.humanAsker),
      Boolean(request.capabilities.childInboxReader),
      // Only when not known to be trusted, so a trusted folder keeps the
      // fingerprint it had; trusting the folder then restarts the process (the
      // CLI reads its trust once), and its session is opened again with the relay.
      ...(untrusted ? ['untrusted'] : []),
      ...(trustUnknown ? ['trust-unknown'] : []),
    ] : [];
    const toolBlocks = toolsOffered && request.capabilities
      ? [{ type: 'text' as const, text: grimoireToolsPrompt(request.capabilities, trustUnknown) }]
      : toolsWithheld && request.capabilities
        ? [{ type: 'text' as const, text: grimoireToolsUnavailablePrompt(request.capabilities, toolsWithheld) }]
        : [];
    const extraBlocks = [
      ...(project ? [{ type: 'text' as const, text: projectNote(project) }] : []),
      ...toolBlocks,
    ];
    return {
      startupRef,
      // The folders are on the command line, so only a new process learns them.
      restartFingerprint: fingerprint(included.length || capabilityFingerprint.length
        ? JSON.stringify([environment.launchKey, included, ...(project ? [project.folder] : []), ...capabilityFingerprint])
        : project ? JSON.stringify([environment.launchKey, project.folder]) : environment.launchKey),
      cwd: environment.cwd,
      // Context paths in a prompt are relative to the vault, which is no longer
      // where the CLI is. After the prompt, whose first block may be a `/command`.
      prompt: extraBlocks.length ? [...request.prompt, ...extraBlocks] : [...request.prompt],
      mcpServers,
      ...(request.messageId ? { messageId: request.messageId } : {}),
      ...(dynamicRef ? { dynamicRef } : {}),
    };
  }

  /**
   * Holds a launch that belongs to no turn, and returns its startup reference.
   *
   * The metadata session is the caller: it opens an isolated Gemini process to
   * ask what models exist, which is a launch with no prompt behind it and
   * therefore no request reference to resolve into one.
   */
  referenceLaunch(launch: ManagedAcpLaunchInvocation): string {
    evict(this.startups, this.limit);
    const startupRef = this.nextReference();
    this.startups.set(startupRef, launch);
    return startupRef;
  }

  /** What the launcher spawns, by the reference the startup carries. */
  async resolveLaunch(startupRef: string): Promise<ManagedAcpLaunchInvocation> {
    const launch = this.startups.get(startupRef);
    if (!launch) {
      throw new Error('Unknown Gemini startup reference.');
    }
    return launch;
  }

  /**
   * What the session is configured with, by the reference the turn carries.
   *
   * Shaped as the applier's resolver so the provider's own ordering — model,
   * then mode — stays where it already is.
   */
  async resolveDynamic(dynamicRef: string): Promise<GeminiAcpDynamicConfig> {
    const dynamic = this.dynamics.get(dynamicRef);
    if (!dynamic) {
      throw new Error('Unknown Gemini dynamic configuration reference.');
    }
    return dynamic;
  }

  /**
   * Releases, at once, the Grimoire tool sessions a closed tab registered.
   *
   * Only those it still owns: the same conversation opened again in another
   * tab has replaced the entry, and a late close of the old tab leaves it.
   */
  releaseOwner(owner: string): void {
    this.closedOwners.delete(owner);
    evict(this.closedOwners, CLOSED_OWNER_LIMIT);
    this.closedOwners.add(owner);
    for (const [sessionKey, entry] of [...this.cleanups]) {
      if (entry.owner !== owner) continue;
      this.cleanups.delete(sessionKey);
      entry.release({ now: true });
    }
  }

  /** Drops everything held for turns that will never dispatch. */
  dispose(): void {
    for (const cleanup of this.cleanups.values()) {
      cleanup.release();
    }
    this.cleanups.clear();
    this.pending.clear();
    this.startups.clear();
    this.dynamics.clear();
    this.closedOwners.clear();
  }

  private take(requestRef: string): GeminiExecutionRequest {
    const request = this.pending.get(requestRef);
    if (!request) {
      throw new Error('Unknown Gemini request reference.');
    }
    // Removed on resolve: holding a prompt after its run dispatched is
    // retention nobody asked for.
    this.pending.delete(requestRef);
    return request;
  }
}

/**
 * What makes the backend restart the process rather than reuse the one it has.
 *
 * The legacy runtime's launch key, hashed: the resolved command and the
 * environment text, and nothing else — there are no artifacts to key on,
 * because this provider writes none. The composition adds the vault's MCP
 * servers, which that runtime handled by shutting the process down instead.
 */
function fingerprint(launchKey: string): string {
  return createHash('sha256').update(launchKey).digest('hex');
}

function evict(store: Map<string, unknown> | Set<string>, limit: number): void {
  while (store.size >= limit) {
    const oldest = store.keys().next();
    if (oldest.done) {
      return;
    }
    store.delete(oldest.value);
  }
}

function projectNote(project: GeminiPlacement): string {
  return `[The current working directory is the project folder \`${project.folder}\` `
    + `inside the user's vault, whose root is \`${project.vaultPath}\`. Paths given for notes and `
    + 'context files are relative to the vault root.]';
}

function grimoireToolsUnavailablePrompt(
  capabilities: GrimoireToolCapabilities,
  reason: 'untrusted' | 'unavailable',
): string {
  const names = getGrimoireToolDefinitions(capabilities).map(tool => `\`${tool.name}\``);
  const why = reason === 'untrusted'
    ? 'Gemini CLI does not trust this folder, so it starts no MCP servers here. '
      + 'The person can trust it in Gemini CLI (`/permissions trust` in an interactive session started in this folder).'
    : 'Grimoire could not start its local tool server for this turn.';
  return [
    '[Grimoire tools unavailable]',
    `The Grimoire MCP tools (${names.join(', ')}) are NOT available in this session. ${why}`,
    'If asked to ask a human or to manage threads, say that these tools are unavailable and why; '
      + 'do not pretend to call them or write code that imitates them.',
  ].join('\n');
}

function grimoireToolsPrompt(capabilities: GrimoireToolCapabilities, trustUnknown = false): string {
  const parts: string[] = [
    '[Grimoire In-Vault MCP Tools]',
    'You have access to the following Grimoire MCP tools in this session:',
  ];
  if (capabilities.humanAsker) {
    parts.push(
      '- `ask_human` (or `grimoire/ask_human`): Use this tool when you need a decision or action from a human. '
      + 'Do NOT write code or attempt to implement this tool; invoke the tool directly. '
      + 'Arguments: `kind` ("decision" or "task"), `question` (short string), optional `options`, `detail`, `links`, etc. '
      + 'The person answers in the Grimoire Inbox UI, and their answer will be delivered to this conversation.',
      '- `withdraw_human_request`: Use this tool to withdraw an open question previously registered with ask_human.',
      '- `clarify_human_request`: Use this tool to answer a question the person asked about an open inbox item.',
    );
  }
  if (capabilities.childInboxReader) {
    parts.push(
      '- `inbox_status`: Use this tool to read the status and answers of child threads registered in the inbox.',
    );
  }
  if (capabilities.threadSpawner) {
    parts.push(
      '- `start_thread`: Use this tool to start a background child chat thread. '
      + 'Do NOT implement this tool; invoke it with `role` (vault note path) and `message`.',
    );
  }
  if (capabilities.threadSpawner?.listModels) {
    parts.push(
      '- `list_thread_models`: Use this tool to see the providers, models and reasoning levels `start_thread` accepts.',
    );
  }
  if (capabilities.threadSender) {
    parts.push(
      '- `send_to_thread`: Use this tool to send a follow-up to a child thread you started that has finished its turn.',
    );
  }
  if (capabilities.threadCloser) {
    parts.push(
      '- `close_thread`: Use this tool to close the tab of a child thread you started that has finished work.',
    );
  }
  parts.push('When asked to ask a human or manage threads, invoke the corresponding MCP tool above.');
  if (trustUnknown) {
    // Grimoire cannot tell whether the CLI trusts this folder; it starts no
    // MCP server in one it does not, and says nothing.
    parts.push(
      'If one of these tools is not in your own list of functions, it is not available in this session: '
        + 'do not pretend to call it or write code that imitates it; tell the person it is unavailable, '
        + 'most likely because Gemini CLI does not trust this folder '
        + '(`/permissions trust` in an interactive session started in this folder).',
    );
  }
  return parts.join('\n');
}
