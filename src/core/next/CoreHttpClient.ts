import * as http from 'node:http';

import type { InboxOrigin } from '@/core/inbox/types';
import type { CorePlanUsage } from '@/core/threads/threadUsage';

import type { CoreWordstationRelayStatus } from './wordstationRelay';

export type CoreRunStatus =
  | 'queued'
  | 'starting'
  | 'running'
  | 'waiting_child'
  | 'waiting_human'
  | 'finalizing'
  | 'completed'
  | 'cancelled'
  | 'failed';

export type CorePermissionMode = 'plan' | 'read_only' | 'workspace_write' | 'approval_required' | 'full_access';

export type CoreProtocolFamily = 'acp' | 'sdk_stream' | 'app_server' | 'cli_ndjson';

export interface CoreProviderCapabilities {
  protocol: CoreProtocolFamily;
  authVerified: boolean;
  supportsCancel: boolean;
  sessionIsolation: boolean;
  supportsResume: boolean;
  allowedPermissionModes: CorePermissionMode[];
}

export interface CorePlanGate {
  readonly action: 'warn' | 'refuse';
  readonly message: string;
}

/** A provider, as Core names it, and the model new work would run on. */
export interface CorePlanQuestion {
  readonly provider: string;
  readonly model?: string;
}

export interface CorePlanUsageResponse {
  /** What the person set in `usage.json`; absent from an older Core. */
  readonly mode?: 'off' | 'display' | 'warn' | 'refuse';
  /** What holds for new work on the provider asked about; absent where nothing does. */
  readonly gate?: CorePlanGate;
  readonly plans?: Readonly<Record<string, CorePlanUsage>>;
  /** What of Core's `usage.json` could not be read. */
  readonly settingsProblem?: string;
}

export interface CoreProviderDescriptor {
  id: string;
  protocolFamily: CoreProtocolFamily;
  verified: boolean;
  capabilities: CoreProviderCapabilities;
  fallbackRoute: string;
}

export interface CoreProvidersResponse {
  providers: CoreProviderDescriptor[];
}

export interface CoreKnowledgeNote {
  path: string;
  content: string;
  revision: string;
}

export interface CoreWriteKnowledgeNoteInput {
  path: string;
  content: string;
  expectedRevision: string | null;
}

export interface CoreAskInboxInput {
  operationId: string;
  question: string;
}

export interface CoreAnswerInboxInput {
  operationId: string;
  expectedRevision: number;
  answer: string;
}

export interface CoreLegacyRunImport {
  id: string;
  status?: CoreRunStatus;
  providerId?: string;
  sessionId?: string;
  permissionMode?: string;
  errorMessage?: string;
  outputText?: string;
}

export interface CoreLegacyThreadImport {
  id: string;
  parentThreadId?: string;
  runs?: CoreLegacyRunImport[];
}

export interface CoreLegacyInboxImport {
  externalId: string;
  threadId: string;
  question: string;
  answer?: string;
  revision?: number;
  status?: 'open' | 'answered';
}

export interface CoreMigrationImportInput {
  threads?: CoreLegacyThreadImport[];
  inbox?: CoreLegacyInboxImport[];
}

export interface CoreMigrationImportSummary {
  threadsImported: number;
  threadsSkipped: number;
  runsImported: number;
  runsSkipped: number;
  inboxImported: number;
  inboxSkipped: number;
}

/** A process a thread asked Core to keep running beyond its run. */
export interface CoreService {
  id: string;
  name: string;
  pid: number | null;
  state: 'starting' | 'running' | 'exited' | 'stopped' | 'lost';
  startedAt: number;
  endedAt: number | null;
  exitCode: number | null;
  stopReason: string | null;
}

export interface CoreServiceList {
  services: CoreService[];
}

export interface CoreServiceStop {
  status: 'stopped' | 'not_running' | 'failed';
  message?: string;
}

export interface CoreHealthResponse {
  status: string;
}

import type { ExternalAgentReport, ExternalAgentTask } from '../types';

export interface CoreThread {
  id: string;
  parentThreadId?: string;
  projectId?: string;
  agentId?: string;
}

export interface CoreRun {
  id: string;
  threadId: string;
  projectId?: string;
  agentId?: string;
  providerId?: string;
  sessionId?: string;
  permissionMode?: string;
  errorMessage?: string;
  outputText?: string;
  /** How full the provider's context was at its last report. */
  contextUsage?: CoreContextUsage;
  /** What the provider did besides speak, after the sequence number the reader asked for. */
  events?: CoreRunEvent[];
}

/**
 * One tool call, tool result or stretch of thinking. `outputAt` is how much of the run's text
 * (UTF-16 units) had been said when it happened, which places it between the words.
 */
export interface CoreRunEvent {
  seq: number;
  outputAt: number;
  payload: {
    kind: 'tool_use' | 'tool_result' | 'thinking';
    id?: string;
    name?: string;
    input?: Record<string, unknown>;
    content?: string;
    isError?: boolean;
    toolUseResult?: Record<string, unknown>;
    subagentId?: string;
    truncated?: boolean;
  };
}

/** What a provider told Core about its context; the window is absent until it is known. */
export interface CoreContextUsage {
  contextTokens: number;
  inputTokens?: number;
  cacheCreationInputTokens?: number;
  cacheReadInputTokens?: number;
  contextWindow?: number;
}

export interface CoreRunState extends CoreRun {
  status: CoreRunStatus;
}

export interface CoreThreadRun {
  thread: CoreThread;
  run: CoreRun;
  status?: CoreRunStatus;
}

export interface CoreEventWindow {
  watermark: number;
  minRetainedSeq: number;
}

/**
 * An MCP server offered to one run: a stdio command, or a remote `http` / `sse`
 * endpoint named by `url`. Core passes it to the provider and keeps nothing.
 */
export type CoreMcpServer = CoreMcpStdioServer | CoreMcpRemoteServer;

export interface CoreMcpStdioServer {
  name: string;
  command: string;
  args?: string[];
  env?: Record<string, string>;
}

export interface CoreMcpRemoteServer {
  name: string;
  type: 'http' | 'sse';
  url: string;
  headers?: Record<string, string>;
}

/** Core's and the plugin's name for the collaboration features of managed tasks. */
export const CORE_TASKS_CAPABILITY = 'tasks.v3';

export interface CoreInboxQuestion {
  externalId: string;
  threadId: string;
  question: string;
  answer: string | null;
  revision: number;
  /** `open`, `answered`, or `closed` once the run that asked can no longer receive an answer. */
  status: string;
  /** Set on questions a live provider session asked. */
  runId?: string;
  /** `plan`: the question is a plan to approve, and the answer is `approved:<mode>` or `feedback:<words>`. */
  kind?: 'approval' | 'question' | 'plan';
  options?: { id: string; label: string }[];
  delivery?: 'delivered' | 'undeliverable';
}

export interface CoreDeliveryIntent {
  id: number;
  threadId: string;
  kind: string;
  subjectId: string;
  backend: string;
  status: string;
  attempts: number;
  lastResult: string | null;
}

export interface CoreSnapshot extends CoreEventWindow {
  threads: CoreThread[];
  runs: CoreRunState[];
  inbox?: CoreInboxQuestion[];
  deliveries?: CoreDeliveryIntent[];
}

export interface CoreDurableEvent {
  seq: number;
  eventType: string;
  threadId: string;
  runId: string;
  payload: Record<string, unknown>;
  createdAtMs: number;
}

export interface CoreCatchUpResponse extends CoreEventWindow {
  events: CoreDurableEvent[];
}

export interface CoreResyncRequired extends CoreEventWindow {
  error: 'resync_required';
  reason: string;
}

export type CoreProfileStatus = 'active' | 'deprecated';

export interface CoreProfile {
  id: string;
  name: string;
  providerId: string;
  model: string | null;
  reasoning: string | null;
  permissionMode: string | null;
  maxChildren: number | null;
  requiredCapabilities: string[];
  status: CoreProfileStatus;
  version: number;
  updatedAtMs: number;
}

export interface CoreCreateProfileInput {
  id?: string;
  name: string;
  providerId: string;
  model?: string | null;
  reasoning?: string | null;
  permissionMode?: CorePermissionMode | null;
  maxChildren?: number | null;
  requiredCapabilities?: string[];
}

export interface CoreUpdateProfileInput {
  name?: string;
  providerId?: string;
  model?: string | null;
  reasoning?: string | null;
  permissionMode?: CorePermissionMode | null;
  maxChildren?: number | null;
  requiredCapabilities?: string[];
}

export interface CoreProfilesResponse {
  profiles: CoreProfile[];
}

export interface CoreRole {
  id: string;
  name: string;
  knowledgeRefPath: string | null;
  defaultProfileId: string | null;
  allowedProfileIds: string[];
  maxSpawnDepth: number | null;
  maxChildren: number | null;
  version: number;
  updatedAtMs: number;
}

export interface CoreCreateRoleInput {
  id?: string;
  name: string;
  knowledgeRefPath?: string | null;
  defaultProfileId?: string | null;
  allowedProfileIds?: string[];
  maxSpawnDepth?: number | null;
  maxChildren?: number | null;
}

export interface CoreUpdateRoleInput {
  name?: string;
  knowledgeRefPath?: string | null;
  defaultProfileId?: string | null;
  allowedProfileIds?: string[];
  maxSpawnDepth?: number | null;
  maxChildren?: number | null;
}

export interface CoreRolesResponse {
  roles: CoreRole[];
}

export type CoreProjectIsolationMode =
  | 'logical_only'
  | 'job_object_process'
  | 'isolated_dev_vault';

export interface IsolationBoundary {
  isolationMode: CoreProjectIsolationMode;
  logicalSeparation: boolean;
  osSandbox: boolean;
  processOwnership: string;
  summary: string;
}

export interface CoreProject {
  id: string;
  name: string;
  rootScopePath: string | null;
  isolationMode: CoreProjectIsolationMode;
  isolationBoundary: IsolationBoundary;
  defaultRoleId: string | null;
  version: number;
  updatedAtMs: number;
}

export interface CoreCreateProjectInput {
  id?: string;
  name: string;
  rootScopePath?: string | null;
  isolationMode?: CoreProjectIsolationMode;
  defaultRoleId?: string | null;
  authorizedMemoryRefs?: string[];
}

export interface CoreUpdateProjectInput {
  name?: string;
  rootScopePath?: string | null;
  isolationMode?: CoreProjectIsolationMode;
  defaultRoleId?: string | null;
}

export interface CoreProjectsResponse {
  projects: CoreProject[];
}

export type CoreProjectAuthorizationKind =
  | 'memory_ref'
  | 'knowledge_prefix'
  | 'agent'
  | 'thread';

export interface CoreProjectAuthorization {
  projectId: string;
  resourceKind: CoreProjectAuthorizationKind;
  resourceRef: string;
  createdAtMs: number;
}

export interface CoreAddProjectAuthorizationInput {
  resourceKind: CoreProjectAuthorizationKind;
  resourceRef: string;
}

export interface CoreProjectAuthorizationsResponse {
  authorizations: CoreProjectAuthorization[];
}

export type CoreAgentStatus = 'dormant' | 'active' | 'archived';

export interface CoreAgent {
  id: string;
  name: string;
  projectId: string;
  roleId: string | null;
  profileId: string | null;
  memoryRefs: string[];
  status: CoreAgentStatus;
  version: number;
  updatedAtMs: number;
}

export interface CoreCreateAgentInput {
  id?: string;
  name: string;
  projectId: string;
  roleId?: string | null;
  profileId?: string | null;
  memoryRefs?: string[];
  status?: CoreAgentStatus;
}

export interface CoreUpdateAgentInput {
  name?: string;
  roleId?: string | null;
  profileId?: string | null;
  memoryRefs?: string[];
  status?: CoreAgentStatus;
}

export interface CoreAgentsResponse {
  agents: CoreAgent[];
}

export interface CoreBackgroundSession {
  readonly id: string;
  readonly tasks: ReadonlyArray<{ readonly taskId: string; readonly status: string }>;
}

/** A run the provider began by itself, when a background task ended. */
export interface CoreWokenRun {
  readonly id: string;
  readonly status: string;
  readonly output: string;
  readonly createdAtMs: number;
  /** `background_task` (the provider's own) or `a2a` (a run Core began for a task). */
  readonly source?: string;
  /** What to show as having been asked, for a run Core began. */
  readonly display?: string;
  /** Core tells whoever delegated when this run's task ends, so the plugin must not. */
  readonly ownsCompletion?: boolean;
  /** What external agents answered, where this run reports it. */
  readonly external?: ExternalAgentReport[];
}

/** An external agent as Core shows it. The credential itself is never in it. */
export interface CoreRemoteAgent {
  name: string;
  agentId: string;
  roleId: string;
  cardUrl: string;
  endpointUrl: string;
  description?: string | null;
}

export interface CoreRemoteAgentInput {
  /** What a role note calls it, as `a2a:<name>`. */
  name: string;
  cardUrl: string;
  /** How Core proves who it is: `secret` names where the secret is (`file:<path>` or `env:GRIMOIRE_CORE_A2A_…`). */
  auth?: { type: 'bearer'; secret: string } | { type: 'header'; header: string; secret: string };
  allowHttp?: boolean;
}

export interface CoreA2aSettings {
  readonly enabled: boolean;
  readonly allowFullAccess: boolean;
  /** Record what managed tasks would decide while the plugin's own path does the work. */
  readonly shadow: boolean;
}

export interface CoreA2aStatus {
  readonly managed: CoreA2aSettings;
  readonly paused: boolean;
  /** Whether this Core starts tasks at all; where not, it refuses new ones. An older Core does not say. */
  readonly scheduler?: boolean;
  readonly blocked: readonly { readonly taskId: string; readonly threadId: string; readonly reason: string }[];
}

/** How Core is to run a thread it has not run yet. */
export interface CoreLaunchSettings {
  readonly providerId: string;
  readonly permissionMode: CorePermissionMode;
  readonly model?: string;
  readonly reasoning?: string;
  readonly autoCompactTokens?: number;
  readonly project?: CoreRunProject;
  readonly mcpServers?: CoreMcpServer[];
}

export interface CoreSpawnRequest {
  readonly operationId: string;
  readonly parentThreadId: string;
  readonly childThreadId: string;
  readonly childRoleId: string;
  readonly childName: string;
  readonly text: string;
  readonly display?: string;
  readonly execution: CoreLaunchSettings;
}

export interface CoreSpawnAnswer {
  readonly taskId?: string;
  /** The thread was started although its plan is short. */
  readonly warning?: string;
  readonly refused?: string;
  readonly message?: string;
}

export type CoreShadowEvent =
  | { readonly event: 'started'; readonly operationId: string; readonly parentThreadId: string; readonly childThreadId: string }
  | { readonly event: 'ended'; readonly childThreadId: string; readonly ok: boolean }
  | { readonly event: 'notified'; readonly childThreadId: string };

/** What a thread's chat cannot learn from the runs it started itself. */
export interface CoreThreadBackground {
  readonly sessions: readonly CoreBackgroundSession[];
  readonly runs: readonly CoreWokenRun[];
  /** Set while the thread's task waits for a person's answer. */
  readonly waiting?: { readonly taskId: string; readonly inboxDownSinceMs?: number | null };
}

export interface CoreSessionLease {
  providerId: string;
  nativeSessionId: string;
  runId: string;
  threadId: string;
  agentId: string | null;
  acquiredAtMs: number;
}

export interface CoreSessionLeasesResponse {
  leases: CoreSessionLease[];
}

export interface CoreRunSnapshot {
  runId: string;
  threadId: string;
  projectId: string | null;
  agentId: string | null;
  agentVersion: number | null;
  profileId: string | null;
  profileVersion: number | null;
  roleId: string | null;
  roleVersion: number | null;
  providerId: string;
  model: string | null;
  reasoning: string | null;
  permissionMode: string;
  knowledgeRefPath: string | null;
  memoryRefs: string[];
  isolationBoundary: IsolationBoundary;
  spawnSource: string;
  resolved: Record<string, unknown>;
  createdAtMs: number;
}

export interface CoreCreateThreadInput {
  threadId?: string;
  parentThreadId?: string;
  roleId?: string;
  profileId?: string;
  projectId?: string;
  agentId?: string;
}

/** A thread as Core's `grimoire` tool server needs to know it. */
export interface CoreGrimoireThread {
  vaultName?: string;
  /** The vault on this computer, for a wordstation shared with others. */
  vaultId?: string;
  pluginServerUrl?: string;
  /** None takes the server back from the thread. */
  tools: string[];
  origin: InboxOrigin;
  openItems: { id: string; question: string }[];
  openInVault: number;
}

export interface CoreStartRunInput {
  mcpServers?: CoreMcpServer[];
  model?: string;
  reasoning?: string;
  /** Context size, in tokens, at which the provider compacts the conversation itself. */
  autoCompactTokens?: number;
  /** Pictures of this turn: files of the vault's attachment store, which Core reads itself. */
  images?: { file: string }[];
  operationId: string;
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
  project?: CoreRunProject;
}

/** Where a project's run works. Folders are relative to the folder Core serves. */
export interface CoreRunProject {
  workingFolder: string;
  additionalFolders?: string[];
  /** Permission rules of the vault root, which a run in a folder would not read. */
  deny?: string[];
  ask?: string[];
  rootMarker?: string;
}

export interface CoreSpawnChildOptions {
  roleId?: string;
  profileId?: string;
}

export interface CoreHttpClientOptions {
  baseUrl: string;
  token: string;
  fetchImpl?: typeof fetch;
  timeoutMs?: number;
}

const DEFAULT_TIMEOUT_MS = 10_000;
/** Starting a turn writes to Core's database, which can be slow while other runs write to it. */
const START_RUN_TIMEOUT_MS = 60_000;
const LOOPBACK_ORIGIN_PATTERN = /^http:\/\/(127\.0\.0\.1|\[::1\]):(\d{1,5})\/?$/;

export function sanitizeSecret(text: string, token: string): string {
  if (!token || !text) {
    return text;
  }
  return text.split(token).join('[redacted]');
}

export function validateLoopbackBaseUrl(baseUrl: string): string {
  if (typeof baseUrl !== 'string') {
    throw new Error('Core base URL must be a string.');
  }
  const match = LOOPBACK_ORIGIN_PATTERN.exec(baseUrl);
  if (!match) {
    throw new Error(
      'Core base URL must be an explicit loopback HTTP origin (http://127.0.0.1:<port> or http://[::1]:<port>).',
    );
  }
  const host = match[1];
  const portRaw = match[2];
  const port = Number(portRaw);
  if (!Number.isInteger(port) || port < 1 || port > 65535 || String(port) !== portRaw) {
    throw new Error('Core base URL port must be an integer between 1 and 65535.');
  }

  let parsed: URL;
  try {
    parsed = new URL(baseUrl);
  } catch {
    throw new Error('Core base URL is malformed.');
  }

  if (
    parsed.protocol !== 'http:'
    || parsed.username !== ''
    || parsed.password !== ''
    || parsed.search !== ''
    || parsed.hash !== ''
    || parsed.pathname !== '/'
    || (parsed.hostname !== '127.0.0.1' && parsed.hostname !== '[::1]')
  ) {
    throw new Error(
      'Core base URL must be an explicit loopback HTTP origin without credentials, path, query, or fragment.',
    );
  }

  return `http://${host}:${portRaw}`;
}

export function validateCoreToken(token: string): string {
  if (typeof token !== 'string' || token.length === 0 || /[\s\r\n]/.test(token)) {
    throw new Error('Core authentication token must be a non-empty string without whitespace.');
  }
  return token;
}

export class CoreHttpError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly resync?: CoreResyncRequired;

  constructor(
    message: string,
    status: number,
    options?: { code?: string; resync?: CoreResyncRequired },
  ) {
    super(message);
    this.name = 'CoreHttpError';
    this.status = status;
    this.code = options?.code;
    this.resync = options?.resync;
  }
}

/** Core did not answer in time. It may be busy: this does not say that it is gone. */
export class CoreTimeoutError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'CoreTimeoutError';
  }
}

export function isResyncRequiredBody(value: unknown): value is CoreResyncRequired {
  if (!value || typeof value !== 'object') {
    return false;
  }
  const record = value as Record<string, unknown>;
  return (
    record.error === 'resync_required'
    && typeof record.reason === 'string'
    && typeof record.watermark === 'number'
    && typeof record.minRetainedSeq === 'number'
  );
}

function assertNonEmptyPathSegment(value: string, name: string): string {
  if (typeof value !== 'string' || value.trim().length === 0) {
    throw new Error(`${name} must be a non-empty string.`);
  }
  return encodeURIComponent(value);
}

function createNodeLoopbackFetch(): typeof fetch {
  return (input: string | URL | Request, init?: RequestInit): Promise<Response> => {
    const rawUrl = typeof input === 'string'
      ? input
      : input instanceof URL
        ? input.toString()
        : input.url;
    const target = new URL(rawUrl);
    const method = init?.method ?? 'GET';
    const headers: Record<string, string> = {};
    if (init?.headers) {
      new Headers(init.headers).forEach((value, key) => {
        headers[key] = value;
      });
    }
    const bodyText = typeof init?.body === 'string' ? init.body : undefined;
    if (bodyText !== undefined && !headers['content-length']) {
      headers['content-length'] = String(Buffer.byteLength(bodyText, 'utf8'));
    }

    return new Promise<Response>((resolve, reject) => {
      const req = http.request(
        {
          hostname: target.hostname.replace(/^\[|\]$/g, ''),
          port: Number(target.port),
          path: `${target.pathname}${target.search}`,
          method,
          headers,
          signal: init?.signal ?? undefined,
        },
        (res) => {
          const status = res.statusCode ?? 500;
          const responseHeaders = new Headers();
          for (const [key, value] of Object.entries(res.headers)) {
            if (Array.isArray(value)) {
              for (const item of value) {
                responseHeaders.append(key, item);
              }
            } else if (value !== undefined) {
              responseHeaders.set(key, value);
            }
          }
          // These statuses may carry no body, and `Response` throws if given one.
          if (status === 204 || status === 205 || status === 304) {
            res.resume();
            resolve(new Response(null, { status, headers: responseHeaders }));
            return;
          }
          const stream = new ReadableStream<Uint8Array>({
            start(controller) {
              res.on('data', (chunk: Buffer | string) => {
                const bytes = typeof chunk === 'string'
                  ? Buffer.from(chunk, 'utf8')
                  : new Uint8Array(chunk.buffer, chunk.byteOffset, chunk.byteLength);
                controller.enqueue(bytes);
              });
              res.on('end', () => {
                try {
                  controller.close();
                } catch {
                  // Ignore if already closed/cancelled.
                }
              });
              res.on('error', (error) => {
                try {
                  controller.error(error);
                } catch {
                  // Ignore if already closed/cancelled.
                }
              });
            },
            cancel() {
              res.destroy();
              req.destroy();
            },
          });
          resolve(new Response(stream, { status, headers: responseHeaders }));
        },
      );
      req.once('error', (error) => reject(error));
      if (bodyText !== undefined) {
        req.write(bodyText, 'utf8');
      }
      req.end();
    });
  };
}

/** A thread Core made for one delegated task, and the run a chat of it would show. */
/** A provider a delegation may name: how a thread on it is run, and the models it may ask for. */
export interface CoreRoleChoice {
  provider: string;
  execution: CoreLaunchSettings;
  models: { id: string; model: string; alias?: string; reasoning: string[]; usual: boolean }[];
}

export interface CoreTaskThread {
  /** What the delegation named, where it named anything. */
  model?: string | null;
  reasoning?: string | null;
  threadId: string;
  runId: string;
  /** Core's id of the provider. */
  providerId: string | null;
  /** The agent the task was given to. */
  name: string;
  rolePath: string | null;
  parentThreadId: string | null;
  brief: string | null;
}

export class CoreHttpClient {
  readonly baseUrl: string;
  private readonly token: string;
  private readonly fetchImpl: typeof fetch;
  private readonly timeoutMs: number;

  constructor(options: CoreHttpClientOptions) {
    this.baseUrl = validateLoopbackBaseUrl(options.baseUrl);
    this.token = validateCoreToken(options.token);
    this.fetchImpl = options.fetchImpl ?? createNodeLoopbackFetch();
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  }

  buildUrl(route: string): string {
    if (!route.startsWith('/')) {
      throw new Error('Core route must start with "/".');
    }
    return `${this.baseUrl}${route}`;
  }

  createAuthHeaders(extra?: Record<string, string>): Record<string, string> {
    return {
      Authorization: `Bearer ${this.token}`,
      ...extra,
    };
  }

  sanitizeMessage(message: string): string {
    return sanitizeSecret(message, this.token);
  }

  async openStream(route: string, options?: { signal?: AbortSignal; lastEventId?: number }): Promise<Response> {
    const headers: Record<string, string> = {
      Accept: 'text/event-stream',
    };
    if (options?.lastEventId !== undefined) {
      headers['Last-Event-ID'] = String(options.lastEventId);
    }
    try {
      return await this.fetchImpl(this.buildUrl(route), {
        method: 'GET',
        headers: this.createAuthHeaders(headers),
        signal: options?.signal,
      });
    } catch (error) {
      if (options?.signal?.aborted) {
        throw error;
      }
      const detail = error instanceof Error ? this.sanitizeMessage(error.message) : 'Unknown network error';
      throw new Error(`Core stream request failed: ${detail}`);
    }
  }

  async healthLive(): Promise<CoreHealthResponse> {
    return this.requestJson<CoreHealthResponse>('GET', '/health/live');
  }

  async healthReady(): Promise<CoreHealthResponse> {
    return this.requestJson<CoreHealthResponse>('GET', '/health/ready');
  }

  async getSnapshot(projectId?: string): Promise<CoreSnapshot> {
    if (projectId !== undefined) {
      const encoded = assertNonEmptyPathSegment(projectId, 'projectId');
      return this.requestJson<CoreSnapshot>('GET', `/snapshot?projectId=${encoded}`);
    }
    return this.requestJson<CoreSnapshot>('GET', '/snapshot');
  }

  /** What each provider last reported of its rate limits, oldest first, by Core provider id. */
  async getProviderUsage(): Promise<Record<string, Array<{ payload: unknown; observedAt: number }>>> {
    const response = await this.requestJson<{
      providers: Record<string, Array<{ payload: unknown; observedAt: number }>>;
    }>('GET', '/provider-usage');
    return response.providers;
  }

  /**
   * What is left of each plan, by Core provider id. Core first reads again what is over a minute
   * old, for a few seconds at most. An older Core answers without `mode` and `plans`.
   */
  async getPlanUsage(question?: CorePlanQuestion): Promise<CorePlanUsageResponse> {
    const judge = question
      ? `&judge=${encodeURIComponent(question.provider)}${question.model ? `&model=${encodeURIComponent(question.model)}` : ''}`
      : '';
    return this.requestJson<CorePlanUsageResponse>('GET', `/provider-usage?fresh=1${judge}`);
  }

  async listProviders(): Promise<CoreProviderDescriptor[]> {
    const response = await this.requestJson<CoreProvidersResponse>('GET', '/providers');
    return response.providers;
  }

  async createThread(input?: CoreCreateThreadInput): Promise<CoreThread> {
    let body: Record<string, unknown> | undefined;
    if (input) {
      const payload: Record<string, unknown> = {};
      if (input.threadId !== undefined) {
        payload.threadId = input.threadId;
      }
      if (input.parentThreadId !== undefined) {
        payload.parentThreadId = input.parentThreadId;
      }
      if (input.roleId !== undefined) {
        payload.roleId = input.roleId;
      }
      if (input.profileId !== undefined) {
        payload.profileId = input.profileId;
      }
      if (input.projectId !== undefined) {
        payload.projectId = input.projectId;
      }
      if (input.agentId !== undefined) {
        payload.agentId = input.agentId;
      }
      if (Object.keys(payload).length > 0) {
        body = payload;
      }
    }
    return this.requestJson<CoreThread>('POST', '/threads', body);
  }

  async describeGrimoireTools(
    threadId: string,
    thread: CoreGrimoireThread,
  ): Promise<{ key: string; servesTools: boolean }> {
    const path = `/threads/${encodeURIComponent(threadId)}/grimoire-tools`;
    try {
      return await this.requestJson('PUT', path, thread);
    } catch (error) {
      // A Core from before the id refuses it, and the thread would lose its tools.
      if (!thread.vaultId || !(error instanceof CoreHttpError) || error.status !== 422) throw error;
      const { vaultId: _unknown, ...known } = thread;
      return this.requestJson('PUT', path, known);
    }
  }

  /** External A2A agents Core can delegate to. An older Core has no such route. */
  async getRemoteAgents(): Promise<CoreRemoteAgent[]> {
    return (await this.requestJson<{ agents: CoreRemoteAgent[] }>('GET', '/a2a/remote-agents')).agents;
  }

  async registerRemoteAgent(agent: CoreRemoteAgentInput): Promise<CoreRemoteAgent> {
    return this.requestJson('POST', '/a2a/remote-agents', agent);
  }

  async removeRemoteAgent(agentId: string): Promise<void> {
    await this.requestJson('DELETE', `/a2a/remote-agents/${encodeURIComponent(agentId)}`);
  }

  /** Whether Core may run agents on its own, and whether that includes `full_access` threads. */
  async getA2aSettings(): Promise<CoreA2aSettings> {
    return this.requestJson('GET', '/a2a/settings');
  }

  async setA2aSettings(settings: Partial<CoreA2aSettings> & { enabled: boolean }): Promise<void> {
    await this.requestJson('PUT', '/a2a/settings', settings);
  }

  async setA2aPaused(paused: boolean): Promise<void> {
    await this.requestJson('PUT', '/a2a/pause', { paused });
  }

  /** Whether managed tasks are on or paused, and what waits for a person. */
  async getA2aStatus(): Promise<CoreA2aStatus> {
    return this.requestJson('GET', '/a2a/status');
  }

  /** Gives every open managed task back to the plugin's own path. Managed tasks go off. */
  async handoffA2a(): Promise<{ taskIds: string[] }> {
    return this.requestJson('POST', '/a2a/handoff', {});
  }

  /** `start_thread`, run by Core. A refusal comes back as an answer. */
  async spawnThread(request: CoreSpawnRequest): Promise<CoreSpawnAnswer> {
    return this.requestJson('POST', '/a2a/spawn', request);
  }

  /** A person wrote to the thread: what it started so far no longer counts against its budget. */
  async reportPersonWrote(threadId: string): Promise<void> {
    await this.requestJson('POST', `/a2a/threads/${encodeURIComponent(threadId)}/person`, {});
  }

  async publishRoleChoices(roleId: string, choices: readonly CoreRoleChoice[]): Promise<void> {
    await this.requestJson('PUT', `/a2a/roles/${encodeURIComponent(roleId)}/choices`, choices);
  }

  async publishRoleExecution(roleId: string, execution: CoreLaunchSettings): Promise<void> {
    await this.requestJson('PUT', `/a2a/roles/${encodeURIComponent(roleId)}/execution`, execution);
  }

  /** The threads that have a notice waiting, whether or not their chat is open. */
  async getThreadsWithNotices(): Promise<{
    threadIds: string[];
    /** Runs Core began that wait for a person to allow something; an older Core names none. */
    approvals?: { threadId: string; questionId: string }[];
    /** Threads Core made for delegated tasks that have a run to show; an older Core names none. */
    taskThreads?: CoreTaskThread[];
    /** What Core has to tell the person itself, such as a task it could not start. */
    alerts?: { id: string; taskId: string; reason: string }[];
  }> {
    return this.requestJson('GET', '/a2a/notices');
  }

  async sendShadowEvent(event: CoreShadowEvent): Promise<void> {
    await this.requestJson('POST', '/a2a/shadow', event);
  }

  async getShadowReport(): Promise<{ compared: number; differing: number }> {
    return this.requestJson('GET', '/a2a/shadow');
  }

  async publishRolePolicy(
    roleId: string,
    policy: { document: unknown; sourceHash: string; sourcePath?: string },
  ): Promise<void> {
    // Says that this plugin publishes everything a role note can state, so that Core can tell an older one.
    await this.requestJson('PUT', `/a2a/roles/${encodeURIComponent(roleId)}/policy`, policy, {
      'x-grimoire-client': CORE_TASKS_CAPABILITY,
    });
  }

  async publishRoleInstructions(roleId: string, text: string): Promise<void> {
    await this.requestJson('PUT', `/a2a/roles/${encodeURIComponent(roleId)}/instructions`, { text });
  }

  /** A deleted or archived thread: Core delivers no wake to it from now on. */
  async retireThread(threadId: string, reason: 'deleted' | 'archived'): Promise<void> {
    await this.requestJson('PUT', `/a2a/threads/${encodeURIComponent(threadId)}/retired`, { reason });
  }

  async bindThreadAgent(threadId: string, agentId: string): Promise<void> {
    await this.requestJson('PUT', `/a2a/threads/${encodeURIComponent(threadId)}/agent`, { agentId });
  }

  /** `endedSince` also counts a task that ended since then: Core has told its requester. */
  async getThreadManaged(threadId: string, endedSince?: number): Promise<{ managed: boolean; waiting?: boolean }> {
    const query = endedSince === undefined ? '' : `?endedSince=${endedSince}`;
    return this.requestJson('GET', `/a2a/threads/${encodeURIComponent(threadId)}/managed${query}`);
  }

  /** Notices left for a thread by a task Core handed back to the plugin. */
  async getThreadNotices(threadId: string): Promise<{ notices: { id: string; text: string }[] }> {
    return this.requestJson('GET', `/a2a/threads/${encodeURIComponent(threadId)}/notices`);
  }

  async markNoticeDelivered(noticeId: string): Promise<void> {
    await this.requestJson('POST', `/a2a/notices/${encodeURIComponent(noticeId)}/delivered`);
  }

  /** Points Core's own wordstation registration at the server chosen in settings. */
  async setWordstationRelayUrl(url: string): Promise<{ url: string }> {
    return this.requestJson('PUT', '/inbox-tools/wordstation', { url });
  }

  /**
   * Replaces the token Core registers with wordstation under. The value is never echoed back.
   * Core answers 409 when it does not follow `url`, the server the token is for.
   */
  async setWordstationRelayToken(token: string, url: string): Promise<void> {
    await this.requestJson('PUT', '/inbox-tools/wordstation/token', { token, url });
  }

  /** Where Core sends `ask_human` items, what has not got there, and why. */
  async getWordstationRelay(): Promise<CoreWordstationRelayStatus> {
    return this.requestJson('GET', '/inbox-tools/wordstation');
  }

  /** Takes back a start that got no answer: the run it made is stopped, and none is made later. */
  async withdrawRun(
    threadId: string,
    operationId: string,
    byPerson = false,
  ): Promise<{ runId: string | null; ended?: boolean }> {
    const encodedThreadId = assertNonEmptyPathSegment(threadId, 'threadId');
    const stop = byPerson ? '?stop=person' : '';
    return this.requestJson('POST', `/threads/${encodedThreadId}/runs/withdraw${stop}`, { operationId });
  }

  async startRun(threadId: string, input: CoreStartRunInput): Promise<CoreThreadRun> {
    const encodedThreadId = assertNonEmptyPathSegment(threadId, 'threadId');
    const payload: Record<string, unknown> = {
      operationId: input.operationId,
      prompt: input.prompt,
    };
    if (input.model !== undefined) {
      payload.model = input.model;
    }
    if (input.project !== undefined) {
      payload.project = input.project;
    }
    if (input.reasoning !== undefined) {
      payload.reasoning = input.reasoning;
    }
    if (input.autoCompactTokens !== undefined) {
      payload.autoCompactTokens = input.autoCompactTokens;
    }
    if (input.images?.length) {
      payload.images = input.images;
    }
    if (input.mcpServers?.length) {
      payload.mcpServers = input.mcpServers;
    }
    if (input.providerId !== undefined) {
      payload.providerId = input.providerId;
    }
    if (input.roleId !== undefined) {
      payload.roleId = input.roleId;
    }
    if (input.profileId !== undefined) {
      payload.profileId = input.profileId;
    }
    if (input.projectId !== undefined) {
      payload.projectId = input.projectId;
    }
    if (input.agentId !== undefined) {
      payload.agentId = input.agentId;
    }
    if (input.memoryRefs !== undefined) {
      payload.memoryRefs = input.memoryRefs;
    }
    if (input.spawnSource !== undefined) {
      payload.spawnSource = input.spawnSource;
    }
    if (input.resumeSessionId !== undefined) {
      payload.resumeSessionId = input.resumeSessionId;
    }
    if (input.permissionMode !== undefined) {
      payload.permissionMode = input.permissionMode;
    }
    return this.requestJson<CoreThreadRun>(
      'POST',
      `/threads/${encodedThreadId}/runs`,
      payload,
      undefined,
      Math.max(this.timeoutMs, START_RUN_TIMEOUT_MS),
    );
  }

  /** `afterSeq`: only the events the caller has not seen. */
  async getRun(runId: string, afterSeq?: number): Promise<CoreThreadRun> {
    const encodedRunId = assertNonEmptyPathSegment(runId, 'runId');
    const query = afterSeq ? `?after=${Math.trunc(afterSeq)}` : '';
    return this.requestJson<CoreThreadRun>('GET', `/runs/${encodedRunId}${query}`);
  }

  async getRunSnapshot(runId: string): Promise<CoreRunSnapshot> {
    const encodedRunId = assertNonEmptyPathSegment(runId, 'runId');
    return this.requestJson<CoreRunSnapshot>('GET', `/runs/${encodedRunId}/snapshot`);
  }

  /** `byPerson` marks an explicit Stop, which also cancels the task the run was doing. */
  async cancelRun(runId: string, byPerson = false): Promise<CoreRunState> {
    const encodedRunId = assertNonEmptyPathSegment(runId, 'runId');
    return this.requestJson<CoreRunState>('POST', `/runs/${encodedRunId}/cancel${byPerson ? '?stop=person' : ''}`);
  }

  async createProfile(input: CoreCreateProfileInput): Promise<CoreProfile> {
    return this.requestJson<CoreProfile>('POST', '/profiles', input);
  }

  async listProfiles(): Promise<CoreProfile[]> {
    const response = await this.requestJson<CoreProfilesResponse>('GET', '/profiles');
    return response.profiles;
  }

  async getProfile(profileId: string): Promise<CoreProfile> {
    const encodedId = assertNonEmptyPathSegment(profileId, 'profileId');
    return this.requestJson<CoreProfile>('GET', `/profiles/${encodedId}`);
  }

  async updateProfile(profileId: string, input: CoreUpdateProfileInput): Promise<CoreProfile> {
    const encodedId = assertNonEmptyPathSegment(profileId, 'profileId');
    return this.requestJson<CoreProfile>('PUT', `/profiles/${encodedId}`, input);
  }

  async deprecateProfile(profileId: string): Promise<CoreProfile> {
    const encodedId = assertNonEmptyPathSegment(profileId, 'profileId');
    return this.requestJson<CoreProfile>('POST', `/profiles/${encodedId}/deprecate`);
  }

  async createRole(input: CoreCreateRoleInput): Promise<CoreRole> {
    return this.requestJson<CoreRole>('POST', '/roles', input);
  }

  async listRoles(): Promise<CoreRole[]> {
    const response = await this.requestJson<CoreRolesResponse>('GET', '/roles');
    return response.roles;
  }

  async getRole(roleId: string): Promise<CoreRole> {
    const encodedId = assertNonEmptyPathSegment(roleId, 'roleId');
    return this.requestJson<CoreRole>('GET', `/roles/${encodedId}`);
  }

  async updateRole(roleId: string, input: CoreUpdateRoleInput): Promise<CoreRole> {
    const encodedId = assertNonEmptyPathSegment(roleId, 'roleId');
    return this.requestJson<CoreRole>('PUT', `/roles/${encodedId}`, input);
  }

  async createProject(input: CoreCreateProjectInput): Promise<CoreProject> {
    return this.requestJson<CoreProject>('POST', '/projects', input);
  }

  async listProjects(): Promise<CoreProject[]> {
    const response = await this.requestJson<CoreProjectsResponse>('GET', '/projects');
    return response.projects;
  }

  async getProject(projectId: string): Promise<CoreProject> {
    const encodedId = assertNonEmptyPathSegment(projectId, 'projectId');
    return this.requestJson<CoreProject>('GET', `/projects/${encodedId}`);
  }

  async updateProject(projectId: string, input: CoreUpdateProjectInput): Promise<CoreProject> {
    const encodedId = assertNonEmptyPathSegment(projectId, 'projectId');
    return this.requestJson<CoreProject>('PUT', `/projects/${encodedId}`, input);
  }

  async getProjectIsolation(projectId: string): Promise<IsolationBoundary> {
    const encodedId = assertNonEmptyPathSegment(projectId, 'projectId');
    return this.requestJson<IsolationBoundary>('GET', `/projects/${encodedId}/isolation`);
  }

  async listProjectAuthorizations(projectId: string): Promise<CoreProjectAuthorization[]> {
    const encodedId = assertNonEmptyPathSegment(projectId, 'projectId');
    const response = await this.requestJson<CoreProjectAuthorizationsResponse>(
      'GET',
      `/projects/${encodedId}/authorizations`,
    );
    return response.authorizations;
  }

  async addProjectAuthorization(
    projectId: string,
    input: CoreAddProjectAuthorizationInput,
  ): Promise<CoreProjectAuthorization> {
    const encodedId = assertNonEmptyPathSegment(projectId, 'projectId');
    return this.requestJson<CoreProjectAuthorization>(
      'POST',
      `/projects/${encodedId}/authorizations`,
      input,
    );
  }

  async createAgent(input: CoreCreateAgentInput): Promise<CoreAgent> {
    return this.requestJson<CoreAgent>('POST', '/agents', input);
  }

  async listAgents(projectId?: string): Promise<CoreAgent[]> {
    const route = projectId !== undefined
      ? `/agents?projectId=${assertNonEmptyPathSegment(projectId, 'projectId')}`
      : '/agents';
    const response = await this.requestJson<CoreAgentsResponse>('GET', route);
    return response.agents;
  }

  async getAgent(agentId: string): Promise<CoreAgent> {
    const encodedId = assertNonEmptyPathSegment(agentId, 'agentId');
    return this.requestJson<CoreAgent>('GET', `/agents/${encodedId}`);
  }

  async updateAgent(agentId: string, input: CoreUpdateAgentInput): Promise<CoreAgent> {
    const encodedId = assertNonEmptyPathSegment(agentId, 'agentId');
    return this.requestJson<CoreAgent>('PUT', `/agents/${encodedId}`, input);
  }

  async listSessionLeases(): Promise<CoreSessionLease[]> {
    const response = await this.requestJson<CoreSessionLeasesResponse>('GET', '/session-leases');
    return response.leases;
  }

  async getThreadBackground(threadId: string): Promise<CoreThreadBackground> {
    return this.requestJson<CoreThreadBackground>(
      'GET', `/threads/${encodeURIComponent(threadId)}/background`,
    );
  }

  async getTask(taskId: string): Promise<ExternalAgentTask> {
    return (await this.requestJson<{ task: ExternalAgentTask }>('GET', `/a2a/tasks/${encodeURIComponent(taskId)}`)).task;
  }

  /** Cancels a managed task, and with it the questions it still has open. */
  async cancelTask(taskId: string): Promise<void> {
    await this.requestJson('POST', `/a2a/tasks/${encodeURIComponent(taskId)}/cancel`, {});
  }

  async stopBackgroundTask(sessionId: string, taskId: string): Promise<void> {
    await this.requestJson(
      'POST', `/provider-sessions/${encodeURIComponent(sessionId)}/tasks/${encodeURIComponent(taskId)}/stop`,
    );
  }

  async getEvents(cursor = 0): Promise<CoreCatchUpResponse> {
    if (!Number.isInteger(cursor) || cursor < 0) {
      throw new Error('Event cursor must be a non-negative integer.');
    }
    return this.requestJson<CoreCatchUpResponse>('GET', `/events?cursor=${cursor}`);
  }

  async spawnChild(
    parentThreadId: string,
    operationId: string,
    options?: CoreSpawnChildOptions,
  ): Promise<CoreThreadRun> {
    const encodedParent = assertNonEmptyPathSegment(parentThreadId, 'parentThreadId');
    const payload: Record<string, unknown> = { operationId };
    if (options?.roleId !== undefined) {
      payload.roleId = options.roleId;
    }
    if (options?.profileId !== undefined) {
      payload.profileId = options.profileId;
    }
    return this.requestJson<CoreThreadRun>(
      'POST',
      `/fixtures/threads/${encodedParent}/children`,
      payload,
    );
  }

  async advanceChild(parentThreadId: string, runId: string): Promise<CoreRunState> {
    const encodedParent = assertNonEmptyPathSegment(parentThreadId, 'parentThreadId');
    const encodedRun = assertNonEmptyPathSegment(runId, 'runId');
    return this.requestJson<CoreRunState>(
      'POST',
      `/fixtures/threads/${encodedParent}/children/${encodedRun}/advance`,
    );
  }

  async completeChild(
    parentThreadId: string,
    runId: string,
    operationId: string,
  ): Promise<CoreRunState> {
    const encodedParent = assertNonEmptyPathSegment(parentThreadId, 'parentThreadId');
    const encodedRun = assertNonEmptyPathSegment(runId, 'runId');
    return this.requestJson<CoreRunState>(
      'POST',
      `/fixtures/threads/${encodedParent}/children/${encodedRun}/complete`,
      { operationId },
    );
  }

  async listDeliveries(threadId: string): Promise<CoreDeliveryIntent[]> {
    const encodedThread = assertNonEmptyPathSegment(threadId, 'threadId');
    return this.requestJson<CoreDeliveryIntent[]>(
      'GET',
      `/fixtures/threads/${encodedThread}/deliveries`,
    );
  }

  async createInboxQuestion(
    threadId: string,
    input: CoreAskInboxInput,
  ): Promise<CoreInboxQuestion> {
    const encodedThread = assertNonEmptyPathSegment(threadId, 'threadId');
    return this.requestJson<CoreInboxQuestion>(
      'POST',
      `/fixtures/threads/${encodedThread}/inbox`,
      {
        operationId: input.operationId,
        question: input.question,
      },
    );
  }

  async listInboxQuestions(threadId: string): Promise<CoreInboxQuestion[]> {
    const encodedThread = assertNonEmptyPathSegment(threadId, 'threadId');
    return this.requestJson<CoreInboxQuestion[]>(
      'GET',
      `/fixtures/threads/${encodedThread}/inbox`,
    );
  }

  async answerInboxQuestion(
    threadId: string,
    externalId: string,
    input: CoreAnswerInboxInput,
  ): Promise<CoreInboxQuestion> {
    const encodedThread = assertNonEmptyPathSegment(threadId, 'threadId');
    const encodedId = assertNonEmptyPathSegment(externalId, 'externalId');
    return this.requestJson<CoreInboxQuestion>(
      'POST',
      `/fixtures/threads/${encodedThread}/inbox/${encodedId}/answer`,
      {
        operationId: input.operationId,
        expectedRevision: input.expectedRevision,
        answer: input.answer,
      },
    );
  }

  async readKnowledgeNote(notePath: string): Promise<CoreKnowledgeNote> {
    if (typeof notePath !== 'string' || notePath.trim().length === 0) {
      throw new Error('notePath must be a non-empty string.');
    }
    return this.requestJson<CoreKnowledgeNote>(
      'GET',
      `/knowledge/notes?path=${encodeURIComponent(notePath)}`,
    );
  }

  async writeKnowledgeNote(input: CoreWriteKnowledgeNoteInput): Promise<CoreKnowledgeNote> {
    if (typeof input.path !== 'string' || input.path.trim().length === 0) {
      throw new Error('note path must be a non-empty string.');
    }
    return this.requestJson<CoreKnowledgeNote>('PUT', '/knowledge/notes', {
      path: input.path,
      content: input.content,
      expectedRevision: input.expectedRevision,
    });
  }

  async importLegacyData(
    input: CoreMigrationImportInput,
  ): Promise<CoreMigrationImportSummary> {
    return this.requestJson<CoreMigrationImportSummary>('POST', '/migration/import', {
      threads: input.threads ?? [],
      inbox: input.inbox ?? [],
    });
  }

  async listServices(projectId: string): Promise<CoreServiceList> {
    const encoded = assertNonEmptyPathSegment(projectId, 'projectId');
    return this.requestJson<CoreServiceList>('GET', `/projects/${encoded}/services`);
  }

  async stopService(projectId: string, name: string): Promise<CoreServiceStop> {
    const project = assertNonEmptyPathSegment(projectId, 'projectId');
    const service = assertNonEmptyPathSegment(name, 'name');
    return this.requestJson<CoreServiceStop>('POST', `/projects/${project}/services/${service}/stop`);
  }

  async shutdown(): Promise<CoreHealthResponse> {
    return this.requestJson<CoreHealthResponse>('POST', '/admin/shutdown');
  }

  private async requestJson<T>(
    method: 'GET' | 'POST' | 'PUT' | 'DELETE',
    route: string,
    body?: unknown,
    extraHeaders?: Record<string, string>,
    timeoutMs = this.timeoutMs,
  ): Promise<T> {
    const headers = this.createAuthHeaders(
      body !== undefined ? { 'Content-Type': 'application/json', ...extraHeaders } : extraHeaders,
    );
    const signal = typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function'
      ? AbortSignal.timeout(timeoutMs)
      : undefined;

    let response: Response;
    let rawText: string;
    try {
      response = await this.fetchImpl(this.buildUrl(route), {
        method,
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal,
      });
      rawText = await response.text();
    } catch (error) {
      const detail = error instanceof Error ? this.sanitizeMessage(error.message) : 'Unknown network error';
      const message = `Core HTTP ${method} ${route} failed: ${detail}`;
      // Only this client's own time limit aborts the signal.
      throw signal?.aborted ? new CoreTimeoutError(message) : new Error(message);
    }

    let parsed: unknown = null;
    if (rawText.length > 0) {
      try {
        parsed = JSON.parse(rawText);
      } catch {
        parsed = null;
      }
    }

    if (!response.ok) {
      throw this.createHttpError(method, route, response.status, parsed, rawText);
    }

    if (parsed === null && response.status !== 204) {
      throw new CoreHttpError(
        `Core HTTP ${method} ${route} returned an empty or invalid JSON body.`,
        response.status,
      );
    }

    return parsed as T;
  }

  private createHttpError(
    method: string,
    route: string,
    status: number,
    parsed: unknown,
    rawText: string,
  ): CoreHttpError {
    if (status === 410 && isResyncRequiredBody(parsed)) {
      const safeReason = this.sanitizeMessage(parsed.reason);
      const safeResync: CoreResyncRequired = {
        ...parsed,
        reason: safeReason,
      };
      return new CoreHttpError(
        `Core event cursor requires resync (${safeReason}).`,
        status,
        { code: this.sanitizeMessage(parsed.error), resync: safeResync },
      );
    }

    if (status === 401) {
      return new CoreHttpError(
        `Core HTTP ${method} ${route} rejected authentication (401).`,
        status,
        { code: 'unauthorized' },
      );
    }

    if (parsed && typeof parsed === 'object') {
      const record = parsed as Record<string, unknown>;
      const code = typeof record.error === 'string' ? this.sanitizeMessage(record.error) : undefined;
      const serverMessage = typeof record.message === 'string'
        ? this.sanitizeMessage(record.message)
        : undefined;
      if (serverMessage) {
        return new CoreHttpError(
          `Core HTTP ${method} ${route} failed (${status}): ${serverMessage}`,
          status,
          { code },
        );
      }
      if (code) {
        return new CoreHttpError(
          `Core HTTP ${method} ${route} failed (${status}): ${code}`,
          status,
          { code },
        );
      }
    }

    const safeSnippet = rawText.trim().length > 0
      ? `: ${this.sanitizeMessage(rawText.trim().slice(0, 200))}`
      : '';
    return new CoreHttpError(
      `Core HTTP ${method} ${route} failed (${status})${safeSnippet}`,
      status,
    );
  }
}
