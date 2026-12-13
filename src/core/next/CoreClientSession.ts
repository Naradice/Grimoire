import type { CoreStreamScheduler } from './CoreEventStreamClient';
import { CoreEventStreamClient } from './CoreEventStreamClient';
import type {
  CoreDurableEvent,
  CoreHealthResponse,
  CoreHttpClientOptions,
  CorePermissionMode,
  CoreRunState,
  CoreRunStatus,
  CoreSnapshot,
  CoreThread,
  CoreThreadRun,
} from './CoreHttpClient';
import { CoreHttpClient, CoreHttpError } from './CoreHttpClient';

export type CoreConnectionState =
  | 'disconnected'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'resyncing'
  | 'error';

export interface CoreClientSessionState {
  readonly connectionState: CoreConnectionState;
  readonly watermark: number;
  readonly minRetainedSeq: number;
  readonly threads: Readonly<Record<string, CoreThread>>;
  readonly runs: Readonly<Record<string, CoreRunState>>;
  readonly outputByRunId: Readonly<Record<string, string>>;
  readonly resyncCount: number;
  readonly lastError: string | null;
}

export type CoreClientSessionListener = (state: CoreClientSessionState) => void;

export interface CoreSessionStartRunInput {
  threadId?: string;
  createThreadIfMissing?: boolean;
  operationId?: string;
  providerId: string;
  prompt: string;
  resumeSessionId?: string;
  permissionMode?: CorePermissionMode;
}

export interface CoreClientSessionOptions extends CoreHttpClientOptions {
  autoReconnect?: boolean;
  reconnectDelayMs?: number;
  maxResyncAttempts?: number;
  scheduler?: CoreStreamScheduler;
}

const VALID_RUN_STATUSES: ReadonlySet<string> = new Set<CoreRunStatus>([
  'queued',
  'starting',
  'running',
  'waiting_child',
  'waiting_human',
  'finalizing',
  'completed',
  'cancelled',
  'failed',
]);

function isCoreRunStatus(value: unknown): value is CoreRunStatus {
  return typeof value === 'string' && VALID_RUN_STATUSES.has(value);
}

let fallbackOpCounter = 0;

function generateOperationId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `op-${crypto.randomUUID()}`;
  }
  fallbackOpCounter += 1;
  return `op-${Date.now().toString(36)}-${fallbackOpCounter.toString(36)}`;
}

function createInitialState(): CoreClientSessionState {
  return {
    connectionState: 'disconnected',
    watermark: 0,
    minRetainedSeq: 0,
    threads: {},
    runs: {},
    outputByRunId: {},
    resyncCount: 0,
    lastError: null,
  };
}

export class CoreClientSession {
  readonly http: CoreHttpClient;
  readonly stream: CoreEventStreamClient;

  private state: CoreClientSessionState = createInitialState();
  private readonly listeners = new Set<CoreClientSessionListener>();

  constructor(options: CoreClientSessionOptions) {
    this.http = new CoreHttpClient({
      baseUrl: options.baseUrl,
      token: options.token,
      fetchImpl: options.fetchImpl,
      timeoutMs: options.timeoutMs,
    });
    this.stream = new CoreEventStreamClient(
      this.http,
      {
        onEvent: (event) => this.applyEvent(event),
        onResync: (snapshot) => this.handleResync(snapshot),
        onConnected: () => {
          this.updateState({
            connectionState: 'connected',
            lastError: null,
          });
        },
        onDisconnect: () => {
          if (this.state.connectionState !== 'disconnected') {
            this.updateState({
              connectionState: options.autoReconnect ? 'reconnecting' : 'disconnected',
            });
          }
        },
        onError: (error) => {
          this.updateState({
            connectionState: 'error',
            lastError: this.http.sanitizeMessage(error.message),
          });
        },
      },
      {
        autoReconnect: options.autoReconnect ?? false,
        reconnectDelayMs: options.reconnectDelayMs,
        maxResyncAttempts: options.maxResyncAttempts,
        scheduler: options.scheduler,
      },
    );
  }

  getState(): CoreClientSessionState {
    return this.state;
  }

  subscribe(listener: CoreClientSessionListener): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  async connect(): Promise<CoreClientSessionState> {
    this.updateState({
      connectionState: 'connecting',
      lastError: null,
    });
    try {
      const ready = await this.http.healthReady();
      if (ready.status !== 'ready') {
        throw new Error(`Core is not ready (status: ${ready.status}).`);
      }
      const snapshot = await this.http.getSnapshot();
      this.applySnapshot(snapshot, false);
      await this.stream.start(this.state.watermark);
      return this.state;
    } catch (error) {
      const message = error instanceof Error
        ? this.http.sanitizeMessage(error.message)
        : 'Core connect failed.';
      this.updateState({
        connectionState: 'error',
        lastError: message,
      });
      throw error;
    }
  }

  disconnect(): void {
    this.stream.stop();
    this.updateState({
      connectionState: 'disconnected',
    });
  }

  async reconnect(): Promise<CoreClientSessionState> {
    this.updateState({
      connectionState: 'reconnecting',
      lastError: null,
    });
    try {
      const ready = await this.http.healthReady();
      if (ready.status !== 'ready') {
        throw new Error(`Core is not ready (status: ${ready.status}).`);
      }
      await this.stream.start(this.state.watermark);
      return this.state;
    } catch (error) {
      const message = error instanceof Error
        ? this.http.sanitizeMessage(error.message)
        : 'Core reconnect failed.';
      this.updateState({
        connectionState: 'error',
        lastError: message,
      });
      throw error;
    }
  }

  async createThread(threadId?: string): Promise<CoreThread> {
    const thread = await this.http.createThread(threadId !== undefined ? { threadId } : undefined);
    this.upsertThread(thread);
    return thread;
  }

  async startRun(input: CoreSessionStartRunInput): Promise<CoreThreadRun> {
    let threadId = input.threadId;
    if (!threadId) {
      const created = await this.createThread();
      threadId = created.id;
    } else if (input.createThreadIfMissing && !this.state.threads[threadId]) {
      try {
        await this.createThread(threadId);
      } catch (error) {
        if (!(error instanceof CoreHttpError) || error.status !== 409) {
          throw error;
        }
      }
    }

    const operationId = input.operationId ?? generateOperationId();
    const threadRun = await this.http.startRun(threadId, {
      operationId,
      providerId: input.providerId,
      prompt: input.prompt,
      resumeSessionId: input.resumeSessionId,
      permissionMode: input.permissionMode,
    });
    this.projectThreadRun(threadRun);
    return threadRun;
  }

  async getRun(runId: string): Promise<CoreThreadRun> {
    const threadRun = await this.http.getRun(runId);
    this.projectThreadRun(threadRun);
    return threadRun;
  }

  async cancelRun(runId: string): Promise<CoreRunState> {
    const runState = await this.http.cancelRun(runId);
    this.projectRunState(runState);
    return runState;
  }

  async shutdown(): Promise<CoreHealthResponse> {
    this.stream.stop();
    const response = await this.http.shutdown();
    this.updateState({
      connectionState: 'disconnected',
    });
    return response;
  }

  private handleResync(snapshot: CoreSnapshot): void {
    this.updateState({
      connectionState: 'resyncing',
    });
    this.applySnapshot(snapshot, true);
  }

  private applySnapshot(snapshot: CoreSnapshot, isResync: boolean): void {
    const threads: Record<string, CoreThread> = {};
    for (const thread of snapshot.threads) {
      threads[thread.id] = { ...thread };
    }

    const runs: Record<string, CoreRunState> = {};
    const outputByRunId: Record<string, string> = {};
    for (const run of snapshot.runs) {
      runs[run.id] = { ...run };
      outputByRunId[run.id] = run.outputText ?? '';
    }

    this.updateState({
      threads,
      runs,
      outputByRunId,
      watermark: snapshot.watermark,
      minRetainedSeq: snapshot.minRetainedSeq,
      resyncCount: isResync ? this.state.resyncCount + 1 : this.state.resyncCount,
    });
  }

  private applyEvent(event: CoreDurableEvent): void {
    if (event.seq <= this.state.watermark) {
      return;
    }

    const nextThreads = this.state.threads[event.threadId]
      ? this.state.threads
      : { ...this.state.threads, [event.threadId]: { id: event.threadId } };

    let nextRuns = this.state.runs;
    let nextOutputByRunId = this.state.outputByRunId;

    const existingRun = this.state.runs[event.runId];
    const payload = event.payload;

    if (event.eventType === 'run_created' || event.eventType === 'thread_run_created') {
      const status = isCoreRunStatus(payload.status) ? payload.status : (existingRun?.status ?? 'queued');
      const updatedRun: CoreRunState = {
        id: event.runId,
        threadId: event.threadId,
        status,
        providerId: typeof payload.providerId === 'string' ? payload.providerId : existingRun?.providerId,
        sessionId: existingRun?.sessionId,
        permissionMode: typeof payload.permissionMode === 'string'
          ? payload.permissionMode
          : existingRun?.permissionMode,
        errorMessage: existingRun?.errorMessage,
        outputText: existingRun?.outputText,
      };
      nextRuns = { ...this.state.runs, [event.runId]: updatedRun };
      if (this.state.outputByRunId[event.runId] === undefined) {
        nextOutputByRunId = { ...this.state.outputByRunId, [event.runId]: '' };
      }
    } else if (event.eventType === 'run_session_bound') {
      const sessionId = typeof payload.sessionId === 'string' ? payload.sessionId : existingRun?.sessionId;
      const updatedRun: CoreRunState = {
        id: event.runId,
        threadId: event.threadId,
        status: existingRun?.status ?? 'running',
        providerId: typeof payload.providerId === 'string' ? payload.providerId : existingRun?.providerId,
        sessionId,
        permissionMode: existingRun?.permissionMode,
        errorMessage: existingRun?.errorMessage,
        outputText: existingRun?.outputText,
      };
      nextRuns = { ...this.state.runs, [event.runId]: updatedRun };
    } else if (event.eventType === 'run_output_delta') {
      const delta = typeof payload.delta === 'string' ? payload.delta : '';
      const combined = `${this.state.outputByRunId[event.runId] ?? ''}${delta}`;
      nextOutputByRunId = { ...this.state.outputByRunId, [event.runId]: combined };
      const updatedRun: CoreRunState = {
        id: event.runId,
        threadId: event.threadId,
        status: existingRun?.status ?? 'running',
        providerId: existingRun?.providerId,
        sessionId: existingRun?.sessionId,
        permissionMode: existingRun?.permissionMode,
        errorMessage: existingRun?.errorMessage,
        outputText: combined,
      };
      nextRuns = { ...this.state.runs, [event.runId]: updatedRun };
    } else if (event.eventType === 'run_status_changed') {
      const status = isCoreRunStatus(payload.status) ? payload.status : (existingRun?.status ?? 'running');
      const outputFromEvent = typeof payload.output === 'string' ? payload.output : undefined;
      const nextOutput = outputFromEvent ?? this.state.outputByRunId[event.runId] ?? existingRun?.outputText;
      if (outputFromEvent !== undefined) {
        nextOutputByRunId = { ...this.state.outputByRunId, [event.runId]: outputFromEvent };
      }
      const updatedRun: CoreRunState = {
        id: event.runId,
        threadId: event.threadId,
        status,
        providerId: typeof payload.providerId === 'string' ? payload.providerId : existingRun?.providerId,
        sessionId: typeof payload.sessionId === 'string' ? payload.sessionId : existingRun?.sessionId,
        permissionMode: existingRun?.permissionMode,
        errorMessage: typeof payload.error === 'string' ? payload.error : existingRun?.errorMessage,
        outputText: nextOutput,
      };
      nextRuns = { ...this.state.runs, [event.runId]: updatedRun };
    }

    this.updateState({
      threads: nextThreads,
      runs: nextRuns,
      outputByRunId: nextOutputByRunId,
      watermark: event.seq,
    });
  }

  private upsertThread(thread: CoreThread): void {
    this.updateState({
      threads: {
        ...this.state.threads,
        [thread.id]: { ...thread },
      },
    });
  }

  private projectThreadRun(threadRun: CoreThreadRun): void {
    const existingRun = this.state.runs[threadRun.run.id];
    const existingOutput = this.state.outputByRunId[threadRun.run.id];
    const resolvedOutput = existingOutput !== undefined && existingOutput.length > (threadRun.run.outputText?.length ?? 0)
      ? existingOutput
      : (threadRun.run.outputText ?? existingOutput ?? '');

    const runState: CoreRunState = {
      ...existingRun,
      ...threadRun.run,
      status: threadRun.status ?? existingRun?.status ?? 'queued',
      outputText: resolvedOutput.length > 0 ? resolvedOutput : threadRun.run.outputText,
    };

    this.updateState({
      threads: {
        ...this.state.threads,
        [threadRun.thread.id]: { ...threadRun.thread },
      },
      runs: {
        ...this.state.runs,
        [runState.id]: runState,
      },
      outputByRunId: {
        ...this.state.outputByRunId,
        [runState.id]: resolvedOutput,
      },
    });
  }

  private projectRunState(runState: CoreRunState): void {
    const existingOutput = this.state.outputByRunId[runState.id];
    const resolvedOutput = runState.outputText ?? existingOutput ?? '';

    this.updateState({
      threads: this.state.threads[runState.threadId]
        ? this.state.threads
        : { ...this.state.threads, [runState.threadId]: { id: runState.threadId } },
      runs: {
        ...this.state.runs,
        [runState.id]: { ...runState },
      },
      outputByRunId: {
        ...this.state.outputByRunId,
        [runState.id]: resolvedOutput,
      },
    });
  }

  private updateState(patch: Partial<CoreClientSessionState>): void {
    this.state = {
      ...this.state,
      ...patch,
    };
    for (const listener of this.listeners) {
      listener(this.state);
    }
  }
}
