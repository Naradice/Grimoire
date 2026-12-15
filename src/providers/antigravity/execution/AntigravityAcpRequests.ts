import { createHash } from 'node:crypto';

import type { ManagedAcpLaunchInvocation } from '@/app/execution/acp/NodeManagedAcpProcessLauncher';
import type { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';
import {
  getGrimoireToolDefinitions,
  type GrimoireToolCapabilities,
} from '@/core/mcp/grimoireToolDefinitions';
import type { ManagedAcpClient } from '@/providers/acp/execution/ManagedAcpClient';
import type { ManagedAcpExecutionDynamicApplier, ManagedAcpExecutionInvocation } from '@/providers/acp/execution/ManagedAcpExecutionBackend';
import type { AcpContentBlock, AcpMcpServer, AcpNewSessionResponse } from '@/providers/acp/types';

import { ProjectLaunchRefusedError } from '../../shared/projectFolder';
import { buildAntigravityProcessLaunch } from '../runtime/AntigravityProcessLaunch';
import type { AntigravityRequestStore } from './AntigravityRequestStore';

export interface AntigravityAcpEnvironment {
  readonly command: string;
  readonly cwd: string;
  /** The vault, added to the workspace of a session started in a project folder. */
  readonly addDirPath?: string;
  /** The project's vault folders, added the same way. */
  readonly referenceDirPaths?: readonly string[];
  /** Whether this CLI knows `--add-dir`; an older one fails on the flag. */
  readonly supportsAddDir?: boolean;
  /** Tells the agent where the paths in a prompt start from. */
  readonly promptNote?: string;
  readonly environment: NodeJS.ProcessEnv;
  readonly permissionMode: string;
  /** Grimoire's local MCP server for providing in-vault tools to external agents. */
  readonly grimoireMcpServer?: GrimoireMcpServer;
}

/** How many closed tabs are remembered; far more than are ever being prepared at once. */
const CLOSED_OWNER_LIMIT = 256;

export function withPromptNote(prompt: string, note: string | undefined): string {
  return note ? `${prompt}\n\n${note}` : prompt;
}

/** In-memory launch and turn configuration references; never a second transcript. */
export class AntigravityAcpRequests {
  private readonly sessions = new WeakMap<ManagedAcpClient, Map<string, AcpNewSessionResponse>>();
  private readonly invocations = new Map<string, {
    readonly launch: ManagedAcpLaunchInvocation;
    model: string | null;
    session?: AcpNewSessionResponse;
    readonly mode: string;
  }>();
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
  /** Set by `dispose()`; a turn still awaiting `start()` during unload must not register afterwards. */
  private disposed = false;

  constructor(
    private readonly requests: AntigravityRequestStore,
    private readonly environment: (
      projectId?: string,
    ) => AntigravityAcpEnvironment | Promise<AntigravityAcpEnvironment>,
    private readonly expandSkill: (prompt: string) => Promise<string>,
  ) {}

  async resolve(requestRef: string): Promise<ManagedAcpExecutionInvocation> {
    const request = this.requests.resolve(requestRef);
    let environment: AntigravityAcpEnvironment;
    try {
      environment = await this.environment(request.projectId);
    } catch (error) {
      if (error instanceof ProjectLaunchRefusedError) {
        this.requests.recordRefusal(requestRef, error.message);
      }
      throw error;
    }
    const externalDirPaths = environment.supportsAddDir ? request.externalDirPaths ?? [] : [];
    const arguments_ = [
      'acp',
      ...(environment.permissionMode === 'full_access' ? ['--dangerously-skip-permissions'] : []),
      ...[...new Set([
        environment.addDirPath, ...environment.referenceDirPaths ?? [], ...externalDirPaths,
      ])]
        .flatMap(dirPath => (dirPath ? ['--add-dir', dirPath] : [])),
    ];
    const launch = buildAntigravityProcessLaunch(environment.command, arguments_, environment.environment);
    const mcpServers: AcpMcpServer[] = [];
    const sessionKey = request.scopeKey ?? requestRef;
    let toolsOffered = false;
    let toolsUnavailable = false;
    if (request.capabilities && environment.grimoireMcpServer) {
      const tools = getGrimoireToolDefinitions(request.capabilities);
      if (tools.length > 0) {
        // The tools are an extra: a server that cannot start (a port, the
        // relay script) leaves this turn without them rather than failing it.
        try {
          await environment.grimoireMcpServer.start();
          if (this.disposed
            || (request.scopeOwner !== undefined && this.closedOwners.has(request.scopeOwner))) {
            // The tab or composition closed while this turn was being prepared:
            // no tools, and nothing left registered for a tab that is gone.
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
          toolsUnavailable = true;
        }
      }
    }
    const prompt: AcpContentBlock[] = [{
      type: 'text',
      // After expansion: a leading `/skill` has to stay leading.
      text: withPromptNote(
        await this.expandSkill(request.acpPrompt ?? request.prompt),
        environment.promptNote,
      ),
    }];
    if (toolsOffered && request.capabilities) {
      prompt.push({ type: 'text', text: grimoireToolsPrompt(request.capabilities) });
    } else if (toolsUnavailable && request.capabilities) {
      prompt.push({ type: 'text', text: grimoireToolsUnavailablePrompt(request.capabilities) });
    }
    this.invocations.set(requestRef, {
      launch: {
        executable: launch.command,
        arguments: launch.args,
        cwd: environment.cwd,
        environment: Object.fromEntries(Object.entries(environment.environment)
          .filter((entry): entry is [string, string] => entry[1] !== undefined)),
      },
      model: request.model,
      mode: environment.permissionMode,
    });
    for (const image of request.images ?? []) {
      prompt.push({ type: 'image', data: image.data, mimeType: image.mediaType });
    }
    const capabilityFingerprint = request.capabilities ? [
      Boolean(request.capabilities.threadSpawner),
      Boolean(request.capabilities.threadCloser),
      Boolean(request.capabilities.threadSender),
      Boolean(request.capabilities.humanAsker),
      Boolean(request.capabilities.childInboxReader),
      ...(toolsUnavailable ? ['unavailable'] : []),
    ] : [];
    return {
      startupRef: requestRef,
      restartFingerprint: createHash('sha256').update(JSON.stringify({
        command: environment.command, cwd: environment.cwd, environment: environment.environment,
        addDirPath: environment.addDirPath,
        referenceDirPaths: environment.referenceDirPaths,
        ...(externalDirPaths.length ? { externalDirPaths } : {}),
        fullAccess: environment.permissionMode === 'full_access',
        ...(capabilityFingerprint.length ? { grimoireToolCapabilities: capabilityFingerprint } : {}),
      })).digest('hex'),
      cwd: environment.cwd,
      prompt,
      mcpServers,
      dynamicRef: requestRef,
    };
  }

  async resolveLaunch(startupRef: string): Promise<ManagedAcpLaunchInvocation> {
    const invocation = this.invocations.get(startupRef);
    if (!invocation) throw new Error('Unknown Antigravity ACP startup reference.');
    return invocation.launch;
  }

  async configure(input: Parameters<ManagedAcpExecutionDynamicApplier['apply']>[0]): Promise<void> {
    if (!input.dynamicRef) return;
    const dynamic = this.invocations.get(input.dynamicRef);
    if (!dynamic) throw new Error('Unknown Antigravity ACP configuration reference.');
    const session = this.sessions.get(input.client)?.get(input.sessionId) ?? dynamic.session;
    if (session) dynamic.session = session;
    const options = input.sessionConfigOptions ?? session?.configOptions ?? [];
    const modes = input.sessionModes ?? session?.modes;
    if (dynamic.model) {
      const offered = session?.models?.availableModels ?? [];
      const matching = offered.find(model => (model.modelId ?? model.id) === dynamic.model
        || model.name === dynamic.model);
      const modelId = matching?.modelId ?? matching?.id ?? dynamic.model;
      dynamic.model = modelId;
      // AGY's config model values select a family; set_model selects the full
      // native model id, including the effort tier named by `agy models`.
      await input.client.setModel({ sessionId: input.sessionId, modelId });
    }
    if (input.signal.aborted) throw new Error('Antigravity ACP configuration cancelled.');
    // accept-edits auto-approves only edits. Full access uses the native launch
    // flag, while the session mode is reset to default after leaving Plan.
    const mode = dynamic.mode === 'plan' ? 'plan' : 'default';
    const option = options.find(candidate => candidate.id === 'mode' && candidate.type === 'select');
    if (option?.type === 'select') {
      const available = option.options.flatMap(entry => 'options' in entry ? entry.options : [entry]);
      if (!available.some(entry => entry.value === mode)) {
        throw new Error(`Antigravity ACP does not offer ${mode} mode.`);
      }
      await input.client.setConfigOption({ sessionId: input.sessionId, configId: 'mode', type: 'select', value: mode });
    } else if (modes?.availableModes.some(entry => entry.id === mode)) {
      await input.client.setMode({ sessionId: input.sessionId, modeId: mode });
    } else if (mode === 'default') {
      // session/load may omit discovery; a successful native setter verifies
      // Safe policy instead of inheriting an unobservable previous mode.
      await input.client.setMode({ sessionId: input.sessionId, modeId: mode });
    } else {
      throw new Error(`Antigravity ACP does not offer ${mode} mode.`);
    }
  }

  release(requestRef: string): void {
    this.invocations.delete(requestRef);
  }

  forgetClient(client: ManagedAcpClient): void {
    this.sessions.delete(client);
  }

  rememberSession(client: ManagedAcpClient, session: AcpNewSessionResponse): void {
    let sessions = this.sessions.get(client);
    if (!sessions) {
      sessions = new Map();
      this.sessions.set(client, sessions);
    }
    sessions.set(session.sessionId, session);
  }

  /**
   * Releases, at once, the Grimoire tool sessions a closed tab registered.
   *
   * Only those it still owns: the same conversation opened again in another
   * tab has replaced the entry, and a late close of the old tab leaves it.
   */
  releaseOwner(owner: string): void {
    this.closedOwners.delete(owner);
    evictSet(this.closedOwners, CLOSED_OWNER_LIMIT);
    this.closedOwners.add(owner);
    for (const [sessionKey, entry] of [...this.cleanups]) {
      if (entry.owner !== owner) continue;
      this.cleanups.delete(sessionKey);
      entry.release({ now: true });
    }
  }

  dispose(): void {
    this.disposed = true;
    for (const cleanup of this.cleanups.values()) {
      cleanup.release({ now: true });
    }
    this.cleanups.clear();
    this.closedOwners.clear();
    this.invocations.clear();
  }
}

function evictSet(store: Set<string>, limit: number): void {
  while (store.size >= limit) {
    const oldest = store.keys().next();
    if (oldest.done) {
      return;
    }
    store.delete(oldest.value);
  }
}

export function grimoireToolsUnavailablePrompt(
  capabilities: GrimoireToolCapabilities,
  why = 'Grimoire could not start its local tool server for this turn.',
): string {
  const names = getGrimoireToolDefinitions(capabilities).map(tool => `\`${tool.name}\``);
  return [
    '[Grimoire tools unavailable]',
    `The Grimoire MCP tools (${names.join(', ')}) are NOT available in this session. ${why}`,
    'If asked to ask a human or to manage threads, say that these tools are unavailable and why; '
      + 'do not pretend to call them or write code that imitates them.',
  ].join('\n');
}

function grimoireToolsPrompt(capabilities: GrimoireToolCapabilities): string {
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
  return parts.join('\n');
}
