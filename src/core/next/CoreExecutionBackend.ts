import type { CoreManagedClient } from '@/app/execution/core/coreManagedThread';
import type { ExecutionBackendDescriptor } from '@/core/execution/ExecutionBackendDescriptor';
import type {
  CancellationReason,
  ExecutionBackend,
  ExecutionRequest,
  ExecutionRun,
  ExecutionSession,
  ExecutionSessionConfig,
  ExecutionSessionSnapshot,
  InteractionPort,
  InteractionResolution,
  RunTerminalKind,
  RunTerminalReason,
  Unsubscribe,
} from '@/core/execution/ExecutionContracts';
import { ExecutionEventQueue } from '@/core/execution/ExecutionEventQueue';
import type { ExecutionEvent, ProviderExecutionEvent } from '@/core/execution/ExecutionEvents';
import type { InteractionId, SessionInstanceId } from '@/core/execution/ExecutionIds';

import {
  type CoreHttpClient,
  CoreHttpError,
  type CoreInboxQuestion,
  type CoreMcpServer,
  type CorePermissionMode,
  type CoreRunProject,
  type CoreStartRunInput,
  CoreTimeoutError,
} from './CoreHttpClient';

/** What one chat turn asks Core to run. Resolved from the opaque request reference. */
export interface CoreTurn {
  readonly prompt: string;
  readonly permissionMode: CorePermissionMode;
  readonly mcpServers?: CoreMcpServer[];
  readonly model?: string;
  readonly reasoning?: string;
  /** Where the provider compacts by itself; left out, it keeps its own default. */
  readonly autoCompactTokens?: number;
  readonly project?: CoreRunProject;
  /** Stored pictures this turn carries, named by their file in the attachment store. */
  readonly images?: { file: string }[];
  /** The prompt is `/compact`: the run ends in a compacted conversation, not an answer. */
  readonly compact?: boolean;
  /**
   * The prompt with the earlier conversation in front of it, for a session the provider no
   * longer has. Left out when there is nothing to put in front.
   */
  readonly replayPrompt?: string;
  /** Core began this run itself: it is watched, never started. */
  readonly observeRunId?: string;
}

/** What a provider says when the session it was asked to resume is gone. */
const SESSION_LOST = /no conversation found|no rollout found|session .*(not found|does not exist)/i;

export type CoreBackendClient = Pick<CoreHttpClient,
  'createThread' | 'describeGrimoireTools' | 'startRun' | 'withdrawRun' | 'getRun' | 'cancelRun' | 'listInboxQuestions' | 'answerInboxQuestion'
  | 'getThreadBackground' | 'stopBackgroundTask'>
  // Only the meters ask for it, so a stand-in client need not answer.
  & Partial<Pick<CoreHttpClient, 'getPlanUsage' | 'getProviderUsage'>>
  // Managed tasks, which a stand-in without them simply does not have.
  & Partial<CoreManagedClient>
  & Partial<Pick<CoreHttpClient, 'getThreadNotices' | 'markNoticeDelivered' | 'cancelTask' | 'getTask'>>;

/** Core runs this plugin instance started and has not seen end. */
export interface CoreRunLedger {
  started(threadId: string, coreRunId: string): void;
  ended(coreRunId: string): void;
}

export interface CoreExecutionBackendOptions {
  /** While the plugin unloads, a cancellation only stops watching the Core run. */
  detaching?(): boolean;
  readonly ledger?: CoreRunLedger;
  /** The provider's own backend descriptor: Core takes its place, never runs beside it. */
  readonly descriptor: ExecutionBackendDescriptor;
  readonly coreProviderId: string;
  /** Read per use, so a restarted Core with a new token is picked up. */
  client(): Promise<CoreBackendClient>;
  resolveTurn(requestRef: string): Promise<CoreTurn> | CoreTurn;
  sessionInstanceIdFactory(): SessionInstanceId;
  interactionIdFactory(): InteractionId;
  delay(milliseconds: number): Promise<void>;
  readonly pollMs?: number;
  /** Told why Core refused to start a run. */
  refused?(code: string | undefined): void;
  /** Told what Core recorded about a run that failed, before its terminal. */
  failed?(threadId: string, message: string): void;
}

export interface CoreInteraction {
  readonly question: CoreInboxQuestion;
}

/** How long to wait before asking again while Core answers a background task. */
const BUSY_RETRY_MS = 1000;
/** How often a start that got no answer is asked again. */
const UNANSWERED_START_RETRIES = 2;

/** One Core thread per conversation, so Core's history reads as the chat does. */
export function coreThreadId(owner: { readonly kind: string; readonly ownerId: string }): string {
  return `chat-${`${owner.kind}-${owner.ownerId}`.replace(/[^A-Za-z0-9_-]/g, '-')}`.slice(0, 128);
}

/**
 * Failed polls, with no whole one between them, after which the run's outcome is reported as
 * unknown. Core being too busy to say in time how the run is doing is not one of them, unless the
 * run is being stopped.
 */
const MAX_POLL_FAILURES = 25;

/**
 * Runs chat turns in Grimoire Core instead of launching a provider in Obsidian.
 *
 * Core owns the run, the provider process and the Human Inbox; this only relays
 * them into the execution kernel. There is deliberately no local fallback: a
 * provider routed here has one writer.
 */
export class CoreExecutionBackend implements ExecutionBackend, InteractionPort {
  readonly descriptor: ExecutionBackendDescriptor;
  private readonly sessions = new Set<CoreSession>();
  private readonly interactions = new Map<string, CoreInteraction>();
  private readonly settledListeners = new Set<(presentationRef: string) => void>();

  constructor(readonly options: CoreExecutionBackendOptions) {
    this.descriptor = options.descriptor;
  }

  /** Whether this instance is still watching the run. */
  watches(coreRunId: string): boolean {
    return [...this.sessions].some(session => session.watches(coreRunId));
  }

  async createSession(config: ExecutionSessionConfig): Promise<ExecutionSession> {
    const session = new CoreSession(this, config, () => this.sessions.delete(session));
    this.sessions.add(session);
    return session;
  }

  async dispose(): Promise<void> {
    // Unloading Obsidian leaves Core's runs going; that is what Core is for.
    for (const session of [...this.sessions]) await session.dispose();
  }

  presentation(presentationRef: string): CoreInteraction | undefined {
    return this.interactions.get(presentationRef);
  }

  onSettled(listener: (presentationRef: string) => void): Unsubscribe {
    this.settledListeners.add(listener);
    return () => this.settledListeners.delete(listener);
  }

  async resolve(resolution: InteractionResolution): Promise<void> {
    const entry = this.interactions.get(resolution.interactionId);
    if (!entry) return;
    const { question } = entry;
    const answer = question.kind === 'approval' ? resolution.responseId : resolution.payload;
    if (typeof answer !== 'string' || !answer) throw new Error('The answer is empty.');
    const client = await this.options.client();
    await client.answerInboxQuestion(question.threadId, question.externalId, {
      operationId: resolution.interactionId,
      expectedRevision: question.revision,
      answer,
    });
    this.settle(resolution.interactionId);
  }

  async cancel(interactionId: InteractionId): Promise<void> {
    this.settle(interactionId);
  }

  open(interactionId: InteractionId, question: CoreInboxQuestion): void {
    this.interactions.set(interactionId, { question });
  }

  settle(interactionId: string): void {
    if (!this.interactions.delete(interactionId)) return;
    for (const listener of this.settledListeners) listener(interactionId);
  }
}

class CoreSession implements ExecutionSession {
  readonly sessionInstanceId: SessionInstanceId;
  nativeSessionRef: string | undefined;
  private readonly listeners = new Set<(event: ProviderExecutionEvent) => void>();
  private readonly runs = new Set<CoreRun>();
  private disposed = false;
  private deliveries = 0;

  constructor(
    readonly backend: CoreExecutionBackend,
    readonly config: ExecutionSessionConfig,
    private readonly onDispose: () => void,
  ) {
    this.sessionInstanceId = backend.options.sessionInstanceIdFactory();
    this.nativeSessionRef = config.nativeSessionRef;
  }

  get executionSessionId() {
    return this.config.executionSessionId;
  }

  get threadId(): string {
    return coreThreadId(this.config.owner);
  }

  watches(coreRunId: string): boolean {
    return [...this.runs].some(run => run.watches(coreRunId));
  }

  createRun(request: ExecutionRequest): ExecutionRun {
    if (this.disposed) throw new Error('Core session is disposed.');
    const run = new CoreRun(this, request, () => this.runs.delete(run));
    this.runs.add(run);
    void run.drive();
    return run;
  }

  delivery(run: CoreRun, event: ExecutionEvent): ProviderExecutionEvent {
    const delivery: ProviderExecutionEvent = {
      backendId: this.backend.descriptor.backendId,
      backendGeneration: this.config.backendGeneration,
      executionSessionId: this.executionSessionId,
      sessionInstanceId: this.sessionInstanceId,
      deliveryId: `core-${run.runId}-${++this.deliveries}`,
      occurredAt: Date.now(),
      scope: { kind: 'run', runId: run.runId },
      event,
    };
    for (const listener of this.listeners) listener(delivery);
    return delivery;
  }

  getSnapshot(): ExecutionSessionSnapshot {
    return {
      executionSessionId: this.executionSessionId,
      sessionInstanceId: this.sessionInstanceId,
      ...(this.nativeSessionRef ? { nativeSessionRef: this.nativeSessionRef } : {}),
    };
  }

  subscribe(listener: (event: ProviderExecutionEvent) => void): Unsubscribe {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  async dispose(): Promise<void> {
    if (this.disposed) return;
    this.disposed = true;
    for (const run of this.runs) run.detach();
    this.onDispose();
  }
}

class CoreRun implements ExecutionRun {
  private readonly queue = new ExecutionEventQueue<ProviderExecutionEvent>();
  readonly events: AsyncIterable<ProviderExecutionEvent> = this.queue;
  private coreRunId: string | null = null;
  private cancelRequested = false;
  private cancelCode: CancellationReason['code'] = 'user';
  private finished = false;
  /** Starts of this run that got no answer. */
  private unanswered = 0;
  private compacting = false;
  private reportedContext = -1;
  /** How to start the turn again in a new session, while the one it resumed may yet prove gone. */
  private replay: { input: CoreStartRunInput; prompt: string } | undefined;
  /** The last event of the run's activity this watcher has passed on. */
  private lastEventSeq = 0;
  private readonly opened = new Map<string, InteractionId>();

  constructor(
    private readonly session: CoreSession,
    private readonly request: ExecutionRequest,
    private readonly onFinish: () => void,
  ) {}

  get runId() {
    return this.request.runId;
  }

  private get options() {
    return this.session.backend.options;
  }

  private emit(event: ExecutionEvent): void {
    if (!this.finished) this.queue.push(this.session.delivery(this, event));
  }

  private finish(kind: RunTerminalKind, reason: RunTerminalReason, sideEffectFree = false): void {
    if (this.finished) return;
    for (const interactionId of this.opened.values()) this.session.backend.settle(interactionId);
    this.emit({ kind: 'terminal', terminal: kind, reason, sideEffectFree });
    // Core may still be at work on a run whose end is unknown.
    if (this.coreRunId && kind !== 'indeterminate') this.options.ledger?.ended(this.coreRunId);
    this.finished = true;
    this.queue.close();
    this.onFinish();
  }

  watches(coreRunId: string): boolean {
    return this.coreRunId === coreRunId;
  }

  /** Stops watching without touching the Core run. */
  detach(): void {
    if (this.finished) return;
    this.finished = true;
    this.queue.close();
    this.onFinish();
  }

  async cancel(reason?: CancellationReason): Promise<void> {
    if (this.finished || this.cancelRequested) return;
    // Reloading the plugin or quitting Obsidian must not stop the agent.
    if (this.options.detaching?.()) {
      this.detach();
      return;
    }
    this.cancelRequested = true;
    this.cancelCode = reason?.code ?? 'user';
    if (!this.coreRunId) return;
    const client = await this.options.client();
    try {
      await client.cancelRun(this.coreRunId, (reason?.code ?? 'user') === 'user');
    } catch (error) {
      // A run that already ended refuses cancellation; the next poll reports how.
      if (!(error instanceof CoreHttpError && error.status === 409)) throw error;
    }
  }

  async drive(): Promise<void> {
    let client: CoreBackendClient;
    let coreRunId: string;
    try {
      client = await this.options.client();
      const turn = await this.options.resolveTurn(this.request.requestRef);
      this.compacting = turn.compact === true;
      if (turn.observeRunId) {
        await this.follow(client, turn.observeRunId);
        return;
      }
      const threadId = this.session.threadId;
      // Fails when the thread exists already; a thread that is really missing fails the start.
      await client.createThread({ threadId }).catch(() => undefined);
      if (this.cancelRequested) {
        this.finish('cancelled', 'cancellation-confirmed', true);
        return;
      }
      const input = {
        operationId: this.request.runId.replace(/[^A-Za-z0-9_-]/g, '-'),
        providerId: this.options.coreProviderId,
        permissionMode: turn.permissionMode,
        resumeSessionId: this.session.nativeSessionRef,
        prompt: turn.prompt,
        mcpServers: turn.mcpServers,
        model: turn.model,
        ...(turn.reasoning ? { reasoning: turn.reasoning } : {}),
        ...(turn.autoCompactTokens ? { autoCompactTokens: turn.autoCompactTokens } : {}),
        ...(turn.project ? { project: turn.project } : {}),
        ...(turn.images?.length ? { images: turn.images } : {}),
      };
      if (turn.replayPrompt && input.resumeSessionId) {
        this.replay = { input, prompt: turn.replayPrompt };
      }
      // Unloaded while the turn was being prepared: it is not sent.
      if (this.leftBehind()) return;
      for (;;) {
        try {
          coreRunId = (await client.startRun(threadId, input)).run.id;
          // An answer that comes after the unload is not this instance's to follow.
          if (this.leftBehind()) return;
          break;
        } catch (error) {
          let refused = false;
          if (!(error instanceof CoreHttpError)) {
            // Core may have recorded the run before the answer was lost. The same operation id
            // returns that run instead of starting a second one.
            this.unanswered++;
            if (this.unanswered <= UNANSWERED_START_RETRIES) await this.options.delay(BUSY_RETRY_MS);
          } else if (error.code === 'session_busy') {
            // Turns are taken one at a time: a background answer finishes first.
            await this.options.delay(BUSY_RETRY_MS);
          } else {
            refused = true;
          }
          if (this.leftBehind()) return;
          // A stop comes before a refusal: an earlier, unanswered start may have made a run.
          if (this.cancelRequested) {
            await this.abandonStart(client, threadId, input.operationId);
            return;
          }
          if (refused || this.unanswered > UNANSWERED_START_RETRIES) throw error;
        }
      }
    } catch (error) {
      // With a start unanswered, not even a later refusal shows that nothing ran.
      if (this.unanswered) {
        this.emit({ kind: 'provider-content', payload: { type: 'start-unanswered' } });
        this.finish('indeterminate', 'dispatch-unknown');
        return;
      }
      // A refusal means nothing ran. A lost connection may have started the run.
      if (error instanceof CoreHttpError) this.options.refused?.(error.code);
      if (error instanceof CoreHttpError && error.status >= 400 && error.status < 500) {
        this.finish('invalidated', 'pre-dispatch-rejected', true);
      } else if (error instanceof CoreHttpError) {
        this.finish('indeterminate', 'dispatch-unknown');
      } else {
        this.finish('failed', 'spawn-failed');
      }
      return;
    }
    await this.follow(client, coreRunId);
  }

  /** Whether this instance has let go of the run, or is being unloaded and lets go of it now. */
  private leftBehind(): boolean {
    if (!this.finished && this.options.detaching?.()) this.detach();
    return this.finished;
  }

  /** Ends a run stopped before Core named it. */
  private async abandonStart(client: CoreBackendClient, threadId: string, operationId: string): Promise<void> {
    if (!this.unanswered) {
      // Every start was refused, so nothing ran.
      this.finish('cancelled', 'cancellation-confirmed', true);
      return;
    }
    try {
      const { runId, ended } = await client.withdrawRun(threadId, operationId, this.cancelCode === 'user');
      if (this.leftBehind()) return;
      if (runId && ended) {
        // It was over before the stop: what it came to is shown, as after any late stop.
        this.cancelRequested = false;
        await this.follow(client, runId);
        return;
      }
      this.finish('cancelled', 'cancellation-confirmed', runId === null);
    } catch {
      if (this.leftBehind()) return;
      this.emit({ kind: 'provider-content', payload: { type: 'start-unanswered' } });
      this.finish('indeterminate', 'cancellation-unknown');
    }
  }

  private async follow(client: CoreBackendClient, coreRunId: string): Promise<void> {
    this.coreRunId = coreRunId;
    this.options.ledger?.started(this.session.threadId, coreRunId);
    this.emit({ kind: 'run-started' });
    if (this.cancelRequested) {
      this.cancelRequested = false;
      await this.cancel({ code: this.cancelCode }).catch(() => undefined);
    }
    await this.watch(client, coreRunId);
  }

  private async watch(client: CoreBackendClient, coreRunId: string): Promise<void> {
    let written = 0;
    let failures = 0;
    while (!this.finished) {
      let answered = false;
      try {
        const state = await client.getRun(coreRunId, this.lastEventSeq);
        answered = true;
        const sessionId = state.run.sessionId;
        if (sessionId && sessionId !== this.session.nativeSessionRef) {
          this.session.nativeSessionRef = sessionId;
          this.emit({ kind: 'provider-content', payload: { type: 'core-session', sessionId } });
        }
        const usage = state.run.contextUsage;
        if (usage && usage.contextTokens !== this.reportedContext) {
          this.reportedContext = usage.contextTokens;
          this.emit({ kind: 'provider-content', payload: { type: 'context-usage', usage } });
        }
        const output = state.run.outputText ?? '';
        // Tool calls and thinking go where they happened among the words.
        for (const event of state.run.events ?? []) {
          if (event.seq <= this.lastEventSeq) continue;
          this.lastEventSeq = event.seq;
          const at = Math.min(Math.max(event.outputAt, written), output.length);
          if (at > written) {
            this.emit({ kind: 'output-delta', channel: 'assistant', text: output.slice(written, at) });
            written = at;
          }
          this.emit({ kind: 'provider-content', payload: { type: 'activity', event: event.payload } });
        }
        if (output.length > written) {
          this.emit({ kind: 'output-delta', channel: 'assistant', text: output.slice(written) });
          written = output.length;
        }
        if (state.status === 'completed') {
          if (this.compacting) {
            // The size left after compaction is not reported, so the next turn must be
            // allowed to report even a size equal to the one before it.
            this.reportedContext = -1;
            this.emit({ kind: 'provider-content', payload: { type: 'context-compacted' } });
          }
          this.emit({
            kind: 'result',
            result: { resultId: `core-result-${coreRunId}`.slice(0, 128), storage: 'projection' },
          });
          this.finish('succeeded', 'completed');
        } else if (state.status === 'failed') {
          const message = state.run.errorMessage?.trim();
          // Nothing was said or done yet, so the turn can begin again without losing anything.
          if (message && SESSION_LOST.test(message) && written === 0 && this.lastEventSeq === 0) {
            const replayed = await this.replayInNewSession(client);
            if (replayed) {
              await this.watch(client, replayed);
              return;
            }
          }
          if (message) this.options.failed?.(this.session.threadId, message);
          this.finish('failed', 'provider-failure');
        } else if (state.status === 'cancelled') {
          this.emit({ kind: 'cancellation-acknowledged' });
          this.finish('cancelled', 'cancellation-confirmed');
        } else {
          await this.relayQuestions(client, coreRunId);
        }
        // Only a whole pass counts: a run whose questions never arrive is not being watched.
        failures = 0;
      } catch (error) {
        // A busy Core is still at work on the run, and giving up here would call it blocked. A
        // person who asked for a stop is not left waiting for a Core that never answers.
        const busy = !answered && error instanceof CoreTimeoutError && !this.cancelRequested;
        if (!busy && ++failures >= MAX_POLL_FAILURES) this.finish('indeterminate', 'effects-unknown');
      }
      if (!this.finished) await this.options.delay(this.options.pollMs ?? 150);
    }
  }

  /** Starts the turn again without the session the provider lost; its id, or nothing if refused. */
  private async replayInNewSession(client: CoreBackendClient): Promise<string | undefined> {
    const replay = this.replay;
    this.replay = undefined;
    if (!replay || this.cancelRequested) return undefined;
    try {
      const { resumeSessionId: _lost, ...input } = replay.input;
      const run = await client.startRun(this.session.threadId, {
        ...input,
        operationId: `${replay.input.operationId}-replay`,
        prompt: replay.prompt,
      });
      if (this.leftBehind()) return undefined;
      this.session.nativeSessionRef = undefined;
      this.coreRunId = run.run.id;
      this.lastEventSeq = 0;
      this.reportedContext = -1;
      this.options.ledger?.started(this.session.threadId, run.run.id);
      this.emit({ kind: 'provider-content', payload: { type: 'session-replayed' } });
      return run.run.id;
    } catch {
      // The first failure is the one to report.
      return undefined;
    }
  }

  private async relayQuestions(client: CoreBackendClient, coreRunId: string): Promise<void> {
    const questions = await client.listInboxQuestions(this.session.threadId);
    for (const question of questions) {
      if (question.runId !== coreRunId) continue;
      const known = this.opened.get(question.externalId);
      if (!known && question.status === 'open') {
        const interactionId = this.options.interactionIdFactory();
        this.opened.set(question.externalId, interactionId);
        this.session.backend.open(interactionId, question);
        this.emit({
          kind: 'interaction-opened',
          interaction: {
            interactionId,
            runId: this.runId,
            kind: question.kind === 'approval' ? 'approval' : question.kind === 'plan' ? 'plan-decision' : 'question',
            presentationRef: interactionId,
            responseIds: question.kind === 'approval'
              ? (question.options ?? []).map(option => option.id)
              : ['answered'],
          },
        });
      } else if (known && question.status !== 'open' && this.session.backend.presentation(known)) {
        // Answered somewhere else: record it and take the prompt down.
        if (question.status === 'answered') {
          this.emit({
            kind: 'interaction-resolved',
            interactionId: known,
            responseId: question.kind === 'approval' ? (question.answer ?? '') : 'answered',
          });
        }
        this.session.backend.settle(known);
      }
    }
  }
}
