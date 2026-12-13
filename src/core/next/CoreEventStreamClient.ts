import {
  clearTimeout as clearNodeTimeout,
  setTimeout as setNodeTimeout,
} from 'node:timers';

import type {
  CoreDurableEvent,
  CoreHttpClient,
  CoreResyncRequired,
  CoreSnapshot,
} from './CoreHttpClient';
import { CoreHttpError, isResyncRequiredBody } from './CoreHttpClient';

export interface SseFrame {
  id?: string;
  event?: string;
  data: string;
}

export interface CoreStreamScheduler {
  setTimeout(callback: () => void, delayMs: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface CoreEventStreamCallbacks {
  onEvent: (event: CoreDurableEvent) => void;
  onResync?: (snapshot: CoreSnapshot, resync: CoreResyncRequired) => void;
  onConnected?: () => void;
  onDisconnect?: () => void;
  onError?: (error: Error) => void;
}

export interface CoreEventStreamOptions {
  autoReconnect?: boolean;
  reconnectDelayMs?: number;
  maxResyncAttempts?: number;
  scheduler?: CoreStreamScheduler;
}

const DEFAULT_RECONNECT_DELAY_MS = 150;
const DEFAULT_MAX_RESYNC_ATTEMPTS = 3;

function createDefaultScheduler(): CoreStreamScheduler {
  if (typeof window !== 'undefined' && typeof window.setTimeout === 'function') {
    return {
      setTimeout: (callback, delayMs) => window.setTimeout(callback, delayMs),
      clearTimeout: (handle) => window.clearTimeout(handle as number),
    };
  }
  return {
    setTimeout: (callback, delayMs) => setNodeTimeout(callback, delayMs),
    clearTimeout: (handle) => clearNodeTimeout(handle as ReturnType<typeof setNodeTimeout>),
  };
}

export class SseFrameParser {
  private buffer = '';
  private currentId: string | undefined;
  private currentEvent: string | undefined;
  private dataLines: string[] = [];

  push(chunk: string): SseFrame[] {
    if (!chunk) {
      return [];
    }
    this.buffer += chunk;
    const frames: SseFrame[] = [];

    let lineStart = 0;
    for (let i = 0; i < this.buffer.length; i += 1) {
      const ch = this.buffer[i];
      if (ch === '\n' || ch === '\r') {
        if (ch === '\r' && i + 1 === this.buffer.length) {
          // Wait for the next chunk in case this is a split \r\n pair.
          break;
        }
        const line = this.buffer.slice(lineStart, i);
        if (ch === '\r' && this.buffer[i + 1] === '\n') {
          i += 1;
        }
        lineStart = i + 1;
        const frame = this.processLine(line);
        if (frame) {
          frames.push(frame);
        }
      }
    }

    if (lineStart > 0) {
      this.buffer = this.buffer.slice(lineStart);
    }
    return frames;
  }

  flush(): SseFrame[] {
    const frames: SseFrame[] = [];
    if (this.buffer.length > 0) {
      const remaining = this.buffer.endsWith('\r') ? this.buffer.slice(0, -1) : this.buffer;
      this.buffer = '';
      const frame = this.processLine(remaining);
      if (frame) {
        frames.push(frame);
      }
    }
    const trailing = this.dispatchFrame();
    if (trailing) {
      frames.push(trailing);
    }
    return frames;
  }

  private processLine(line: string): SseFrame | null {
    if (line.length === 0) {
      return this.dispatchFrame();
    }
    if (line.startsWith(':')) {
      return null;
    }

    const colonIndex = line.indexOf(':');
    const field = colonIndex === -1 ? line : line.slice(0, colonIndex);
    let value = colonIndex === -1 ? '' : line.slice(colonIndex + 1);
    if (value.startsWith(' ')) {
      value = value.slice(1);
    }

    if (field === 'id') {
      if (!value.includes('\0')) {
        this.currentId = value;
      }
    } else if (field === 'event') {
      this.currentEvent = value;
    } else if (field === 'data') {
      this.dataLines.push(value);
    }
    return null;
  }

  private dispatchFrame(): SseFrame | null {
    if (this.dataLines.length === 0) {
      this.currentEvent = undefined;
      return null;
    }
    const frame: SseFrame = {
      id: this.currentId,
      event: this.currentEvent,
      data: this.dataLines.join('\n'),
    };
    this.currentEvent = undefined;
    this.dataLines = [];
    return frame;
  }
}

function parseDurableEvent(frame: SseFrame): CoreDurableEvent | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(frame.data);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== 'object') {
    return null;
  }
  const record = parsed as Record<string, unknown>;
  const seqFromPayload = typeof record.seq === 'number' ? record.seq : undefined;
  const seqFromId = frame.id !== undefined ? Number(frame.id) : undefined;
  const seq = seqFromPayload ?? (seqFromId !== undefined && Number.isInteger(seqFromId) ? seqFromId : undefined);

  if (
    seq === undefined
    || !Number.isInteger(seq)
    || seq < 0
    || typeof record.eventType !== 'string'
    || typeof record.threadId !== 'string'
    || typeof record.runId !== 'string'
    || typeof record.createdAtMs !== 'number'
  ) {
    return null;
  }

  const payload = record.payload && typeof record.payload === 'object' && !Array.isArray(record.payload)
    ? (record.payload as Record<string, unknown>)
    : {};

  return {
    seq,
    eventType: record.eventType,
    threadId: record.threadId,
    runId: record.runId,
    payload,
    createdAtMs: record.createdAtMs,
  };
}

export class CoreEventStreamClient {
  private readonly httpClient: CoreHttpClient;
  private readonly callbacks: CoreEventStreamCallbacks;
  private readonly autoReconnect: boolean;
  private readonly reconnectDelayMs: number;
  private readonly maxResyncAttempts: number;
  private readonly scheduler: CoreStreamScheduler;

  private lastSeq = 0;
  private stopped = true;
  private activeController: AbortController | null = null;
  private activeReader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  private reconnectTimer: unknown = null;
  private generation = 0;

  constructor(
    httpClient: CoreHttpClient,
    callbacks: CoreEventStreamCallbacks,
    options?: CoreEventStreamOptions,
  ) {
    this.httpClient = httpClient;
    this.callbacks = callbacks;
    this.autoReconnect = options?.autoReconnect ?? false;
    this.reconnectDelayMs = options?.reconnectDelayMs ?? DEFAULT_RECONNECT_DELAY_MS;
    this.maxResyncAttempts = options?.maxResyncAttempts ?? DEFAULT_MAX_RESYNC_ATTEMPTS;
    this.scheduler = options?.scheduler ?? createDefaultScheduler();
  }

  getLastSeq(): number {
    return this.lastSeq;
  }

  isActive(): boolean {
    return !this.stopped;
  }

  async start(cursor: number): Promise<void> {
    if (!Number.isInteger(cursor) || cursor < 0) {
      throw new Error('SSE cursor must be a non-negative integer.');
    }

    this.stop();
    this.stopped = false;
    this.lastSeq = cursor;
    const generation = ++this.generation;

    const controller = new AbortController();
    this.activeController = controller;

    const reader = await this.openStreamWithResync(controller.signal, generation);
    if (this.stopped || generation !== this.generation) {
      await reader.cancel().catch(() => undefined);
      return;
    }

    this.callbacks.onConnected?.();
    void this.pump(reader, controller, generation);
  }

  stop(): void {
    this.stopped = true;
    this.generation += 1;
    if (this.reconnectTimer !== null) {
      this.scheduler.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    if (this.activeController) {
      this.activeController.abort();
      this.activeController = null;
    }
    if (this.activeReader) {
      const reader = this.activeReader;
      this.activeReader = null;
      void reader.cancel().catch(() => undefined);
    }
  }

  private async openStreamWithResync(
    signal: AbortSignal,
    generation: number,
  ): Promise<ReadableStreamDefaultReader<Uint8Array>> {
    for (let attempt = 0; attempt <= this.maxResyncAttempts; attempt += 1) {
      const response = await this.httpClient.openStream(`/events/stream?cursor=${this.lastSeq}`, {
        signal,
      });

      if (response.status === 410) {
        const rawText = await response.text();
        let parsed: unknown = null;
        try {
          parsed = rawText ? JSON.parse(rawText) : null;
        } catch {
          parsed = null;
        }
        if (!isResyncRequiredBody(parsed)) {
          throw new CoreHttpError('Core event stream returned 410 without a valid resync payload.', 410);
        }
        if (attempt === this.maxResyncAttempts) {
          throw new CoreHttpError(
            `Core event stream exceeded maximum resync attempts (${parsed.reason}).`,
            410,
            { code: parsed.error, resync: parsed },
          );
        }
        const snapshot = await this.httpClient.getSnapshot();
        if (this.stopped || generation !== this.generation) {
          throw new Error('Core event stream was stopped during resync.');
        }
        this.lastSeq = snapshot.watermark;
        this.callbacks.onResync?.(snapshot, parsed);
        continue;
      }

      if (response.status === 401) {
        await response.body?.cancel().catch(() => undefined);
        throw new CoreHttpError('Core event stream rejected authentication (401).', 401, {
          code: 'unauthorized',
        });
      }

      if (!response.ok) {
        const rawText = await response.text().catch(() => '');
        const detail = rawText.trim().length > 0
          ? `: ${this.httpClient.sanitizeMessage(rawText.trim().slice(0, 200))}`
          : '';
        throw new CoreHttpError(
          `Core event stream failed (${response.status})${detail}`,
          response.status,
        );
      }

      if (!response.body) {
        throw new Error('Core event stream response did not include a readable body.');
      }

      return response.body.getReader();
    }

    throw new Error('Core event stream could not be established.');
  }

  private async pump(
    reader: ReadableStreamDefaultReader<Uint8Array>,
    controller: AbortController,
    generation: number,
  ): Promise<void> {
    this.activeReader = reader;
    const decoder = new TextDecoder('utf-8');
    const parser = new SseFrameParser();
    let streamError: Error | null = null;

    try {
      while (!this.stopped && !controller.signal.aborted && generation === this.generation) {
        const result = await reader.read();
        if (result.done) {
          break;
        }
        const text = decoder.decode(result.value, { stream: true });
        this.emitFrames(parser.push(text));
      }
      if (!this.stopped && !controller.signal.aborted && generation === this.generation) {
        const tail = decoder.decode();
        if (tail) {
          this.emitFrames(parser.push(tail));
        }
        this.emitFrames(parser.flush());
      }
    } catch (error) {
      if (!this.stopped && !controller.signal.aborted && generation === this.generation) {
        const message = error instanceof Error
          ? this.httpClient.sanitizeMessage(error.message)
          : 'Core event stream read error.';
        streamError = new Error(message);
      }
    } finally {
      if (this.activeReader === reader) {
        this.activeReader = null;
      }
      await reader.cancel().catch(() => undefined);
      try {
        reader.releaseLock();
      } catch {
        // Ignore if already released.
      }
    }

    if (this.stopped || controller.signal.aborted || generation !== this.generation) {
      return;
    }

    if (this.activeController === controller) {
      this.activeController = null;
    }

    if (streamError) {
      this.callbacks.onError?.(streamError);
    }
    this.callbacks.onDisconnect?.();

    if (this.autoReconnect) {
      this.scheduleReconnect(generation);
    }
  }

  private emitFrames(frames: SseFrame[]): void {
    for (const frame of frames) {
      const event = parseDurableEvent(frame);
      if (!event) {
        continue;
      }
      if (event.seq <= this.lastSeq) {
        continue;
      }
      this.lastSeq = event.seq;
      this.callbacks.onEvent(event);
    }
  }

  private scheduleReconnect(generation: number): void {
    if (this.stopped || generation !== this.generation) {
      return;
    }
    this.reconnectTimer = this.scheduler.setTimeout(() => {
      this.reconnectTimer = null;
      if (this.stopped || generation !== this.generation) {
        return;
      }
      void this.reconnectInPlace(generation);
    }, this.reconnectDelayMs);
  }

  private async reconnectInPlace(generation: number): Promise<void> {
    if (this.stopped || generation !== this.generation) {
      return;
    }
    const controller = new AbortController();
    this.activeController = controller;
    try {
      const reader = await this.openStreamWithResync(controller.signal, generation);
      if (this.stopped || generation !== this.generation) {
        await reader.cancel().catch(() => undefined);
        return;
      }
      this.callbacks.onConnected?.();
      void this.pump(reader, controller, generation);
    } catch (error) {
      if (this.stopped || generation !== this.generation) {
        return;
      }
      if (this.activeController === controller) {
        this.activeController = null;
      }
      const err = error instanceof Error
        ? new Error(this.httpClient.sanitizeMessage(error.message))
        : new Error('Core event stream reconnect failed.');
      this.callbacks.onError?.(err);
      if (error instanceof CoreHttpError && (error.status === 401 || error.status === 403)) {
        return;
      }
      if (this.autoReconnect) {
        this.scheduleReconnect(generation);
      }
    }
  }
}
