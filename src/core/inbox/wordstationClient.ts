import * as http from 'node:http';
import * as https from 'node:https';

import { redactWordstationSecret } from './wordstationProtocol';

export interface WordstationHttpSuccess<T> {
  readonly ok: true;
  readonly status: number;
  readonly data: T;
}

export interface WordstationHttpFailure {
  readonly ok: false;
  readonly status: number;
  readonly code: string;
  readonly message: string;
  /** True for network failures, timeouts, and 5xx responses. */
  readonly retryable: boolean;
}

export type WordstationHttpResult<T> = WordstationHttpSuccess<T> | WordstationHttpFailure;

export interface WordstationHttpClientOptions {
  readonly baseUrl: string;
  readonly token: string;
  readonly timeoutMs?: number;
}

export interface WordstationRequestOptions {
  readonly idempotencyKey?: string;
  readonly body?: unknown;
  readonly timeoutMs?: number;
}

const DEFAULT_TIMEOUT_MS = 10_000;

export type WordstationUrlValidation =
  | { readonly ok: true; readonly url: URL }
  | { readonly ok: false; readonly code: 'INVALID_URL' | 'INSECURE_URL'; readonly message: string };

export function isLoopbackHostname(hostname: string): boolean {
  const normalized = hostname.trim().toLowerCase();
  return normalized === 'localhost'
    || normalized === '127.0.0.1'
    || normalized === '::1'
    || normalized === '[::1]';
}

/**
 * Validates a wordstation base URL (fail-closed).
 *
 * Plaintext `http:` is permitted ONLY for loopback hosts (`localhost`, `127.0.0.1`, `[::1]`).
 * Any non-loopback host (including Tailscale or LAN addresses) MUST use `https:`.
 * Embedded credentials (`user:pass@`), query strings (`?...`), and fragments (`#...`)
 * are rejected.
 */
export function validateWordstationBaseUrl(rawUrl: string): WordstationUrlValidation {
  const trimmed = rawUrl.trim();
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return {
      ok: false,
      code: 'INVALID_URL',
      message: 'Invalid wordstation server URL.',
    };
  }

  if (url.username || url.password) {
    return {
      ok: false,
      code: 'INVALID_URL',
      message: 'Wordstation server URL must not contain embedded credentials.',
    };
  }

  if (url.search || url.hash || trimmed.includes('?') || trimmed.includes('#')) {
    return {
      ok: false,
      code: 'INVALID_URL',
      message: 'Wordstation server URL must not contain query parameters or fragments.',
    };
  }

  if (url.protocol === 'https:') {
    return { ok: true, url };
  }
  if (url.protocol === 'http:') {
    if (isLoopbackHostname(url.hostname)) {
      return { ok: true, url };
    }
    return {
      ok: false,
      code: 'INSECURE_URL',
      message: 'Plaintext HTTP is only allowed for loopback hosts (localhost, 127.0.0.1, [::1]). Use HTTPS for remote hosts.',
    };
  }
  return {
    ok: false,
    code: 'INVALID_URL',
    message: 'Wordstation server URL must use https:// (or http:// for loopback only).',
  };
}

function normalizeBaseUrl(raw: string): string {
  return raw.trim().replace(/\/+$/, '');
}

/**
 * Strips any embedded URL credentials (`user:pass@`), query strings (`?...`),
 * and fragments (`#...`) so a base URL is safe to display in UI banners,
 * settings descriptions, and error statuses.
 */
export function sanitizeWordstationDisplayUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  try {
    const url = new URL(trimmed);
    url.username = '';
    url.password = '';
    url.search = '';
    url.hash = '';
    return url.toString().replace(/\/+$/, '');
  } catch {
    return trimmed
      .replace(/[?#][\s\S]*$/, '')
      .replace(/(:\/\/)([^/\s?#@]+)@/g, '$1[REDACTED]@')
      .replace(/\/+$/, '');
  }
}

function parseApiError(rawBody: string, status: number, token: string): { code: string; message: string } {
  try {
    const parsed: unknown = JSON.parse(rawBody);
    if (parsed && typeof parsed === 'object' && 'error' in parsed) {
      const errObj = (parsed as { error?: unknown }).error;
      if (errObj && typeof errObj === 'object') {
        const record = errObj as Record<string, unknown>;
        const code = typeof record.code === 'string' ? record.code : `HTTP_${status}`;
        const message = typeof record.message === 'string' ? record.message : `HTTP ${status}`;
        return { code, message: redactWordstationSecret(message, token) };
      }
    }
  } catch {
    // Non-JSON error body
  }
  return { code: `HTTP_${status}`, message: `HTTP ${status}` };
}

/**
 * Minimal Node `http`/`https` JSON client for the wordstation API.
 *
 * Uses `Authorization: Bearer <token>` on every request and redacts the token
 * from any error string it returns.
 */
export class WordstationHttpClient {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly timeoutMs: number;

  constructor(options: WordstationHttpClientOptions) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token;
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  }

  async request<T>(
    method: 'GET' | 'POST',
    path: string,
    options: WordstationRequestOptions = {},
  ): Promise<WordstationHttpResult<T>> {
    const validatedBase = validateWordstationBaseUrl(this.baseUrl);
    if (!validatedBase.ok) {
      return {
        ok: false,
        status: 0,
        code: validatedBase.code,
        message: validatedBase.message,
        retryable: false,
      };
    }
    let url: URL;
    try {
      url = new URL(`${this.baseUrl}${path}`);
    } catch {
      return {
        ok: false,
        status: 0,
        code: 'INVALID_URL',
        message: 'Invalid wordstation server URL.',
        retryable: false,
      };
    }

    const payload = options.body !== undefined ? JSON.stringify(options.body) : undefined;
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (this.token.length > 0) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    if (options.idempotencyKey) {
      headers['Idempotency-Key'] = options.idempotencyKey;
    }
    if (payload !== undefined) {
      headers['Content-Type'] = 'application/json; charset=utf-8';
      headers['Content-Length'] = String(Buffer.byteLength(payload, 'utf8'));
    }

    const transport = url.protocol === 'https:' ? https : http;
    const timeoutMs = options.timeoutMs ?? this.timeoutMs;

    return new Promise<WordstationHttpResult<T>>(resolve => {
      let settled = false;
      const finish = (result: WordstationHttpResult<T>): void => {
        if (settled) return;
        settled = true;
        resolve(result);
      };

      const req = transport.request(
        url,
        {
          method,
          headers,
          timeout: timeoutMs,
        },
        res => {
          const chunks: Buffer[] = [];
          res.on('data', (chunk: Buffer | string) => {
            chunks.push(typeof chunk === 'string' ? Buffer.from(chunk, 'utf8') : chunk);
          });
          res.on('end', () => {
            const status = res.statusCode ?? 0;
            const raw = Buffer.concat(chunks).toString('utf8');
            if (status >= 200 && status < 300) {
              try {
                const data = (raw.length > 0 ? JSON.parse(raw) : undefined) as T;
                finish({ ok: true, status, data });
              } catch {
                finish({
                  ok: false,
                  status,
                  code: 'INVALID_JSON',
                  message: 'Wordstation returned invalid JSON.',
                  retryable: false,
                });
              }
              return;
            }
            const parsed = parseApiError(raw, status, this.token);
            finish({
              ok: false,
              status,
              code: parsed.code,
              message: parsed.message,
              retryable: status >= 500 || status === 429,
            });
          });
          res.on('error', error => {
            finish({
              ok: false,
              status: 0,
              code: 'NETWORK_ERROR',
              message: redactWordstationSecret(error instanceof Error ? error.message : String(error), this.token),
              retryable: true,
            });
          });
        },
      );

      req.on('timeout', () => {
        req.destroy(new Error('Request timed out'));
      });

      req.on('error', error => {
        finish({
          ok: false,
          status: 0,
          code: 'NETWORK_ERROR',
          message: redactWordstationSecret(error instanceof Error ? error.message : String(error), this.token),
          retryable: true,
        });
      });

      if (payload !== undefined) {
        req.write(payload);
      }
      req.end();
    });
  }
}

export interface WordstationSseMessage {
  readonly id?: string;
  readonly event: string;
  readonly data: string;
}

export interface WordstationSseDisconnectReason {
  readonly code?: string;
  readonly message?: string;
}

export interface WordstationSseClientOptions {
  readonly baseUrl: string;
  readonly token: string;
  readonly adapter: string;
  readonly initialReconnectMs?: number;
  readonly maxReconnectMs?: number;
  readonly onEvent: (message: WordstationSseMessage) => void;
  readonly onDisconnect?: (reason?: WordstationSseDisconnectReason) => void;
}

const DEFAULT_INITIAL_RECONNECT_MS = 1_000;
const DEFAULT_MAX_RECONNECT_MS = 30_000;

/**
 * Reconnecting SSE subscriber for `GET /api/v1/events?adapter=grimoire`.
 *
 * Uses `Authorization: Bearer <token>`, `Last-Event-ID`, and `lastInstanceId`.
 * Reconnects with exponential backoff on disconnect and releases all sockets
 * and timers on `dispose()`.
 */
export class WordstationSseClient {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly adapter: string;
  private readonly initialReconnectMs: number;
  private readonly maxReconnectMs: number;
  private readonly onEvent: (message: WordstationSseMessage) => void;
  private readonly onDisconnect?: (reason?: WordstationSseDisconnectReason) => void;

  private activeReq: http.ClientRequest | null = null;
  private activeRes: http.IncomingMessage | null = null;
  private reconnectTimer: number | null = null;
  private reconnectDelayMs: number;
  private lastEventId: string | null = null;
  private lastInstanceId: string | null = null;
  private disposed = false;

  constructor(options: WordstationSseClientOptions) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token;
    this.adapter = options.adapter;
    this.initialReconnectMs = options.initialReconnectMs ?? DEFAULT_INITIAL_RECONNECT_MS;
    this.maxReconnectMs = options.maxReconnectMs ?? DEFAULT_MAX_RECONNECT_MS;
    this.reconnectDelayMs = this.initialReconnectMs;
    this.onEvent = options.onEvent;
    this.onDisconnect = options.onDisconnect;
  }

  start(): void {
    if (this.disposed) return;
    this.connect();
  }

  /** Cancels any pending backoff timer and reconnects immediately if not currently connected. */
  reconnectNow(): void {
    if (this.disposed) return;
    if (this.activeRes) return;
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.reconnectDelayMs = this.initialReconnectMs;
    this.connect();
  }

  setLastInstanceId(instanceId: string): void {
    this.lastInstanceId = instanceId;
  }

  setLastEventId(eventId: string): void {
    this.lastEventId = eventId;
  }

  dispose(): void {
    this.disposed = true;
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    this.teardownActive();
  }

  private teardownActive(): void {
    if (this.activeRes) {
      this.activeRes.removeAllListeners();
      // Destroying can still report a socket error, which unheard would be thrown.
      this.activeRes.on('error', () => {});
      this.activeRes.destroy();
      this.activeRes = null;
    }
    if (this.activeReq) {
      this.activeReq.removeAllListeners();
      this.activeReq.on('error', () => {});
      this.activeReq.destroy();
      this.activeReq = null;
    }
  }

  private connect(): void {
    if (this.disposed) return;
    this.teardownActive();

    const validatedBase = validateWordstationBaseUrl(this.baseUrl);
    if (!validatedBase.ok) {
      return;
    }
    const params = new URLSearchParams({ adapter: this.adapter });
    if (this.lastInstanceId) {
      params.set('lastInstanceId', this.lastInstanceId);
    }
    let url: URL;
    try {
      url = new URL(`${this.baseUrl}/api/v1/events?${params.toString()}`);
    } catch {
      return;
    }

    const headers: Record<string, string> = {
      Accept: 'text/event-stream',
      'Cache-Control': 'no-cache',
    };
    if (this.token.length > 0) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    if (this.lastEventId !== null) {
      headers['Last-Event-ID'] = this.lastEventId;
    }

    const transport = url.protocol === 'https:' ? https : http;
    const req = transport.request(url, { method: 'GET', headers }, res => {
      if (this.disposed) {
        res.destroy();
        return;
      }
      const status = res.statusCode ?? 0;
      if (status !== 200) {
        res.resume();
        const message = status === 401 || status === 403
          ? `Authentication failed (HTTP ${status})`
          : `Event stream failed (HTTP ${status})`;
        this.handleDisconnect({ code: `HTTP_${status}`, message });
        return;
      }

      this.activeRes = res;
      this.reconnectDelayMs = this.initialReconnectMs;

      let buffer = '';
      let eventType = 'message';
      let eventId: string | undefined;
      let dataLines: string[] = [];

      const flushFrame = (): void => {
        if (dataLines.length === 0) {
          eventType = 'message';
          eventId = undefined;
          return;
        }
        const data = dataLines.join('\n');
        const id = eventId;
        const event = eventType;
        eventType = 'message';
        eventId = undefined;
        dataLines = [];

        if (id !== undefined && id.length > 0) {
          this.lastEventId = id;
        }
        try {
          this.onEvent({ ...(id !== undefined ? { id } : {}), event, data });
        } catch {
          // A listener error must not tear down the SSE stream.
        }
      };

      res.setEncoding('utf8');
      res.on('data', (chunk: string) => {
        if (this.disposed) return;
        buffer += chunk;
        for (;;) {
          const newlineIndex = buffer.indexOf('\n');
          if (newlineIndex < 0) break;
          let line = buffer.slice(0, newlineIndex);
          buffer = buffer.slice(newlineIndex + 1);
          if (line.endsWith('\r')) {
            line = line.slice(0, -1);
          }
          if (line.length === 0) {
            flushFrame();
            continue;
          }
          if (line.startsWith(':')) {
            // Comment / heartbeat (`: ping`)
            continue;
          }
          const colonIndex = line.indexOf(':');
          const field = colonIndex >= 0 ? line.slice(0, colonIndex) : line;
          let value = colonIndex >= 0 ? line.slice(colonIndex + 1) : '';
          if (value.startsWith(' ')) {
            value = value.slice(1);
          }
          if (field === 'event') {
            eventType = value;
          } else if (field === 'id') {
            eventId = value;
          } else if (field === 'data') {
            dataLines.push(value);
          }
        }
      });

      res.on('end', () => {
        this.handleDisconnect({ code: 'SSE_CLOSED', message: 'Event stream disconnected.' });
      });

      res.on('error', error => {
        this.handleDisconnect({
          code: 'SSE_ERROR',
          message: redactWordstationSecret(error instanceof Error ? error.message : String(error), this.token),
        });
      });
    });

    this.activeReq = req;
    req.on('error', error => {
      this.handleDisconnect({
        code: 'NETWORK_ERROR',
        message: redactWordstationSecret(error instanceof Error ? error.message : String(error), this.token),
      });
    });
    req.end();
  }

  private handleDisconnect(reason?: WordstationSseDisconnectReason): void {
    if (this.disposed) return;
    this.teardownActive();
    try {
      this.onDisconnect?.(reason);
    } catch {
      // ignore
    }
    if (this.reconnectTimer !== null) return;
    const delay = this.reconnectDelayMs;
    this.reconnectDelayMs = Math.min(this.reconnectDelayMs * 2, this.maxReconnectMs);
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      this.connect();
    }, delay);
  }
}

export type WordstationConnectionTestResult =
  | { readonly ok: true; readonly targetUrl: string }
  | { readonly ok: false; readonly targetUrl: string; readonly code: string; readonly message: string };

/**
 * Verifies connectivity and adapter token authentication against a wordstation server.
 *
 * Uses `GET /api/v1/items?sourceSystem=grimoire&limit=1` so both reachability and
 * Bearer authentication are checked. Never leaks the token in the returned message.
 */
export async function testWordstationConnection(
  options: WordstationHttpClientOptions,
): Promise<WordstationConnectionTestResult> {
  const targetUrl = sanitizeWordstationDisplayUrl(options.baseUrl);
  const client = new WordstationHttpClient(options);
  const res = await client.request<unknown>('GET', '/api/v1/items?sourceSystem=grimoire&limit=1');
  if (res.ok) {
    return { ok: true, targetUrl };
  }
  return {
    ok: false,
    targetUrl,
    code: res.code,
    message: redactWordstationSecret(res.message, options.token),
  };
}
