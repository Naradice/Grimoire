import { randomUUID } from 'node:crypto';

import { delayThroughWindow } from '@/app/execution/hostTimers';
import { attachmentFileName } from '@/core/attachments/AttachmentStore';
import { getProjectLabel } from '@/core/context/projectScope';
import { redactSensitiveText } from '@/core/debug/DebugLogService';
import type { ExecutionBackendDescriptor } from '@/core/execution/ExecutionBackendDescriptor';
import type { ExecutionOwner, InteractionRequest } from '@/core/execution/ExecutionContracts';
import {
  executionSessionId,
  type InteractionId,
  interactionId,
  runId,
  sessionInstanceId,
} from '@/core/execution/ExecutionIds';
import type { BackendLifecycleRegistration, ExecutionLifecycleRegistry } from '@/core/execution/ExecutionLifecycleRegistry';
import type { InboxOrigin } from '@/core/inbox/types';
import { inboxVaultId } from '@/core/inbox/vaultIdentity';
import {
  ASK_HUMAN_TOOL_NAME,
  CLARIFY_HUMAN_REQUEST_TOOL_NAME,
  getGrimoireToolDefinitions,
  GRIMOIRE_TOOL_SERVER_NAME,
  type GrimoireToolCapabilities,
} from '@/core/mcp/grimoireToolDefinitions';
import {
  type CoreBackendClient,
  CoreExecutionBackend,
  coreThreadId,
  type CoreTurn,
} from '@/core/next/CoreExecutionBackend';
import {
  type CoreContextUsage,
  CoreHttpClient,
  CoreHttpError,
  type CoreInboxQuestion,
  type CoreLaunchSettings,
  type CoreMcpServer,
  type CorePermissionMode,
  type CorePlanGate,
  type CorePlanUsageResponse,
  type CoreRoleChoice,
  type CoreRunEvent,
} from '@/core/next/CoreHttpClient';
import { getAutoCompactTokens } from '@/core/providers/autoCompact';
import type { ProviderRuntimePorts } from '@/core/providers/ProviderModule';
import { ProviderSettingsCoordinator } from '@/core/providers/ProviderSettingsCoordinator';
import {
  type BoundConversation,
  ExecutionChatRuntimeAdapter,
  type ExecutionChatRuntimeAdapterContext,
  type ExecutionChatRuntimeHostPorts,
  type ExecutionInteractionCallbacks,
  type ExecutionInteractionPresenter,
} from '@/core/runtime/execution/ExecutionChatRuntimeAdapter';
import type { ChatRuntimeQueryOptions, ChatTurnRequest, PreparedChatTurn } from '@/core/runtime/types';
import type { TodoItem } from '@/core/tools/todo';
import { TOOL_TODO_WRITE } from '@/core/tools/toolNames';
import type { ChatMessage, ImageAttachment, StreamChunk, UsageInfo } from '@/core/types';
import type { ExternalAgentReport, ExternalAgentTask } from '@/core/types';
import type { ProviderId } from '@/core/types/provider';
import { isGrimoireNotice } from '@/features/chat/roles/grimoireNotice';
import { t } from '@/i18n/i18n';
import type GrimoirePlugin from '@/main';
import { decodeAntigravityModelId } from '@/providers/antigravity/models';
import { maybeGetClaudeWorkspaceServices } from '@/providers/claude/app/ClaudeWorkspaceServices';
import {
  CLAUDE_TASK_PLAN_TOOL_ID,
  type ClaudeTaskPlanState,
  createClaudeTaskPlanState,
  recordTaskToolResult,
  recordTaskToolUse,
} from '@/providers/claude/stream/claudeTaskPlanState';
import { getContextWindowSize } from '@/providers/claude/types/models';
import { ProjectLaunchRefusedError } from '@/providers/shared/projectFolder';
import { appendBrowserContext } from '@/utils/browser';
import { appendCanvasContext } from '@/utils/canvas';
import {
  appendContextFiles,
  appendCurrentNote,
  appendExcludedFoldersContext,
  appendProjectWorkspaceContext,
  appendThreadRoleContext,
  appendVaultSearchContext,
} from '@/utils/context';
import { appendEditorContext } from '@/utils/editor';

import { type CoreManagedClient, coreRoleId, registerManagedThread } from './coreManagedThread';
import { coreRunProject } from './coreProject';

/** The providers Core can run today, under the id Core knows each one by. */
export const CORE_PROVIDER_IDS = {
  antigravity: 'acp-agy',
  claude: 'claude',
  codex: 'codex',
} as const;

export type CoreRoutedProviderId = keyof typeof CORE_PROVIDER_IDS;

export interface CoreConnection {
  readonly baseUrl: string;
  readonly token: string;
}

/** The command that asks a provider to compact the conversation it holds. */
const COMPACT_COMMAND = /^\/compact(\s|$)/i;

/** Messages replayed into a session Core has not seen. */
const HISTORY_WINDOW = 12;

/** Where Core run ids are kept across reloads, so their answers are not lost. */
const PENDING_RUNS_KEY = 'grimoire-core-pending-runs';

interface PendingRun {
  readonly threadId: string;
  readonly runId: string;
  readonly startedAtMs?: number;
}

/** A turn Core is still on that no live turn of this plugin instance draws. */
export interface CoreWorkingRun {
  readonly startedAtMs: number;
  stop(): Promise<void>;
  /** A turn whose watcher is another tab's: not to be drawn while this one is streaming it. */
  readonly watched?: boolean;
  /** No turn: the task waits for a person, and `stop` cancels it. */
  readonly waiting?: { readonly inboxDown: boolean };
}

export interface CoreChatExecutionOptions {
  readonly plugin: GrimoirePlugin;
  readonly registry: ExecutionLifecycleRegistry;
  readonly providerId: CoreRoutedProviderId;
  readonly descriptor: ExecutionBackendDescriptor;
  readonly capabilities: ExecutionChatRuntimeAdapterContext['capabilities'];
  connection(): Promise<CoreConnection>;
  client?(connection: CoreConnection): CoreBackendClient;
  readonly followPollMs?: number;
}

/** How often an open conversation asks Core what happened between its turns. */
const FOLLOW_POLL_MS = 2000;

/** An answer the provider gave by itself, as the conversation stores it. */
export interface CoreWokenAnswer {
  readonly messageId: string;
  readonly text: string;
  readonly occurredAt: number;
}

export interface CoreFollowerHooks {
  /** `false` when it could not be saved, so that it is offered again. */
  saveAnswer(answer: CoreWokenAnswer): Promise<boolean>;
  /** Called when the number of running background tasks changes. */
  showTasks(count: number, stop: () => Promise<void>): void;
  /** Called on each look; `null` when Core is on no such turn. */
  showWorking(run: CoreWorkingRun | null): void;
  callbacks(): Readonly<ExecutionInteractionCallbacks>;
  /** Sends a notice to the thread; `false` when it cannot take one now. */
  deliverNotice?(text: string): Promise<boolean>;
  /**
   * Draws a run Core began, live or after the fact. `false` while the chat is busy, so that it is
   * offered again.
   */
  observeRun?(run: CoreObservedRun): boolean;
}

/** A run Core began on a conversation's thread. */
export interface CoreObservedRun {
  readonly runId: string;
  /** What Core asked, as the chat shows it. */
  readonly display: string;
  /** Core tells whoever delegated when this run's task ends. */
  readonly ownsCompletion: boolean;
  /** What external agents answered, where this run reports it. */
  readonly external?: ExternalAgentReport[];
  readonly createdAtMs: number;
  readonly running: boolean;
  /** The whole answer, once the run has completed. */
  readonly output?: string;
}

/** A child thread Core is to run, as the plugin would have run it. */
export interface CoreChildStart {
  readonly parentConversationId: string;
  readonly conversationId: string;
  readonly rolePath: string;
  readonly title: string;
  readonly message: string;
  readonly projectId: string | undefined;
  readonly model: string | undefined;
  readonly reasoning: string | undefined;
  readonly capabilities: GrimoireToolCapabilities | undefined;
  readonly origin: InboxOrigin | undefined;
  readonly operationId: string;
}

export type CoreChildOutcome =
  | { readonly ok: true; readonly warning?: string }
  | { readonly ok: false; readonly reason: string; readonly message: string };

/** One provider's chat, run by Grimoire Core in place of a local provider process. */
export class CoreChatExecution {
  private readonly turns = new Map<string, PendingTurn>();
  private readonly backend: CoreExecutionBackend;
  private refusal: string | undefined;
  /** What Core said about each thread's failed run, until the chat shows it. */
  private readonly runFailures = new Map<string, string>();
  /** Why the last turn's project folder could not be used, in words for the person. */
  private projectRefusal: string | undefined;
  /** Why the last turn's pictures could not be sent, in words for the person. */
  private imageRefusal: string | undefined;

  constructor(private readonly options: CoreChatExecutionOptions) {
    this.backend = new CoreExecutionBackend({
      descriptor: options.descriptor,
      coreProviderId: CORE_PROVIDER_IDS[options.providerId],
      client: () => this.client(),
      refused: code => { this.refusal = code; },
      failed: (threadId, message) => { this.runFailures.set(threadId, message); },
      detaching: () => options.plugin.isUnloadingPlugin?.() === true,
      ledger: {
        started: (threadId, id) => this.savePendingRuns([...this.pendingRuns(), { threadId, runId: id, startedAtMs: Date.now() }]),
        ended: id => this.savePendingRuns(this.pendingRuns().filter(run => run.runId !== id)),
      },
      resolveTurn: requestRef => {
        const turn = this.turns.get(requestRef);
        if (!turn) throw new Error('Unknown Core request reference.');
        this.turns.delete(requestRef);
        return this.withTools(turn);
      },
      sessionInstanceIdFactory: () => sessionInstanceId(opaqueId('si')),
      interactionIdFactory: () => interactionId(opaqueId('ix')),
      delay: delayThroughWindow,
    });
  }

  private pendingRuns(): PendingRun[] {
    const saved: unknown = this.options.plugin.app?.loadLocalStorage?.(PENDING_RUNS_KEY);
    return Array.isArray(saved) ? saved as PendingRun[] : [];
  }

  private savePendingRuns(runs: PendingRun[]): void {
    this.options.plugin.app?.saveLocalStorage?.(PENDING_RUNS_KEY, runs.length ? runs : null);
  }

  /**
   * Collects the answers of turns an earlier plugin instance left running, and
   * returns the ids of those still at work.
   */
  private async recoverRuns(
    client: CoreBackendClient,
    threadId: string,
    hooks: CoreFollowerHooks,
  ): Promise<string[]> {
    const running: string[] = [];
    for (const pending of this.pendingRuns()) {
      if (pending.threadId !== threadId || this.backend.watches(pending.runId)) continue;
      let answer = '';
      try {
        const state = await client.getRun(pending.runId);
        if (state.status === 'running' || state.status === 'queued') {
          running.push(pending.runId);
          continue;
        }
        if (state.status === 'completed') answer = state.run.outputText ?? '';
      } catch (error) {
        // Only a run Core no longer knows is given up; anything else is asked again.
        if (!(error instanceof CoreHttpError && error.status === 404)) continue;
      }
      if (answer && !await hooks.saveAnswer({
        messageId: `assistant-core-${pending.runId}`,
        text: answer,
        occurredAt: Date.now(),
      })) continue;
      this.savePendingRuns(this.pendingRuns().filter(run => run.runId !== pending.runId));
    }
    return running;
  }

  /** The provider's own rate limit reports, as Core kept them. */
  async rateLimits(): Promise<unknown[]> {
    const usage = await (await this.client()).getProviderUsage?.();
    return usage?.[CORE_PROVIDER_IDS[this.options.providerId]]?.map(entry => entry.payload) ?? [];
  }

  /** What holds for new work of this provider on `model`; null where nothing does. */
  async planGate(model?: string): Promise<CorePlanGate | null> {
    const { plugin, providerId } = this.options;
    const id = coreModel(plugin, providerId, model);
    const usage = await (await this.client()).getPlanUsage?.({
      provider: CORE_PROVIDER_IDS[providerId],
      ...(id ? { model: id } : {}),
    });
    return usage?.gate ?? null;
  }

  /** What Core read of every plan, by the plugin's provider ids. */
  async planUsage(): Promise<CorePlanUsageResponse | null> {
    const usage = await (await this.client()).getPlanUsage?.();
    if (!usage) return null;
    const { plans } = usage;
    return {
      ...usage,
      ...(plans ? {
        plans: Object.fromEntries(Object.entries(CORE_PROVIDER_IDS)
          .flatMap(([providerId, coreId]) => plans[coreId] ? [[providerId, plans[coreId]]] : [])),
      } : {}),
    };
  }

  private async client(): Promise<CoreBackendClient> {
    const connection = await this.options.connection();
    return this.options.client?.(connection) ?? new CoreHttpClient(connection);
  }

  /**
   * Watches one conversation for what Core does without being asked: answers to
   * finished background tasks, what those turns want decided, and the tasks
   * still running. Returns how to stop watching.
   */
  follow(conversationId: string, hooks: CoreFollowerHooks): () => void {
    const threadId = coreThreadId({ kind: 'conversation', ownerId: conversationId });
    const presenter = new CoreInteractionPresenter(
      this.backend,
      () => hooks.callbacks(),
      () => corePermissionMode(this.options.plugin, this.options.providerId),
    );
    const releaseSettled = this.backend.onSettled(ref => presenter.dismiss(ref));
    const saved = new Set<string>();
    const asked = new Map<string, string>();
    let running = 0;
    const workingSince = new Map<string, number>();
    let stopped = false;

    const look = async () => {
      const client = await this.client();
      const state = await client.getThreadBackground(threadId);
      if (stopped) return;
      const tasks = state.sessions.flatMap(session => session.tasks
        .filter(task => task.status === 'running')
        .map(task => [session.id, task.taskId] as const));
      if (tasks.length !== running) {
        running = tasks.length;
        hooks.showTasks(running, async () => {
          const running = async () => (await client.getThreadBackground(threadId)).sessions
            .flatMap(session => session.tasks
              .filter(task => task.status === 'running')
              .map(task => [session.id, task.taskId] as const));
          for (const [sessionId, taskId] of await running()) {
            try {
              await client.stopBackgroundTask(sessionId, taskId);
            } catch (error) {
              // Where a provider cannot stop one task, the first stop ended them all.
              if ((await running()).length) throw error;
            }
          }
        });
      }
      for (const run of state.runs) {
        // A run Core began is drawn as a turn, from its beginning, so there is no answer to add.
        if (run.source === 'a2a' && hooks.observeRun) {
          if (saved.has(run.id)) continue;
          // Runs come oldest first and a chat only appends, so nothing later is
          // added until this one is in it whole.
          if (!hooks.observeRun({
            runId: run.id,
            display: run.display ?? '',
            ownsCompletion: run.ownsCompletion === true,
            ...(run.external?.length ? { external: run.external } : {}),
            createdAtMs: run.createdAtMs,
            running: run.status === 'running',
            ...(run.status === 'completed' && run.output ? { output: run.output } : {}),
          })) break;
          saved.add(run.id);
          continue;
        }
        if (run.status === 'completed' && !saved.has(run.id) && run.output) {
          const done = await hooks.saveAnswer({
            messageId: `assistant-core-${run.id}`,
            text: run.output,
            occurredAt: run.createdAtMs,
          });
          // Not kept yet: nothing later may get in ahead of it.
          if (!done) break;
          saved.add(run.id);
        }
      }
      if (hooks.deliverNotice && client.getThreadNotices) {
        for (const notice of (await client.getThreadNotices(threadId)).notices) {
          if (stopped || !await hooks.deliverNotice(notice.text)) break;
          await client.markNoticeDelivered?.(notice.id);
        }
      }
      const woken = state.runs.filter(run => run.status === 'running'
        && !(run.source === 'a2a' && hooks.observeRun));
      const recovered = await this.recoverRuns(client, threadId, hooks);
      if (stopped) return;
      const open = new Set([...woken.map(run => run.id), ...recovered]);
      // A turn still watched from a chat that was closed runs on; a chat opened again shows it.
      const watched = this.pendingRuns()
        .filter(run => run.threadId === threadId && this.backend.watches(run.runId))
        .map(run => run.runId);
      const workingId = [...open][0] ?? watched[0];
      if (workingId) {
        workingSince.set(workingId, workingSince.get(workingId)
          ?? woken.find(run => run.id === workingId)?.createdAtMs
          ?? this.pendingRuns().find(run => run.runId === workingId)?.startedAtMs
          ?? Date.now());
      }
      const waiting = state.waiting;
      hooks.showWorking(workingId ? {
        startedAtMs: workingSince.get(workingId) ?? Date.now(),
        stop: () => client.cancelRun(workingId, true).then(() => undefined),
        ...(open.has(workingId) ? {} : { watched: true }),
      } : waiting && client.cancelTask ? {
        startedAtMs: Date.now(),
        stop: () => client.cancelTask!(waiting.taskId),
        waiting: { inboxDown: typeof waiting.inboxDownSinceMs === 'number' },
      } : null);
      if (!open.size && !asked.size) return;
      for (const question of await client.listInboxQuestions(threadId)) {
        const known = asked.get(question.externalId);
        if (known) {
          // Answered or withdrawn elsewhere: take the prompt down.
          if (question.status !== 'open') this.backend.settle(known);
          continue;
        }
        if (question.status !== 'open' || !question.runId || !open.has(question.runId)) continue;
        const callbacks = hooks.callbacks();
        // No chat to ask yet: it stays in the inbox and is looked at again.
        if (!(question.kind === 'approval' ? callbacks.approval : callbacks.question)) continue;
        const id = interactionId(opaqueId('ix'));
        asked.set(question.externalId, id);
        this.backend.open(id, question);
        void this.askInChat(presenter, id, question).catch(() => undefined);
      }
    };

    void (async () => {
      while (!stopped) {
        // Core may be restarting; the next look finds what was missed.
        await look().catch(() => undefined);
        await delayThroughWindow(this.options.followPollMs ?? FOLLOW_POLL_MS);
      }
    })();

    return () => {
      stopped = true;
      hooks.showWorking(null);
      presenter.dismissAll();
      releaseSettled();
    };
  }

  private async askInChat(
    presenter: CoreInteractionPresenter,
    id: InteractionId,
    question: CoreInboxQuestion,
  ): Promise<void> {
    const answer = await presenter.present({
      interactionId: id,
      // Core's run has no kernel run here; the prompt needs none.
      runId: runId(opaqueId('run')),
      kind: question.kind === 'approval' ? 'approval' : 'question',
      presentationRef: id,
      responseIds: question.kind === 'approval'
        ? (question.options ?? []).map(option => option.id)
        : ['answered'],
    });
    if (!answer) return;
    const responseId = typeof answer === 'string' ? answer : answer.responseId;
    await this.backend.resolve({
      interactionId: id,
      responseId,
      resolvedAt: Date.now(),
      ...(typeof answer === 'string' ? {} : { payload: answer.payload }),
    });
  }

  createBackendRegistration(): BackendLifecycleRegistration {
    return { backend: this.backend, interactions: this.backend };
  }

  /**
   * Offers the run the same MCP servers a local turn gets: the user's managed
   * ones, and Grimoire's own tools, which keep writing to the Obsidian inbox.
   */
  private async withTools(turn: PendingTurn): Promise<CoreTurn> {
    const { plugin, providerId } = this.options;
    if (turn.observeRunId) {
      return { prompt: turn.prompt, permissionMode: turn.permissionMode, observeRunId: turn.observeRunId };
    }
    const mcpServers: CoreMcpServer[] = [];
    if (providerId === 'claude' && !turn.compact) {
      const managed = maybeGetClaudeWorkspaceServices(plugin)?.mcpManager.getActiveServers(turn.mentions);
      for (const [name, config] of Object.entries(managed ?? {})) {
        if ('command' in config) {
          mcpServers.push({ name, command: config.command, args: config.args, env: config.env });
        } else if ('url' in config && config.url) {
          mcpServers.push({
            name,
            type: config.type === 'sse' ? 'sse' : 'http',
            url: config.url,
            ...(config.headers && Object.keys(config.headers).length ? { headers: config.headers } : {}),
          });
        }
      }
    }
    // Before anything else: a turn whose folder cannot be used does not run.
    this.projectRefusal = undefined;
    const project = await coreRunProject(plugin, providerId, turn.projectId).catch((error: unknown) => {
      if (error instanceof ProjectLaunchRefusedError) this.projectRefusal = error.message;
      throw error;
    });
    let prompt = turn.prompt;
    this.imageRefusal = undefined;
    const images = turn.compact ? [] : await this.storedImages(turn.images).catch((error: unknown) => {
      if (error instanceof ImagesUnavailableError) this.imageRefusal = error.message;
      throw error;
    });
    // A compaction is a command, not a message: no tools are offered and no text is added.
    if (turn.compact) {
      return {
        prompt,
        permissionMode: turn.permissionMode,
        mcpServers: [],
        model: turn.model,
        ...(turn.autoCompactTokens ? { autoCompactTokens: turn.autoCompactTokens } : {}),
        compact: true,
        ...(project ? { project } : {}),
      };
    }
    const tools = turn.capabilities ? getGrimoireToolDefinitions(turn.capabilities) : [];
    const server = plugin.grimoireMcpServer;
    let config: ReturnType<NonNullable<typeof server>['getMcpServerConfig']> | undefined;
    if (turn.capabilities && tools.length && server) {
      await server.start();
      server.registerSession(turn.scopeKey, turn.capabilities);
      config = server.getMcpServerConfig(turn.scopeKey);
    }
    const delegation = await this.registerRole(turn);
    let offered = tools.map(tool => tool.name);
    if (await this.leaveToCore(turn, offered, config?.args[1])) {
      // The wordstation inbox takes no clarification.
      offered = offered.filter(name => name !== CLARIFY_HUMAN_REQUEST_TOOL_NAME);
    } else if (config) {
      mcpServers.push({ name: config.name, command: config.command, args: [...config.args] });
    } else {
      offered = [];
    }
    const toolNote = offered.length
      ? `\n\nThe MCP server \`${GRIMOIRE_TOOL_SERVER_NAME}\` offers these Grimoire tools: `
        + `${offered.join(', ')}.`
      : '';
    // A task's text is quoted back to whoever asked, so it carries no list of tools.
    const note = (turn.brief ? '' : toolNote) + (delegation ?? '');
    prompt += note;
    return {
      prompt,
      ...(turn.replayPrompt ? { replayPrompt: turn.replayPrompt + note } : {}),
      permissionMode: turn.permissionMode,
      mcpServers,
      model: turn.model,
      ...(turn.reasoning ? { reasoning: turn.reasoning } : {}),
      ...(turn.autoCompactTokens ? { autoCompactTokens: turn.autoCompactTokens } : {}),
      ...(project ? { project } : {}),
      ...(images.length ? { images } : {}),
    };
  }

  /**
   * Has Core start a child thread, with the settings a turn of the child's own would have had:
   * its model and project, this provider's permission mode and MCP servers, and its tools.
   */
  async startChild(start: CoreChildStart): Promise<CoreChildOutcome> {
    const { plugin, providerId } = this.options;
    const permissionMode = corePermissionMode(plugin, providerId);
    const model = coreModel(plugin, providerId, start.model);
    const threadId = coreThreadId({ kind: 'conversation', ownerId: start.conversationId });
    const client = await this.client();
    if (!client.spawnThread) return { ok: false, reason: 'unavailable', message: 'Core cannot start threads.' };
    // The thread exists before it is described or registered.
    await client.createThread({ threadId }).catch(() => undefined);
    const turn = await this.withTools({
      compact: false,
      brief: true,
      prompt: start.message,
      permissionMode,
      model,
      reasoning: start.reasoning,
      autoCompactTokens: getAutoCompactTokens(plugin.settings, providerId),
      mentions: new Set<string>(),
      capabilities: start.capabilities,
      scopeKey: start.conversationId,
      projectId: start.projectId,
      conversationId: start.conversationId,
      rolePath: start.rolePath,
      origin: start.origin,
      images: undefined,
    });
    const execution: CoreLaunchSettings = {
      providerId: CORE_PROVIDER_IDS[providerId],
      permissionMode: turn.permissionMode,
      ...(turn.model ? { model: turn.model } : {}),
      ...(turn.reasoning ? { reasoning: turn.reasoning } : {}),
      ...(turn.autoCompactTokens ? { autoCompactTokens: turn.autoCompactTokens } : {}),
      ...(turn.project ? { project: turn.project } : {}),
      ...(turn.mcpServers?.length ? { mcpServers: turn.mcpServers } : {}),
    };
    const answer = await client.spawnThread({
      operationId: start.operationId,
      parentThreadId: coreThreadId({ kind: 'conversation', ownerId: start.parentConversationId }),
      childThreadId: threadId,
      childRoleId: coreRoleId(start.rolePath),
      childName: start.title,
      text: turn.prompt,
      display: start.message,
      execution,
    });
    return answer.taskId
      ? { ok: true, ...(answer.warning ? { warning: answer.warning } : {}) }
      : { ok: false, reason: answer.refused ?? 'unavailable', message: answer.message ?? 'Core did not start the thread.' };
  }

  /** A task as Core holds it, for a person reading what an external agent answered. */
  async readTask(taskId: string): Promise<ExternalAgentTask | null> {
    const client = await this.client();
    return await client.getTask?.(taskId) ?? null;
  }

  /** Whether Core runs new delegated work itself, and whether it records what it would have done. */
  async managedMode(): Promise<{ enabled: boolean; shadow: boolean }> {
    try {
      const settings = await (await this.client()).getA2aSettings?.();
      return { enabled: settings?.enabled === true, shadow: settings?.shadow === true };
    } catch {
      return { enabled: false, shadow: false };
    }
  }

  /**
   * Makes a role thread an agent's, where Core runs managed tasks. A failure costs the turn its
   * delegation, never the turn.
   */
  private async registerRole(turn: PendingTurn): Promise<string | null> {
    const { plugin } = this.options;
    const { conversationId, rolePath, projectId } = turn;
    if (!conversationId) return null;
    try {
      const client = await this.client();
      if (!client.getA2aSettings) return null;
      const threadId = coreThreadId({ kind: 'conversation', ownerId: conversationId });
      if (turn.byPerson) await client.reportPersonWrote?.(threadId);
      if (!rolePath) return null;
      const project = await coreRunProject(plugin, this.options.providerId, projectId);
      const delegateChoices = await this.delegateChoices(projectId ?? null);
      const workspace = plugin.settings.contextEngine.projectWorkspaces.find(entry => entry.id === projectId);
      return await registerManagedThread(client as CoreManagedClient, plugin.app.vault, {
        delegateChoices,
        threadId,
        conversationId,
        projectId,
        ...(workspace ? { projectName: getProjectLabel(workspace) } : {}),
        rolePath,
        delegateExecution: {
          providerId: CORE_PROVIDER_IDS[this.options.providerId],
          permissionMode: turn.permissionMode,
          ...(project ? { project } : {}),
        },
      }, error => plugin.recordDebugLog({ error, event: 'a2a.registerFailed', level: 'warn', scope: 'core' }));
    } catch (error) {
      plugin.recordDebugLog({ error, event: 'a2a.registerFailed', level: 'warn', scope: 'core' });
      return null;
    }
  }

  /** The providers Core runs, each with how a thread on it is run and the models it may be given. */
  private async delegateChoices(projectId: string | null): Promise<CoreRoleChoice[]> {
    const { plugin } = this.options;
    const choices: CoreRoleChoice[] = [];
    for (const { providerId, models } of plugin.delegateModelChoices?.(projectId ?? null) ?? []) {
      if (!(providerId in CORE_PROVIDER_IDS) || !plugin.getApplicationRuntimeOrNull?.()?.runsOnCore(providerId)) continue;
      const id = providerId as CoreRoutedProviderId;
      const project = await coreRunProject(plugin, id, projectId ?? undefined);
      const autoCompactTokens = getAutoCompactTokens(plugin.settings, id);
      choices.push({
        provider: id,
        execution: {
          providerId: CORE_PROVIDER_IDS[id],
          permissionMode: corePermissionMode(plugin, id),
          ...(autoCompactTokens ? { autoCompactTokens } : {}),
          ...(project ? { project } : {}),
        },
        models: models.flatMap(one => {
          const model = coreModel(plugin, id, one.id);
          return model ? [{ ...one, model, reasoning: [...one.reasoning] }] : [];
        }),
      });
    }
    return choices;
  }

  /**
   * Names each picture by its file in the vault's attachment store, which Core reads and
   * checks itself: the bytes stay out of the request. One the store does not hold yet is
   * stored first.
   */
  private async storedImages(images: ImageAttachment[] | undefined): Promise<{ file: string }[]> {
    const store = this.options.plugin.storage?.attachments;
    const files: { file: string }[] = [];
    for (const image of images ?? []) {
      let hash = image.hash;
      if (!hash || !(await store?.read(hash, image.mediaType))) {
        if (!store || !image.data) throw new ImagesUnavailableError(t('chat.ui.coreImages.unavailable', { name: image.name }));
        const bytes = Buffer.from(image.data, 'base64');
        hash = (await store.put(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength), image.mediaType)).hash;
      }
      files.push({ file: attachmentFileName(hash, image.mediaType) });
    }
    return files;
  }

  /**
   * Describes the thread to Core, and says whether Core's own `grimoire` server
   * takes this run's tools. It does for a wordstation inbox, which Core can
   * register with while Obsidian is closed.
   */
  private async leaveToCore(turn: PendingTurn, tools: string[], pluginServerUrl?: string): Promise<boolean> {
    const { plugin, providerId } = this.options;
    const { conversationId, origin } = turn;
    if (!conversationId) return false;
    const inbox = plugin.inbox;
    const wanted = plugin.settings.inboxBackend === 'wordstation'
      && !!inbox?.isReady() && !!origin && tools.includes(ASK_HUMAN_TOOL_NAME);
    const open = wanted && inbox
      ? inbox.entries().map(entry => entry.item).filter(item => item.status === 'open')
      : [];
    const vaultId = wanted ? inboxVaultId(plugin.app) : undefined;
    try {
      const client = await this.client();
      // Told with no tools too: Core would go on serving what it was told before.
      const { servesTools } = await client.describeGrimoireTools(
        coreThreadId({ kind: 'conversation', ownerId: conversationId }),
        {
          ...(wanted ? { vaultName: plugin.app.vault.getName() } : {}),
          ...(vaultId ? { vaultId } : {}),
          ...(wanted && pluginServerUrl ? { pluginServerUrl } : {}),
          tools: wanted ? tools.filter(name => name !== CLARIFY_HUMAN_REQUEST_TOOL_NAME) : [],
          origin: origin ?? { conversationId, providerId, threadTitle: '' },
          openItems: open
            .filter(item => item.origin.conversationId === conversationId)
            .map(({ id, question }) => ({ id, question })),
          openInVault: open.length,
        },
      );
      // Which server takes the tools decides whether they work with Obsidian closed.
      plugin.recordDebugLog({
        data: { reason: !wanted ? 'not-wanted' : servesTools ? 'core' : 'no-tool-script' },
        event: 'inbox.described',
        level: 'debug',
        scope: 'core',
      });
      return wanted && servesTools;
    } catch (error) {
      plugin.recordDebugLog({ error, event: 'inbox.describeFailed', level: 'warn', scope: 'core' });
      return false;
    }
  }

  createRuntime(): ExecutionChatRuntimeAdapter {
    const { plugin, providerId } = this.options;
    const tabId = opaqueId('coretab');
    let conversation: BoundConversation | null = null;
    const owner = (): ExecutionOwner => (conversation?.id
      ? { kind: 'conversation', ownerId: conversation.id }
      : { kind: 'internal-service', ownerId: tabId });
    let sessionId: string | null = null;
    /** Folds Claude's task calls into the one plan the chat draws, as the local chat does. */
    const taskPlan = createClaudeTaskPlanState();
    /** The model the last turn asked for, which names the window when the provider does not. */
    let lastModel: string | undefined;
    let lastContextWindow: number | undefined;
    let adapter: ExecutionChatRuntimeAdapter | undefined;
    const presenter = new CoreInteractionPresenter(this.backend,
      () => (adapter?.interactionCallbacks() ?? {}),
      () => corePermissionMode(plugin, providerId));
    const releaseSettled = this.backend.onSettled(ref => presenter.dismiss(ref));
    // A session id minted by a local provider process means nothing to Core.
    const storedSessionId = () => (conversation?.providerState?.grimoireCore === true
      ? conversation.sessionId ?? null
      : null);
    const ports: ExecutionChatRuntimeHostPorts = {
      syncConversation: next => {
        if (next?.id !== conversation?.id) sessionId = null;
        conversation = next;
      },
      prepareTurn: (request: ChatTurnRequest) => {
        // The provider reads `/compact` as a command, so no context is added to it.
        const isCompact = COMPACT_COMMAND.test(request.text);
        const prompt = isCompact ? request.text.trim() : buildPrompt(request);
        return {
          isCompact,
          mcpMentions: request.enabledMcpServers ?? new Set<string>(),
          persistedContent: prompt,
          prompt,
          request,
        };
      },
      encodeRequestRef: (
        turn: PreparedChatTurn,
        history?: ChatMessage[],
        queryOptions?: ChatRuntimeQueryOptions,
      ) => {
        // Antigravity's Core adapter has no way to hand a picture to the CLI.
        if (turn.request.images?.length && providerId === 'antigravity') {
          throw new Error(t('chat.ui.coreImages.unsupported'));
        }
        // Nothing to compact until Core has a session: the command would be sent to the
        // model as a message, and answered at the price of one.
        if (turn.isCompact && !ports.currentSessionId()) {
          throw new Error(t('chat.ui.coreCompact.nothingToCompact'));
        }
        lastModel = coreModel(plugin, providerId, queryOptions?.model);
        const requestRef = opaqueId('corereq');
        const observeRunId = turn.request.observedRunId;
        this.turns.set(requestRef, {
          ...(observeRunId ? { observeRunId } : {}),
          byPerson: !observeRunId && !isGrimoireNotice(turn.request.text),
          compact: turn.isCompact,
          prompt: turn.isCompact || ports.currentSessionId()
            ? turn.prompt
            : withHistory(turn.prompt, history),
          replayPrompt: replayPromptFor(turn, ports.currentSessionId(), history),
          permissionMode: corePermissionMode(plugin, providerId),
          model: coreModel(plugin, providerId, queryOptions?.model),
          reasoning: queryOptions?.reasoning,
          autoCompactTokens: getAutoCompactTokens(plugin.settings, providerId),
          mentions: turn.mcpMentions,
          capabilities: toolCapabilities(adapter),
          scopeKey: conversation?.id ?? tabId,
          projectId: queryOptions?.projectId ?? conversation?.projectId,
          conversationId: conversation?.id,
          rolePath: turn.request.threadRoleContext?.notePath,
          images: turn.request.images?.length ? [...turn.request.images] : undefined,
          origin: (adapter?.interactionCallbacks() as ExecutionInteractionCallbacks | undefined)
            ?.inboxOrigin?.() ?? undefined,
        });
        return requestRef;
      },
      currentSessionId: () => sessionId ?? storedSessionId(),
      interactionPresenter: presenter,
      delay: delayThroughWindow,
      reportCleanupFailure: error => {
        plugin.recordDebugLog({
          error,
          event: 'execution.cleanup.failed',
          level: 'warn',
          scope: 'core',
        });
      },
      describeFailure: reason => {
        if (reason === 'provider-failure') {
          const threadId = coreThreadId(owner());
          const message = this.runFailures.get(threadId);
          this.runFailures.delete(threadId);
          // A usage limit or an expired login is only in these words.
          if (message) return redactSensitiveText(message.replace(/\s+/g, ' '));
        }
        if (reason === 'spawn-failed' && this.imageRefusal) {
          const refusal = this.imageRefusal;
          this.imageRefusal = undefined;
          return refusal;
        }
        if (reason === 'spawn-failed' && this.projectRefusal) {
          const refusal = this.projectRefusal;
          this.projectRefusal = undefined;
          return refusal;
        }
        if (reason === 'pre-dispatch-rejected' && this.refusal === 'session_settings_changed') {
          this.refusal = undefined;
          return t('chat.ui.coreTasks.settingsChanged');
        }
        return reason === 'spawn-failed' || reason === 'pre-dispatch-rejected'
          ? 'Grimoire Core did not start this turn. Check that the Core launcher is running and '
            + 'that this provider is signed in there.'
          : undefined;
      },
      presentProviderContent: payload => {
        const item = payload as { type?: unknown; sessionId?: unknown } | null;
        if (item?.type === 'core-session' && typeof item.sessionId === 'string') {
          sessionId = item.sessionId;
        }
        if (item?.type === 'start-unanswered') {
          return [{
            type: 'notice',
            level: 'warning',
            content: 'Grimoire Core did not answer in time, so this turn may or may not have started. '
              + 'Check Open Core workspace before sending it again, and that the Core launcher is running.',
          }];
        }
        if (item?.type === 'session-replayed') {
          return [{ type: 'notice', content: t('chat.ui.coreResume.replayed'), level: 'info' }];
        }
        if (item?.type === 'context-compacted') {
          // The provider does not say how small the conversation became, so the meter is
          // emptied rather than left at the size from before; the next turn reports the real one.
          const emptied: StreamChunk[] = lastContextWindow
            ? [{
              type: 'usage',
              usage: {
                ...(lastModel ? { model: lastModel } : {}),
                inputTokens: 0,
                cacheCreationInputTokens: 0,
                cacheReadInputTokens: 0,
                contextWindow: lastContextWindow,
                contextWindowIsAuthoritative: true,
                contextTokens: 0,
                percentage: 0,
              },
              ...(sessionId ? { sessionId } : {}),
            }]
            : [];
          return [{ type: 'context_compacted' }, ...emptied];
        }
        if (item?.type === 'activity') {
          return activityChunks((item as { event?: CoreRunEvent['payload'] }).event, taskPlan);
        }
        if (item?.type === 'context-usage') {
          const usage = contextUsageInfo(
            providerId, lastModel, (item as { usage?: CoreContextUsage }).usage,
            getAutoCompactTokens(plugin.settings, providerId),
          );
          if (usage) lastContextWindow = usage.contextWindow;
          return usage ? [{ type: 'usage', usage, ...(sessionId ? { sessionId } : {}) }] : [];
        }
        return [];
      },
    };
    adapter = new CoreRuntimeAdapter(
      {
        registry: this.options.registry,
        backendId: this.options.descriptor.backendId,
        capabilities: this.options.capabilities,
        owner,
        nextExecutionSessionId: () => executionSessionId(opaqueId('es')),
        nextRunId: () => runId(opaqueId('run')),
      },
      ports,
      coreRuntimePorts(providerId, () => sessionId),
      () => {
        presenter.dismissAll();
        releaseSettled();
      },
    );
    return adapter;
  }
}

class ImagesUnavailableError extends Error {}

interface PendingTurn {
  readonly prompt: string;
  /** The turn with the earlier conversation in front, for when the resumed session is gone. */
  readonly replayPrompt?: string;
  /** `/compact`: Core's provider compacts the session it resumes, and nothing else rides along. */
  readonly compact: boolean;
  readonly permissionMode: CorePermissionMode;
  readonly model: string | undefined;
  readonly reasoning: string | undefined;
  /** Where the provider compacts by itself; `undefined` leaves the CLI's own default. */
  readonly autoCompactTokens: number | undefined;
  readonly mentions: Set<string>;
  readonly capabilities: GrimoireToolCapabilities | undefined;
  readonly scopeKey: string;
  readonly projectId: string | undefined;
  readonly conversationId: string | undefined;
  /** The thread's role note, where it has one. */
  readonly rolePath: string | undefined;
  readonly origin: InboxOrigin | undefined;
  /** Pictures attached to this turn; they belong to the turn, never to the session's launch. */
  readonly images: ImageAttachment[] | undefined;
  /** The text becomes a task's brief. */
  readonly brief?: boolean;
  /** The person wrote this, rather than Grimoire or Core. */
  readonly byPerson?: boolean;
  /** A run Core began, which this turn only watches. */
  readonly observeRunId?: string;
}

/** The picked model as the CLI names it, or `undefined` to keep the CLI's default. */
function coreModel(plugin: GrimoirePlugin, providerId: ProviderId, picked?: string): string | undefined {
  const saved = ProviderSettingsCoordinator.getProviderSettingsSnapshot(plugin.settings, providerId).model;
  const model = picked || (typeof saved === 'string' ? saved : '');
  if (providerId === 'antigravity') return decodeAntigravityModelId(model) ?? undefined;
  return model || undefined;
}

/**
 * What the provider did besides speak, as the chat already draws it: the same chunks the local
 * Claude produces, so tool cards, thinking and the plan panel need nothing of their own.
 */
function activityChunks(
  event: CoreRunEvent['payload'] | undefined,
  taskPlan: ClaudeTaskPlanState,
): StreamChunk[] {
  if (!event || event.truncated) return [];
  const owner = event.subagentId ? { subagentId: event.subagentId } : {};
  if (event.kind === 'thinking') {
    return event.content ? [{ type: 'thinking', content: event.content }] : [];
  }
  if (event.kind === 'tool_use' && event.id && event.name) {
    const input = event.input ?? {};
    return [
      { type: 'tool_use', id: event.id, name: event.name, input, ...owner },
      ...taskPlanChunks(event.subagentId, recordTaskToolUse(taskPlan, event.id, event.name, input)),
    ];
  }
  if (event.kind === 'tool_result' && event.id) {
    return [
      {
        type: 'tool_result',
        id: event.id,
        content: event.content ?? '',
        isError: event.isError === true,
        ...(event.toolUseResult ? { toolUseResult: event.toolUseResult } : {}),
        ...owner,
      },
      ...taskPlanChunks(event.subagentId, recordTaskToolResult(taskPlan, event.id, event.toolUseResult)),
    ];
  }
  return [];
}

/** The plan panel is fed whole-list TodoWrite chunks, and only for the main agent's plan. */
function taskPlanChunks(subagentId: string | undefined, todos: TodoItem[] | null): StreamChunk[] {
  if (subagentId || todos === null) return [];
  return [
    { type: 'tool_use', id: CLAUDE_TASK_PLAN_TOOL_ID, name: TOOL_TODO_WRITE, input: { todos } },
    { type: 'tool_result', id: CLAUDE_TASK_PLAN_TOOL_ID, content: 'Plan updated', isError: false },
  ];
}

/** How full the context is, as the chat's meter reads it. */
function contextUsageInfo(
  providerId: ProviderId,
  model: string | undefined,
  usage: CoreContextUsage | undefined,
  compactAt?: number,
): UsageInfo | undefined {
  if (!usage || !(usage.contextTokens > 0)) return undefined;
  const reported = usage.contextWindow && usage.contextWindow > 0 ? usage.contextWindow : undefined;
  // Claude names its model by alias, which the plugin already knows the window of.
  const known = reported ?? (providerId === 'claude' ? getContextWindowSize(model ?? 'sonnet') : 0);
  if (!(known > 0)) return undefined;
  // The conversation is compacted at the size a person chose, so that is what "full" means.
  const chosen = compactAt !== undefined && compactAt < known;
  const contextWindow = chosen ? compactAt : known;
  return {
    ...(model ? { model } : {}),
    inputTokens: usage.inputTokens ?? usage.contextTokens,
    cacheCreationInputTokens: usage.cacheCreationInputTokens ?? 0,
    cacheReadInputTokens: usage.cacheReadInputTokens ?? 0,
    contextWindow,
    ...(reported || chosen ? { contextWindowIsAuthoritative: true } : {}),
    contextTokens: usage.contextTokens,
    percentage: Math.min(100, Math.max(0, Math.round((usage.contextTokens / contextWindow) * 100))),
  };
}

function toolCapabilities(
  adapter: ExecutionChatRuntimeAdapter | undefined,
): GrimoireToolCapabilities | undefined {
  const callbacks = adapter?.interactionCallbacks() as ExecutionInteractionCallbacks | undefined;
  const threadSpawner = callbacks?.threadSpawner?.();
  const threadCloser = callbacks?.threadCloser?.();
  const threadSender = callbacks?.threadSender?.();
  const humanAsker = callbacks?.humanAsker?.();
  const childInboxReader = callbacks?.childInboxReader?.();
  if (!threadSpawner && !threadCloser && !threadSender && !humanAsker && !childInboxReader) return undefined;
  return {
    ...(threadSpawner ? { threadSpawner } : {}),
    ...(threadCloser ? { threadCloser } : {}),
    ...(threadSender ? { threadSender } : {}),
    ...(humanAsker ? { humanAsker } : {}),
    ...(childInboxReader ? { childInboxReader } : {}),
  };
}

/** Persists the Core session binding; Core keeps the run history, not a native transcript. */
function coreRuntimePorts(
  providerId: ProviderId,
  sessionId: () => string | null,
): ProviderRuntimePorts {
  return {
    providerId,
    history: {
      hydrate: async () => ({ outcome: 'absent' }),
      deleteSession: async () => {},
      resolveSessionId: () => sessionId(),
      isPendingFork: () => false,
      buildSessionPatch: ({ nativeSessionRef }) => ({
        sessionId: nativeSessionRef,
        providerState: { grimoireCore: true },
      }),
    },
  };
}

class CoreRuntimeAdapter extends ExecutionChatRuntimeAdapter {
  constructor(
    context: ExecutionChatRuntimeAdapterContext,
    ports: ExecutionChatRuntimeHostPorts,
    features: ProviderRuntimePorts,
    private readonly releaseTab: () => void,
  ) { super(context, ports, features); }

  override async cleanup(): Promise<void> {
    try { await super.cleanup(); }
    finally { this.releaseTab(); }
  }
}

/** Draws a Core inbox question with the chat's own approval and question prompts. */
class CoreInteractionPresenter implements ExecutionInteractionPresenter {
  private readonly open = new Map<string, AbortController>();

  constructor(
    private readonly backend: CoreExecutionBackend,
    private readonly callbacks: () => Readonly<ExecutionInteractionCallbacks>,
    /** The mode the chat is in now, which an approved plan carries on in. */
    private readonly continuingMode: () => CorePermissionMode,
  ) {}

  async present(request: InteractionRequest) {
    const entry = this.backend.presentation(request.presentationRef);
    if (!entry) return null;
    const { question } = entry;
    const abort = new AbortController();
    this.open.set(request.presentationRef, abort);
    try {
      if (question.kind === 'plan') {
        // Left open when the chat cannot show it: it can still be answered in the Core workspace.
        const decide = this.callbacks().planDecision;
        if (!decide) return null;
        const decision = await decide({ plan: question.question }, abort.signal);
        if (!decision || abort.signal.aborted) return null;
        // The chat has left plan mode by now, and the mode it is in is the one to work in.
        const mode = this.continuingMode();
        const text = decision.type === 'approve'
          ? `approved:${mode === 'plan' ? 'approval_required' : mode}`
          : `feedback:${decision.text}`;
        return { responseId: 'answered', payload: text };
      }
      if (question.kind === 'approval') {
        const approval = this.callbacks().approval;
        // Left open: it can still be answered in the Core workspace.
        if (!approval) return null;
        const decision = await approval('Grimoire Core', {}, question.question, {
          decisionOptions: (question.options ?? []).map(option => ({
            label: option.label,
            value: option.id,
          })),
        });
        return !abort.signal.aborted && typeof decision === 'object'
          && request.responseIds.includes(decision.value)
          ? decision.value
          : null;
      }
      const ask = this.callbacks().question;
      if (!ask) return null;
      const answers = await ask({
        questions: [{
          id: question.externalId,
          question: question.question,
          header: 'Core',
          options: (question.options ?? []).map(option => ({ label: option.label, description: '' })),
          multiSelect: false,
        }],
      }, abort.signal);
      const value = answers ? Object.values(answers)[0] : undefined;
      const text = Array.isArray(value) ? value.join(', ') : value;
      return !abort.signal.aborted && text ? { responseId: 'answered', payload: text } : null;
    } finally {
      this.open.delete(request.presentationRef);
    }
  }

  dismiss(presentationRef: string): void {
    const abort = this.open.get(presentationRef);
    if (!abort) return;
    this.open.delete(presentationRef);
    abort.abort();
    this.callbacks().approvalDismisser?.();
  }

  dismissAll(): void {
    for (const presentationRef of [...this.open.keys()]) this.dismiss(presentationRef);
  }
}

function corePermissionMode(plugin: GrimoirePlugin, providerId: ProviderId): CorePermissionMode {
  const mode = ProviderSettingsCoordinator
    .getProviderSettingsSnapshot(plugin.settings, providerId)
    .permissionMode;
  // Only Claude can plan and then be approved; the others stay read-only while planning.
  if (mode === 'plan') return providerId === 'claude' ? 'plan' : 'read_only';
  // Auto-approve means what it does locally: nothing is confirmed.
  return mode === 'full_access' ? 'full_access' : 'approval_required';
}

/** The turn's text with every context surface the request carried appended. */
function buildPrompt(request: ChatTurnRequest): string {
  let prompt = request.text;
  if (request.excludedFolders?.length) {
    prompt = appendExcludedFoldersContext(prompt, request.excludedFolders);
  }
  if (request.currentNotePath) prompt = appendCurrentNote(prompt, request.currentNotePath);
  if (request.vaultSearchContext) prompt = appendVaultSearchContext(prompt, request.vaultSearchContext);
  if (request.contextFiles?.length) prompt = appendContextFiles(prompt, request.contextFiles);
  if (request.projectWorkspaceContext) {
    prompt = appendProjectWorkspaceContext(prompt, request.projectWorkspaceContext);
  }
  if (request.threadRoleContext) prompt = appendThreadRoleContext(prompt, request.threadRoleContext);
  if (request.editorSelection) prompt = appendEditorContext(prompt, request.editorSelection);
  if (request.browserSelection) prompt = appendBrowserContext(prompt, request.browserSelection);
  if (request.canvasSelection) prompt = appendCanvasContext(prompt, request.canvasSelection);
  return prompt;
}

function withHistory(prompt: string, history?: ChatMessage[]): string {
  // The provider only reads a command or skill at the very start of a prompt; anything put in
  // front of it would turn it into text.
  if (prompt.startsWith('/')) return prompt;
  const earlier = (history ?? [])
    .filter(message => !message.isRebuiltContext && message.content.trim())
    .slice(-HISTORY_WINDOW)
    .map(message => `${message.role === 'assistant' ? 'Assistant' : 'User'}: ${message.content.trim()}`)
    .join('\n\n');
  return earlier ? `${earlier}\n\nUser: ${prompt}` : prompt;
}

/** The turn as a new session needs it, for a session that is resumed and may be gone. */
function replayPromptFor(
  turn: PreparedChatTurn,
  resumedSession: string | null,
  history?: ChatMessage[],
): string | undefined {
  if (turn.isCompact || !resumedSession) return undefined;
  const replay = withHistory(turn.prompt, history);
  // Without earlier messages to put in front, a new session would answer without its past.
  return replay === turn.prompt ? undefined : replay;
}

function opaqueId(prefix: string): string {
  return `${prefix}-${randomUUID().replaceAll('-', '')}`;
}
