import type { CoreStreamScheduler } from './CoreEventStreamClient';
import { CoreEventStreamClient } from './CoreEventStreamClient';
import type {
  CoreAddProjectAuthorizationInput,
  CoreAgent,
  CoreAnswerInboxInput,
  CoreAskInboxInput,
  CoreCreateAgentInput,
  CoreCreateProfileInput,
  CoreCreateProjectInput,
  CoreCreateRoleInput,
  CoreCreateThreadInput,
  CoreDeliveryIntent,
  CoreDurableEvent,
  CoreHealthResponse,
  CoreHttpClientOptions,
  CoreInboxQuestion,
  CoreKnowledgeNote,
  CoreMigrationImportInput,
  CoreMigrationImportSummary,
  CorePermissionMode,
  CoreProfile,
  CoreProject,
  CoreProjectAuthorization,
  CoreProviderDescriptor,
  CoreRole,
  CoreRunSnapshot,
  CoreRunState,
  CoreRunStatus,
  CoreService,
  CoreServiceStop,
  CoreSessionLease,
  CoreSnapshot,
  CoreSpawnChildOptions,
  CoreThread,
  CoreThreadRun,
  CoreUpdateAgentInput,
  CoreUpdateProfileInput,
  CoreUpdateProjectInput,
  CoreUpdateRoleInput,
  CoreWriteKnowledgeNoteInput,
  IsolationBoundary,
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
  readonly inbox: Readonly<Record<string, CoreInboxQuestion>>;
  readonly deliveries: Readonly<Record<number, CoreDeliveryIntent>>;
  readonly resyncCount: number;
  readonly lastError: string | null;
}

export type CoreClientSessionListener = (state: CoreClientSessionState) => void;

export interface CoreSessionStartRunInput {
  threadId?: string;
  createThreadIfMissing?: boolean;
  operationId?: string;
  providerId?: string;
  roleId?: string;
  profileId?: string;
  projectId?: string;
  agentId?: string;
  memoryRefs?: string[];
  spawnSource?: string;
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
    inbox: {},
    deliveries: {},
    resyncCount: 0,
    lastError: null,
  };
}

export class CoreClientSession {
  readonly http: CoreHttpClient;
  readonly stream: CoreEventStreamClient;

  private state: CoreClientSessionState = createInitialState();
  private streamedOutputByRunId: Record<string, string> = {};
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

  async createThread(input?: string | CoreCreateThreadInput): Promise<CoreThread> {
    const request = typeof input === 'string' ? { threadId: input } : input;
    const thread = await this.http.createThread(request);
    this.upsertThread(thread);
    return thread;
  }

  async startRun(input: CoreSessionStartRunInput): Promise<CoreThreadRun> {
    let threadId = input.threadId;
    if (!threadId) {
      const created = await this.createThread(
        input.projectId !== undefined || input.agentId !== undefined
          ? { projectId: input.projectId, agentId: input.agentId }
          : undefined,
      );
      threadId = created.id;
    } else if (input.createThreadIfMissing && !this.state.threads[threadId]) {
      try {
        await this.createThread({
          threadId,
          projectId: input.projectId,
          agentId: input.agentId,
        });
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
      roleId: input.roleId,
      profileId: input.profileId,
      projectId: input.projectId,
      agentId: input.agentId,
      memoryRefs: input.memoryRefs,
      spawnSource: input.spawnSource,
      prompt: input.prompt,
      resumeSessionId: input.resumeSessionId,
      permissionMode: input.permissionMode,
    });
    this.projectThreadRun(threadRun, true);
    return threadRun;
  }

  async getRun(runId: string, afterSeq?: number): Promise<CoreThreadRun> {
    const threadRun = await this.http.getRun(runId, afterSeq);
    this.projectThreadRun(threadRun);
    return threadRun;
  }

  async getRunSnapshot(runId: string): Promise<CoreRunSnapshot> {
    return this.http.getRunSnapshot(runId);
  }

  async cancelRun(runId: string, byPerson = false): Promise<CoreRunState> {
    const runState = await this.http.cancelRun(runId, byPerson);
    this.projectRunState(runState);
    return runState;
  }

  async createProfile(input: CoreCreateProfileInput): Promise<CoreProfile> {
    return this.http.createProfile(input);
  }

  async listServices(projectId: string): Promise<CoreService[]> {
    return (await this.http.listServices(projectId)).services;
  }

  async stopService(projectId: string, name: string): Promise<CoreServiceStop> {
    return this.http.stopService(projectId, name);
  }

  async listProfiles(): Promise<CoreProfile[]> {
    return this.http.listProfiles();
  }

  async getProfile(profileId: string): Promise<CoreProfile> {
    return this.http.getProfile(profileId);
  }

  async updateProfile(profileId: string, input: CoreUpdateProfileInput): Promise<CoreProfile> {
    return this.http.updateProfile(profileId, input);
  }

  async deprecateProfile(profileId: string): Promise<CoreProfile> {
    return this.http.deprecateProfile(profileId);
  }

  async createRole(input: CoreCreateRoleInput): Promise<CoreRole> {
    return this.http.createRole(input);
  }

  async listRoles(): Promise<CoreRole[]> {
    return this.http.listRoles();
  }

  async getRole(roleId: string): Promise<CoreRole> {
    return this.http.getRole(roleId);
  }

  async updateRole(roleId: string, input: CoreUpdateRoleInput): Promise<CoreRole> {
    return this.http.updateRole(roleId, input);
  }

  async createProject(input: CoreCreateProjectInput): Promise<CoreProject> {
    return this.http.createProject(input);
  }

  async listProjects(): Promise<CoreProject[]> {
    return this.http.listProjects();
  }

  async getProject(projectId: string): Promise<CoreProject> {
    return this.http.getProject(projectId);
  }

  async updateProject(projectId: string, input: CoreUpdateProjectInput): Promise<CoreProject> {
    return this.http.updateProject(projectId, input);
  }

  async getProjectIsolation(projectId: string): Promise<IsolationBoundary> {
    return this.http.getProjectIsolation(projectId);
  }

  async listProjectAuthorizations(projectId: string): Promise<CoreProjectAuthorization[]> {
    return this.http.listProjectAuthorizations(projectId);
  }

  async addProjectAuthorization(
    projectId: string,
    input: CoreAddProjectAuthorizationInput,
  ): Promise<CoreProjectAuthorization> {
    return this.http.addProjectAuthorization(projectId, input);
  }

  async createAgent(input: CoreCreateAgentInput): Promise<CoreAgent> {
    return this.http.createAgent(input);
  }

  async listAgents(projectId?: string): Promise<CoreAgent[]> {
    return this.http.listAgents(projectId);
  }

  async getAgent(agentId: string): Promise<CoreAgent> {
    return this.http.getAgent(agentId);
  }

  async updateAgent(agentId: string, input: CoreUpdateAgentInput): Promise<CoreAgent> {
    return this.http.updateAgent(agentId, input);
  }

  async listSessionLeases(): Promise<CoreSessionLease[]> {
    return this.http.listSessionLeases();
  }

  async getSnapshot(projectId?: string): Promise<CoreSnapshot> {
    return this.http.getSnapshot(projectId);
  }

  async listProviders(): Promise<CoreProviderDescriptor[]> {
    return this.http.listProviders();
  }

  async spawnChild(
    parentThreadId: string,
    operationId?: string,
    options?: CoreSpawnChildOptions,
  ): Promise<CoreThreadRun> {
    const child = await this.http.spawnChild(
      parentThreadId,
      operationId ?? generateOperationId(),
      options,
    );
    this.projectThreadRun(child);
    return child;
  }

  async advanceChild(parentThreadId: string, runId: string): Promise<CoreRunState> {
    const runState = await this.http.advanceChild(parentThreadId, runId);
    this.projectRunState(runState);
    return runState;
  }

  async completeChild(
    parentThreadId: string,
    runId: string,
    operationId?: string,
  ): Promise<CoreRunState> {
    const runState = await this.http.completeChild(
      parentThreadId,
      runId,
      operationId ?? generateOperationId(),
    );
    this.projectRunState(runState);
    return runState;
  }

  async listDeliveries(threadId: string): Promise<CoreDeliveryIntent[]> {
    const list = await this.http.listDeliveries(threadId);
    const nextDeliveries = { ...this.state.deliveries };
    for (const item of list) {
      nextDeliveries[item.id] = { ...item };
    }
    this.updateState({ deliveries: nextDeliveries });
    return list;
  }

  async createInboxQuestion(
    threadId: string,
    input: Omit<CoreAskInboxInput, 'operationId'> & { operationId?: string },
  ): Promise<CoreInboxQuestion> {
    const question = await this.http.createInboxQuestion(threadId, {
      operationId: input.operationId ?? generateOperationId(),
      question: input.question,
    });
    this.upsertInboxQuestion(question);
    return question;
  }

  async listInboxQuestions(threadId: string): Promise<CoreInboxQuestion[]> {
    const list = await this.http.listInboxQuestions(threadId);
    const nextInbox = { ...this.state.inbox };
    for (const item of list) {
      nextInbox[item.externalId] = { ...item };
    }
    this.updateState({ inbox: nextInbox });
    return list;
  }

  async answerInboxQuestion(
    threadId: string,
    externalId: string,
    input: Omit<CoreAnswerInboxInput, 'operationId'> & { operationId?: string },
  ): Promise<CoreInboxQuestion> {
    const answered = await this.http.answerInboxQuestion(threadId, externalId, {
      operationId: input.operationId ?? generateOperationId(),
      expectedRevision: input.expectedRevision,
      answer: input.answer,
    });
    this.upsertInboxQuestion(answered);
    return answered;
  }

  async readKnowledgeNote(notePath: string): Promise<CoreKnowledgeNote> {
    return this.http.readKnowledgeNote(notePath);
  }

  async writeKnowledgeNote(input: CoreWriteKnowledgeNoteInput): Promise<CoreKnowledgeNote> {
    return this.http.writeKnowledgeNote(input);
  }

  async importLegacyData(
    input: CoreMigrationImportInput,
  ): Promise<CoreMigrationImportSummary> {
    return this.http.importLegacyData(input);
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
    const streamedOutputByRunId: Record<string, string> = {};
    for (const run of snapshot.runs) {
      runs[run.id] = { ...run };
      const text = run.outputText ?? '';
      outputByRunId[run.id] = text;
      streamedOutputByRunId[run.id] = text;
    }

    const inbox: Record<string, CoreInboxQuestion> = {};
    for (const item of snapshot.inbox ?? []) {
      inbox[item.externalId] = { ...item };
    }

    const deliveries: Record<number, CoreDeliveryIntent> = {};
    for (const intent of snapshot.deliveries ?? []) {
      deliveries[intent.id] = { ...intent };
    }

    this.streamedOutputByRunId = streamedOutputByRunId;

    this.updateState({
      threads,
      runs,
      outputByRunId,
      inbox,
      deliveries,
      watermark: snapshot.watermark,
      minRetainedSeq: snapshot.minRetainedSeq,
      resyncCount: isResync ? this.state.resyncCount + 1 : this.state.resyncCount,
    });
  }

  private applyEvent(event: CoreDurableEvent): void {
    if (event.seq <= this.state.watermark) {
      return;
    }

    const payload = event.payload;
    const parentThreadId = typeof payload.parentThreadId === 'string'
      ? payload.parentThreadId
      : undefined;
    const existingThread = this.state.threads[event.threadId];
    let nextThreads = this.state.threads;
    if (!existingThread || (parentThreadId !== undefined && existingThread.parentThreadId !== parentThreadId)) {
      nextThreads = {
        ...this.state.threads,
        [event.threadId]: {
          id: event.threadId,
          ...(parentThreadId !== undefined
            ? { parentThreadId }
            : existingThread?.parentThreadId !== undefined
              ? { parentThreadId: existingThread.parentThreadId }
              : {}),
        },
      };
    }

    let nextRuns = this.state.runs;
    let nextOutputByRunId = this.state.outputByRunId;
    let nextInbox = this.state.inbox;
    let nextDeliveries = this.state.deliveries;

    const existingRun = this.state.runs[event.runId];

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
      if (this.streamedOutputByRunId[event.runId] === undefined) {
        this.streamedOutputByRunId[event.runId] = '';
      }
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
      const streamedCombined = `${this.streamedOutputByRunId[event.runId] ?? ''}${delta}`;
      this.streamedOutputByRunId[event.runId] = streamedCombined;
      const currentOutput = this.state.outputByRunId[event.runId] ?? '';
      const resolvedOutput = currentOutput.length > streamedCombined.length && currentOutput.startsWith(streamedCombined)
        ? currentOutput
        : streamedCombined;
      nextOutputByRunId = { ...this.state.outputByRunId, [event.runId]: resolvedOutput };
      const updatedRun: CoreRunState = {
        id: event.runId,
        threadId: event.threadId,
        status: existingRun?.status ?? 'running',
        providerId: existingRun?.providerId,
        sessionId: existingRun?.sessionId,
        permissionMode: existingRun?.permissionMode,
        errorMessage: existingRun?.errorMessage,
        outputText: resolvedOutput,
      };
      nextRuns = { ...this.state.runs, [event.runId]: updatedRun };
    } else if (event.eventType === 'run_status_changed' || event.eventType === 'run_failed') {
      const fallbackStatus: CoreRunStatus = event.eventType === 'run_failed'
        ? 'failed'
        : (existingRun?.status ?? 'running');
      const status = isCoreRunStatus(payload.status) ? payload.status : fallbackStatus;
      const outputFromEvent = typeof payload.output === 'string' ? payload.output : undefined;
      const nextOutput = outputFromEvent ?? this.state.outputByRunId[event.runId] ?? existingRun?.outputText;
      if (outputFromEvent !== undefined) {
        this.streamedOutputByRunId[event.runId] = outputFromEvent;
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
      if (status === 'completed' || status === 'cancelled' || status === 'failed') {
        const open = Object.values(this.state.inbox)
          .filter(item => item.runId === event.runId && item.status === 'open');
        if (open.length) {
          nextInbox = {
            ...this.state.inbox,
            ...Object.fromEntries(open.map(item => [item.externalId, { ...item, status: 'closed' }])),
          };
        }
      }
    } else if (event.eventType === 'inbox_question_created') {
      const externalId = typeof payload.externalId === 'string' ? payload.externalId : undefined;
      if (externalId) {
        const prior = this.state.inbox[externalId];
        const questionItem: CoreInboxQuestion = {
          externalId,
          threadId: event.threadId,
          question: typeof payload.question === 'string' ? payload.question : (prior?.question ?? ''),
          answer: prior?.answer ?? null,
          revision: typeof payload.revision === 'number' ? payload.revision : (prior?.revision ?? 1),
          status: typeof payload.status === 'string' ? payload.status : (prior?.status ?? 'open'),
          ...(typeof payload.runId === 'string' ? { runId: payload.runId } : {}),
          ...(payload.kind === 'approval' || payload.kind === 'question' || payload.kind === 'plan' ? { kind: payload.kind } : {}),
          ...(Array.isArray(payload.options)
            ? { options: payload.options as CoreInboxQuestion['options'] }
            : {}),
        };
        nextInbox = { ...this.state.inbox, [externalId]: questionItem };
      }
    } else if (event.eventType === 'inbox_answer_accepted') {
      const externalId = typeof payload.externalId === 'string' ? payload.externalId : undefined;
      if (externalId) {
        const prior = this.state.inbox[externalId];
        const questionItem: CoreInboxQuestion = {
          ...prior,
          externalId,
          threadId: event.threadId,
          question: prior?.question ?? '',
          answer: typeof payload.answer === 'string' ? payload.answer : (prior?.answer ?? null),
          revision: typeof payload.revision === 'number' ? payload.revision : ((prior?.revision ?? 1) + 1),
          status: typeof payload.status === 'string' ? payload.status : 'answered',
        };
        nextInbox = { ...this.state.inbox, [externalId]: questionItem };
      }
    } else if (event.eventType === 'inbox_answer_delivered') {
      const externalId = typeof payload.externalId === 'string' ? payload.externalId : undefined;
      const prior = externalId ? this.state.inbox[externalId] : undefined;
      if (externalId && prior && (payload.delivery === 'delivered' || payload.delivery === 'undeliverable')) {
        nextInbox = { ...this.state.inbox, [externalId]: { ...prior, delivery: payload.delivery } };
      }
    } else if (event.eventType === 'thread_delivery_received') {
      const deliveryId = typeof payload.deliveryId === 'number' ? payload.deliveryId : undefined;
      if (deliveryId !== undefined) {
        const prior = this.state.deliveries[deliveryId];
        const intent: CoreDeliveryIntent = {
          id: deliveryId,
          threadId: event.threadId,
          kind: typeof payload.kind === 'string' ? payload.kind : (prior?.kind ?? ''),
          subjectId: typeof payload.subjectId === 'string' ? payload.subjectId : (prior?.subjectId ?? ''),
          backend: typeof payload.backend === 'string' ? payload.backend : (prior?.backend ?? 'local'),
          status: typeof payload.status === 'string' ? payload.status : 'delivered',
          attempts: prior?.attempts ?? 1,
          lastResult: prior?.lastResult ?? 'acknowledged',
        };
        nextDeliveries = { ...this.state.deliveries, [deliveryId]: intent };
      }
    }

    this.updateState({
      threads: nextThreads,
      runs: nextRuns,
      outputByRunId: nextOutputByRunId,
      inbox: nextInbox,
      deliveries: nextDeliveries,
      watermark: event.seq,
    });
  }

  private upsertInboxQuestion(question: CoreInboxQuestion): void {
    this.updateState({
      inbox: {
        ...this.state.inbox,
        [question.externalId]: { ...question },
      },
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

  private projectThreadRun(threadRun: CoreThreadRun, fromStart = false): void {
    const existingRun = this.state.runs[threadRun.run.id];
    const existingOutput = this.state.outputByRunId[threadRun.run.id];
    const resolvedOutput = existingOutput !== undefined && existingOutput.length > (threadRun.run.outputText?.length ?? 0)
      ? existingOutput
      : (threadRun.run.outputText ?? existingOutput ?? '');

    const runState: CoreRunState = {
      ...existingRun,
      ...threadRun.run,
      // An event can reach the stream while the start response is still in flight.
      ...(fromStart ? existingRun : undefined),
      status: (fromStart ? existingRun?.status : undefined) ?? threadRun.status ?? existingRun?.status ?? 'queued',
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
