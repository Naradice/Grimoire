import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';

import { CoreClientSession } from '@/core/next';
import { CoreEventStreamClient, SseFrameParser } from '@/core/next/CoreEventStreamClient';
import type { CoreDurableEvent, CoreSnapshot } from '@/core/next/CoreHttpClient';
import {
  CoreHttpClient,
  CoreHttpError,
  CoreTimeoutError,
  validateCoreToken,
  validateLoopbackBaseUrl,
} from '@/core/next/CoreHttpClient';

const TEST_TOKEN = '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef';

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

function createControlledSseResponse(options?: {
  onCancel?: () => void;
}): {
  response: Response;
  push: (chunk: string) => void;
  close: () => void;
} {
  const encoder = new TextEncoder();
  let controllerRef: ReadableStreamDefaultController<Uint8Array> | null = null;
  let closed = false;

  const stream = new ReadableStream<Uint8Array>({
    start(controller) {
      controllerRef = controller;
    },
    cancel() {
      closed = true;
      options?.onCancel?.();
    },
  });

  const response = new Response(stream, {
    status: 200,
    headers: { 'Content-Type': 'text/event-stream' },
  });

  return {
    response,
    push(chunk: string) {
      if (!closed && controllerRef) {
        controllerRef.enqueue(encoder.encode(chunk));
      }
    },
    close() {
      if (!closed && controllerRef) {
        closed = true;
        controllerRef.close();
      }
    },
  };
}

function formatSseEvent(event: CoreDurableEvent): string {
  return `id: ${event.seq}\nevent: ${event.eventType}\ndata: ${JSON.stringify(event)}\n\n`;
}

async function flushMicrotasks(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 10));
}

describe('CoreHttpClient validation and authentication', () => {
  it('accepts explicit IPv4 and IPv6 loopback HTTP origins', () => {
    expect(validateLoopbackBaseUrl('http://127.0.0.1:49157')).toBe('http://127.0.0.1:49157');
    expect(validateLoopbackBaseUrl('http://127.0.0.1:49157/')).toBe('http://127.0.0.1:49157');
    expect(validateLoopbackBaseUrl('http://[::1]:49157')).toBe('http://[::1]:49157');
    expect(validateLoopbackBaseUrl('http://[::1]:49157/')).toBe('http://[::1]:49157');
  });

  it.each([
    'https://127.0.0.1:49157',
    'http://localhost:49157',
    'http://0.0.0.0:49157',
    'http://127.0.0.2:49157',
    'http://example.com:49157',
    'http://user:pass@127.0.0.1:49157',
    'http://127.0.0.1:49157?cursor=0',
    'http://127.0.0.1:49157#fragment',
    'http://127.0.0.1:49157/api',
    'http://127.0.0.1',
    'http://127.0.0.1:0',
    'http://127.0.0.1:65536',
    'http://127.0.0.1:08080',
    'ws://127.0.0.1:49157',
  ])('rejects invalid baseUrl: %s', (invalidUrl) => {
    expect(() => validateLoopbackBaseUrl(invalidUrl)).toThrow();
    expect(() => new CoreHttpClient({ baseUrl: invalidUrl, token: TEST_TOKEN })).toThrow();
  });

  it('rejects empty or whitespace tokens', () => {
    expect(() => validateCoreToken('')).toThrow();
    expect(() => validateCoreToken('token with spaces')).toThrow();
    expect(() => validateCoreToken('token\nnewline')).toThrow();
  });

  it('attaches Bearer auth header to every API request and handles typed endpoints', async () => {
    const calls: Array<{ url: string; method: string; auth: string | null; body: string | null }> = [];
    const fetchMock: typeof fetch = jest.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const headers = new Headers(init?.headers);
      const method = init?.method ?? 'GET';
      calls.push({
        url,
        method,
        auth: headers.get('Authorization'),
        body: typeof init?.body === 'string' ? init.body : null,
      });

      if (url.endsWith('/health/live')) return jsonResponse({ status: 'live' });
      if (url.endsWith('/health/ready')) return jsonResponse({ status: 'ready' });
      if (url.endsWith('/snapshot')) {
        return jsonResponse({ threads: [], runs: [], watermark: 0, minRetainedSeq: 0 });
      }
      if (url.endsWith('/threads') && method === 'POST') {
        return jsonResponse({ id: 'thread-1' }, 201);
      }
      if (url.endsWith('/threads/thread-1/runs') && method === 'POST') {
        return jsonResponse({
          thread: { id: 'thread-1' },
          run: { id: 'run-1', threadId: 'thread-1', providerId: 'acp-synthetic' },
          status: 'queued',
        }, 201);
      }
      if (url.endsWith('/runs/run-1') && method === 'GET') {
        return jsonResponse({
          thread: { id: 'thread-1' },
          run: { id: 'run-1', threadId: 'thread-1', providerId: 'acp-synthetic' },
          status: 'running',
        });
      }
      if (url.endsWith('/runs/run-1/cancel') && method === 'POST') {
        return jsonResponse({ id: 'run-1', threadId: 'thread-1', status: 'cancelled' });
      }
      if (url.includes('/events?cursor=2')) {
        return jsonResponse({ events: [], watermark: 2, minRetainedSeq: 1 });
      }
      if (url.endsWith('/admin/shutdown') && method === 'POST') {
        return jsonResponse({ status: 'shutting_down' });
      }
      return new Response(null, { status: 404 });
    });

    const client = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });

    expect(await client.healthLive()).toEqual({ status: 'live' });
    expect(await client.healthReady()).toEqual({ status: 'ready' });
    expect(await client.getSnapshot()).toEqual({
      threads: [],
      runs: [],
      watermark: 0,
      minRetainedSeq: 0,
    });
    expect(await client.createThread({ threadId: 'thread-1' })).toEqual({ id: 'thread-1' });
    expect(await client.startRun('thread-1', {
      operationId: 'op-1',
      providerId: 'acp-synthetic',
      prompt: 'hello',
    })).toMatchObject({ run: { id: 'run-1' }, status: 'queued' });
    expect(await client.getRun('run-1')).toMatchObject({ status: 'running' });
    expect(await client.cancelRun('run-1')).toMatchObject({ status: 'cancelled' });
    expect(await client.getEvents(2)).toEqual({ events: [], watermark: 2, minRetainedSeq: 1 });
    expect(await client.shutdown()).toEqual({ status: 'shutting_down' });

    expect(calls).toHaveLength(9);
    for (const call of calls) {
      expect(call.auth).toBe(`Bearer ${TEST_TOKEN}`);
    }
  });

  it('rejects 401 and never leaks the Bearer token in error messages', async () => {
    const fetch401: typeof fetch = jest.fn(async () => new Response(`denied for ${TEST_TOKEN}`, { status: 401 }));
    const client401 = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetch401,
    });

    let err401: unknown;
    try {
      await client401.healthReady();
    } catch (error) {
      err401 = error;
    }
    expect(err401).toBeInstanceOf(CoreHttpError);
    expect((err401 as CoreHttpError).status).toBe(401);
    expect((err401 as CoreHttpError).code).toBe('unauthorized');
    expect((err401 as CoreHttpError).message).not.toContain(TEST_TOKEN);

    const fetchLeakingError: typeof fetch = jest.fn(async () => {
      throw new Error(`connect failed with Authorization: Bearer ${TEST_TOKEN}`);
    });
    const clientNetworkErr = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchLeakingError,
    });

    let errNetwork: unknown;
    try {
      await clientNetworkErr.healthLive();
    } catch (error) {
      errNetwork = error;
    }
    expect(errNetwork).toBeInstanceOf(Error);
    expect((errNetwork as Error).message).not.toContain(TEST_TOKEN);
    expect((errNetwork as Error).message).toContain('[redacted]');

    const fetch500Echo: typeof fetch = jest.fn(async () => jsonResponse({
      error: `err_${TEST_TOKEN}`,
      message: `internal detail ${TEST_TOKEN}`,
    }, 500));
    const client500 = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetch500Echo,
    });

    let err500: unknown;
    try {
      await client500.getSnapshot();
    } catch (error) {
      err500 = error;
    }
    expect(err500).toBeInstanceOf(CoreHttpError);
    expect((err500 as CoreHttpError).message).not.toContain(TEST_TOKEN);
    expect((err500 as CoreHttpError).code).not.toContain(TEST_TOKEN);
  });
});

describe('SseFrameParser and CoreEventStreamClient', () => {
  it('parses split SSE chunks, comments, CRLF, and multiline data', () => {
    const parser = new SseFrameParser();
    expect(parser.push(': keep-alive\r\nid: 1\r')).toEqual([]);
    const frames = parser.push('\nevent: run_output_delta\r\ndata: {"a":\r\ndata: 1}\r\n\r\n');
    expect(frames).toEqual([
      { id: '1', event: 'run_output_delta', data: '{"a":\n1}' },
    ]);
  });

  it('deduplicates events by lastSeq and automatically resyncs on 410 resync_required', async () => {
    const sseStream = createControlledSseResponse();
    const requestedUrls: string[] = [];

    const snapshot: CoreSnapshot = {
      threads: [{ id: 't-1' }],
      runs: [{ id: 'r-1', threadId: 't-1', status: 'running', outputText: 'snap-' }],
      watermark: 10,
      minRetainedSeq: 8,
    };

    const fetchMock: typeof fetch = jest.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      requestedUrls.push(url);

      if (url.endsWith('/events/stream?cursor=2')) {
        return jsonResponse({
          error: 'resync_required',
          reason: 'cursor_before_retention',
          watermark: 10,
          minRetainedSeq: 8,
        }, 410);
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse(snapshot);
      }
      if (url.endsWith('/events/stream?cursor=10')) {
        return sseStream.response;
      }
      return new Response(null, { status: 404 });
    });

    const http = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });

    const receivedEvents: CoreDurableEvent[] = [];
    const resyncSnapshots: CoreSnapshot[] = [];

    const streamClient = new CoreEventStreamClient(http, {
      onEvent: (event) => receivedEvents.push(event),
      onResync: (snap) => resyncSnapshots.push(snap),
    });

    await streamClient.start(2);

    expect(requestedUrls).toEqual([
      'http://127.0.0.1:49157/events/stream?cursor=2',
      'http://127.0.0.1:49157/snapshot',
      'http://127.0.0.1:49157/events/stream?cursor=10',
    ]);
    expect(resyncSnapshots).toEqual([snapshot]);
    expect(streamClient.getLastSeq()).toBe(10);

    // Push a duplicate event (seq 10) and a new event (seq 11), plus duplicate seq 11.
    sseStream.push(formatSseEvent({
      seq: 10,
      eventType: 'run_output_delta',
      threadId: 't-1',
      runId: 'r-1',
      payload: { delta: 'dup-10' },
      createdAtMs: 1000,
    }));
    sseStream.push(formatSseEvent({
      seq: 11,
      eventType: 'run_output_delta',
      threadId: 't-1',
      runId: 'r-1',
      payload: { delta: 'live-11' },
      createdAtMs: 1001,
    }));
    sseStream.push(formatSseEvent({
      seq: 11,
      eventType: 'run_output_delta',
      threadId: 't-1',
      runId: 'r-1',
      payload: { delta: 'dup-11' },
      createdAtMs: 1002,
    }));

    await flushMicrotasks();

    expect(receivedEvents).toHaveLength(1);
    expect(receivedEvents[0].seq).toBe(11);
    expect(receivedEvents[0].payload).toEqual({ delta: 'live-11' });
    expect(streamClient.getLastSeq()).toBe(11);

    streamClient.stop();
  });
});

describe('CoreClientSession projection and disconnect/reconnect', () => {
  it('keeps a completed run observed before its start response', async () => {
    const sse = createControlledSseResponse();
    const fetchMock: typeof fetch = jest.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url.endsWith('/health/ready')) return jsonResponse({ status: 'ready' });
      if (url.endsWith('/snapshot')) {
        return jsonResponse({ threads: [{ id: 'thread' }], runs: [], watermark: 0, minRetainedSeq: 0 });
      }
      if (url.includes('/events/stream')) return sse.response;
      sse.push(formatSseEvent({
        seq: 1,
        eventType: 'run_status_changed',
        threadId: 'thread',
        runId: 'run',
        payload: { status: 'completed', providerId: 'acp-synthetic', sessionId: 'session', output: 'ready' },
        createdAtMs: 1,
      }));
      await flushMicrotasks();
      return jsonResponse({
        thread: { id: 'thread' },
        run: { id: 'run', threadId: 'thread', providerId: 'acp-synthetic' },
        status: 'queued',
      }, 201);
    });
    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });
    await session.connect();
    await session.startRun({ threadId: 'thread', providerId: 'acp-synthetic', prompt: 'hello' });
    expect(session.getState().runs.run).toMatchObject({
      status: 'completed', sessionId: 'session', outputText: 'ready',
    });
    session.disconnect();
  });

  it('connects, projects deltas, disconnects without stopping Core, and catches up cleanly on reconnect', async () => {
    const streamUrls: string[] = [];
    let firstStreamCancelled = false;
    let shutdownCalled = false;
    let cancelCalled = false;

    const firstSse = createControlledSseResponse({
      onCancel: () => {
        firstStreamCancelled = true;
      },
    });
    const secondSse = createControlledSseResponse();

    const fetchMock: typeof fetch = jest.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';

      if (url.endsWith('/health/ready')) {
        return jsonResponse({ status: 'ready' });
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse({
          threads: [],
          runs: [],
          watermark: 0,
          minRetainedSeq: 0,
        });
      }
      if (url.endsWith('/threads') && method === 'POST') {
        return jsonResponse({ id: 'thread-a' }, 201);
      }
      if (url.endsWith('/threads/thread-a/runs') && method === 'POST') {
        return jsonResponse({
          thread: { id: 'thread-a' },
          run: { id: 'run-a', threadId: 'thread-a', providerId: 'acp-synthetic' },
          status: 'queued',
        }, 201);
      }
      if (url.endsWith('/admin/shutdown')) {
        shutdownCalled = true;
        return jsonResponse({ status: 'shutting_down' });
      }
      if (url.includes('/cancel')) {
        cancelCalled = true;
        return jsonResponse({ id: 'run-a', threadId: 'thread-a', status: 'cancelled' });
      }
      if (url.includes('/events/stream')) {
        streamUrls.push(url);
        if (streamUrls.length === 1) {
          return firstSse.response;
        }
        return secondSse.response;
      }
      return new Response(null, { status: 404 });
    });

    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });

    const states: string[] = [];
    const unsubscribe = session.subscribe((state) => {
      states.push(state.connectionState);
    });

    await session.connect();
    expect(session.getState().connectionState).toBe('connected');

    const started = await session.startRun({
      operationId: 'op-1',
      providerId: 'acp-synthetic',
      prompt: 'hello world',
    });
    expect(started.run.id).toBe('run-a');

    firstSse.push(formatSseEvent({
      seq: 1,
      eventType: 'run_created',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { status: 'queued', providerId: 'acp-synthetic' },
      createdAtMs: 1,
    }));
    firstSse.push(formatSseEvent({
      seq: 2,
      eventType: 'run_status_changed',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { status: 'running', providerId: 'acp-synthetic' },
      createdAtMs: 2,
    }));
    firstSse.push(formatSseEvent({
      seq: 3,
      eventType: 'run_output_delta',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { delta: 'part1-' },
      createdAtMs: 3,
    }));

    await flushMicrotasks();

    expect(session.getState().watermark).toBe(3);
    expect(session.getState().outputByRunId['run-a']).toBe('part1-');
    expect(session.getState().runs['run-a']?.status).toBe('running');

    // Disconnect UI client; Core and run must remain untouched.
    session.disconnect();
    await flushMicrotasks();

    expect(session.getState().connectionState).toBe('disconnected');
    expect(firstStreamCancelled).toBe(true);
    expect(shutdownCalled).toBe(false);
    expect(cancelCalled).toBe(false);
    expect(session.getState().watermark).toBe(3);

    // Reconnect and replay events that happened while disconnected (seq 4, 5, 6), plus a duplicate seq 3.
    await session.reconnect();
    expect(session.getState().connectionState).toBe('connected');

    secondSse.push(formatSseEvent({
      seq: 3,
      eventType: 'run_output_delta',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { delta: 'part1-' },
      createdAtMs: 3,
    }));
    secondSse.push(formatSseEvent({
      seq: 4,
      eventType: 'run_session_bound',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { providerId: 'acp-synthetic', sessionId: 'acp-sess-run-a' },
      createdAtMs: 4,
    }));
    secondSse.push(formatSseEvent({
      seq: 5,
      eventType: 'run_output_delta',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { delta: 'part2' },
      createdAtMs: 5,
    }));
    secondSse.push(formatSseEvent({
      seq: 6,
      eventType: 'run_status_changed',
      threadId: 'thread-a',
      runId: 'run-a',
      payload: { status: 'completed', sessionId: 'acp-sess-run-a', output: 'part1-part2' },
      createdAtMs: 6,
    }));

    await flushMicrotasks();

    const finalState = session.getState();
    expect(finalState.watermark).toBe(6);
    expect(finalState.outputByRunId['run-a']).toBe('part1-part2');
    expect(finalState.runs['run-a']).toMatchObject({
      id: 'run-a',
      threadId: 'thread-a',
      status: 'completed',
      sessionId: 'acp-sess-run-a',
      outputText: 'part1-part2',
    });
    expect(streamUrls).toEqual([
      'http://127.0.0.1:49157/events/stream?cursor=0',
      'http://127.0.0.1:49157/events/stream?cursor=3',
    ]);
    expect(states).toContain('connecting');
    expect(states).toContain('connected');
    expect(states).toContain('disconnected');
    expect(states).toContain('reconnecting');

    unsubscribe();
    session.disconnect();
  });

  it('projects run_failed events and prevents duplicate output when getRun() races with deltas', async () => {
    const sse = createControlledSseResponse();
    const fetchMock: jest.MockedFunction<typeof fetch> = jest.fn(async (input) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      if (url.endsWith('/health/ready')) {
        return jsonResponse({ status: 'ready' });
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse({
          threads: [{ id: 'thread-r' }],
          runs: [{ id: 'run-r', threadId: 'thread-r', status: 'running', providerId: 'acp-synthetic' }],
          watermark: 1,
          minRetainedSeq: 1,
        });
      }
      if (url.includes('/events/stream')) {
        return sse.response;
      }
      if (url.endsWith('/runs/run-r')) {
        return jsonResponse({
          thread: { id: 'thread-r' },
          run: { id: 'run-r', threadId: 'thread-r', providerId: 'acp-synthetic', outputText: 'hello ' },
          status: 'running',
        });
      }
      return jsonResponse({ error: 'not_found' }, 404);
    });

    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });
    await session.connect();

    // getRun() returns output ahead of the SSE stream watermark.
    await session.getRun('run-r');
    expect(session.getState().outputByRunId['run-r']).toBe('hello ');

    // SSE stream now delivers the same delta ('hello ') and a subsequent delta ('world').
    sse.push(formatSseEvent({
      seq: 2,
      eventType: 'run_output_delta',
      threadId: 'thread-r',
      runId: 'run-r',
      payload: { delta: 'hello ' },
      createdAtMs: 2,
    }));
    sse.push(formatSseEvent({
      seq: 3,
      eventType: 'run_output_delta',
      threadId: 'thread-r',
      runId: 'run-r',
      payload: { delta: 'world' },
      createdAtMs: 3,
    }));
    sse.push(formatSseEvent({
      seq: 4,
      eventType: 'run_failed',
      threadId: 'thread-r',
      runId: 'run-r',
      payload: {
        status: 'failed',
        providerId: 'acp-synthetic',
        failureKind: 'core_restarted_before_completion',
        error: 'core_restarted_before_completion',
      },
      createdAtMs: 4,
    }));
    await flushMicrotasks();

    const state = session.getState();
    expect(state.outputByRunId['run-r']).toBe('hello world');
    expect(state.runs['run-r']).toMatchObject({
      status: 'failed',
      errorMessage: 'core_restarted_before_completion',
      outputText: 'hello world',
    });

    session.disconnect();
  });

  it('sanitizes token in 410 resync_required reason', async () => {
    const fetchMock: jest.MockedFunction<typeof fetch> = jest.fn(async (_input) =>
      jsonResponse(
        {
          error: 'resync_required',
          reason: `cursor_pruned:${TEST_TOKEN}`,
          watermark: 10,
          minRetainedSeq: 5,
        },
        410,
      ));

    const client = new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });

    let caught: unknown = null;
    try {
      await client.getEvents(1);
    } catch (error) {
      caught = error;
    }

    expect(caught).toBeInstanceOf(CoreHttpError);
    const httpError = caught as CoreHttpError;
    expect(httpError.status).toBe(410);
    expect(httpError.message).not.toContain(TEST_TOKEN);
    expect(httpError.message).toContain('[redacted]');
    expect(httpError.resync?.reason).not.toContain(TEST_TOKEN);
    expect(httpError.resync?.reason).toContain('[redacted]');
  });

  it('supports listProviders, Inbox, Knowledge, and parent/child APIs via CoreClientSession', async () => {
    const sse = createControlledSseResponse();
    const fetchMock: jest.MockedFunction<typeof fetch> = jest.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';
      if (url.endsWith('/health/ready')) {
        return jsonResponse({ status: 'ready' });
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse({
          threads: [{ id: 'synthetic-thread' }],
          runs: [{ id: 'synthetic-run', threadId: 'synthetic-thread', status: 'running' }],
          inbox: [],
          deliveries: [],
          watermark: 1,
          minRetainedSeq: 1,
        });
      }
      if (url.includes('/events/stream')) {
        return sse.response;
      }
      if (url.endsWith('/providers') && method === 'GET') {
        return jsonResponse({
          providers: [
            {
              id: 'acp-synthetic',
              protocolFamily: 'acp',
              verified: true,
              capabilities: {
                protocol: 'acp',
                authVerified: true,
                supportsCancel: true,
                sessionIsolation: true,
                supportsResume: true,
                allowedPermissionModes: ['read_only', 'workspace_write'],
              },
              fallbackRoute: 'none',
            },
          ],
        });
      }
      if (url.endsWith('/fixtures/threads/synthetic-thread/inbox') && method === 'POST') {
        return jsonResponse({
          externalId: 'local-q-1',
          threadId: 'synthetic-thread',
          question: 'Proceed?',
          answer: null,
          revision: 1,
          status: 'open',
        }, 201);
      }
      if (url.endsWith('/fixtures/threads/synthetic-thread/inbox/local-q-1/answer') && method === 'POST') {
        return jsonResponse({
          externalId: 'local-q-1',
          threadId: 'synthetic-thread',
          question: 'Proceed?',
          answer: 'Yes',
          revision: 2,
          status: 'answered',
        });
      }
      if (url.includes('/knowledge/notes?path=notes%2Fplan.md') && method === 'GET') {
        return jsonResponse({
          path: 'notes/plan.md',
          content: '# Plan',
          revision: 'rev-1',
        });
      }
      if (url.endsWith('/knowledge/notes') && method === 'PUT') {
        const rawBody = typeof init?.body === 'string' ? init.body : '{}';
        const body = JSON.parse(rawBody) as { expectedRevision?: string | null };
        if (body.expectedRevision === 'stale-rev') {
          return jsonResponse({ error: 'revision_conflict', currentRevision: 'rev-1' }, 409);
        }
        return jsonResponse({
          path: 'notes/plan.md',
          content: '# Plan v2',
          revision: 'rev-2',
        });
      }
      return jsonResponse({ error: 'not_found' }, 404);
    });

    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });
    await session.connect();

    const providers = await session.listProviders();
    expect(providers).toHaveLength(1);
    expect(providers[0]?.id).toBe('acp-synthetic');

    const asked = await session.createInboxQuestion('synthetic-thread', {
      operationId: 'ask-1',
      question: 'Proceed?',
    });
    expect(asked.externalId).toBe('local-q-1');
    expect(session.getState().inbox['local-q-1']?.status).toBe('open');

    const answered = await session.answerInboxQuestion('synthetic-thread', 'local-q-1', {
      operationId: 'ans-1',
      expectedRevision: 1,
      answer: 'Yes',
    });
    expect(answered.status).toBe('answered');
    expect(session.getState().inbox['local-q-1']?.answer).toBe('Yes');

    const note = await session.readKnowledgeNote('notes/plan.md');
    expect(note.revision).toBe('rev-1');

    const updated = await session.writeKnowledgeNote({
      path: 'notes/plan.md',
      content: '# Plan v2',
      expectedRevision: 'rev-1',
    });
    expect(updated.revision).toBe('rev-2');

    await expect(
      session.writeKnowledgeNote({
        path: 'notes/plan.md',
        content: '# Stale',
        expectedRevision: 'stale-rev',
      }),
    ).rejects.toMatchObject({ status: 409, code: 'revision_conflict' });

    session.disconnect();
  });

  it('supports Profile/Role CRUD, deprecate, getRunSnapshot, and roleId/profileId startRun', async () => {
    const sse = createControlledSseResponse();
    const calls: Array<{ url: string; method: string; body: Record<string, unknown> | null }> = [];
    const fetchMock: typeof fetch = jest.fn(async (input, init) => {
      const url = typeof input === 'string' ? input : input instanceof URL ? input.toString() : input.url;
      const method = init?.method ?? 'GET';
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : null;
      calls.push({ url, method, body });

      if (url.endsWith('/health/ready')) {
        return jsonResponse({ status: 'ready' });
      }
      if (url.endsWith('/runs/run-m1/snapshot') && method === 'GET') {
        return jsonResponse({
          runId: 'run-m1',
          threadId: 'thread-m1',
          profileId: 'prof-1',
          profileVersion: 1,
          roleId: 'role-1',
          roleVersion: 2,
          providerId: 'acp-synthetic',
          model: 'm-1',
          reasoning: 'high',
          permissionMode: 'workspace_write',
          knowledgeRefPath: 'roles/dev.md',
          spawnSource: 'direct',
          resolved: { providerId: 'acp-synthetic', profileVersion: 1 },
          createdAtMs: 1500,
        });
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse({ threads: [], runs: [], watermark: 0, minRetainedSeq: 0 });
      }
      if (url.includes('/events/stream')) {
        return sse.response;
      }
      if (url.endsWith('/profiles') && method === 'POST') {
        return jsonResponse({
          id: 'prof-1',
          name: 'Dev ACP',
          providerId: 'acp-synthetic',
          model: 'm-1',
          reasoning: 'high',
          permissionMode: 'workspace_write',
          maxChildren: 2,
          requiredCapabilities: ['supportsCancel'],
          status: 'active',
          version: 1,
          updatedAtMs: 1000,
        }, 201);
      }
      if (url.endsWith('/profiles') && method === 'GET') {
        return jsonResponse({
          profiles: [{
            id: 'prof-1',
            name: 'Dev ACP',
            providerId: 'acp-synthetic',
            model: 'm-1',
            reasoning: 'high',
            permissionMode: 'workspace_write',
            maxChildren: 2,
            requiredCapabilities: ['supportsCancel'],
            status: 'active',
            version: 1,
            updatedAtMs: 1000,
          }],
        });
      }
      if (url.endsWith('/profiles/prof-1') && method === 'PUT') {
        return jsonResponse({
          id: 'prof-1',
          name: 'Dev ACP v2',
          providerId: 'cli-ndjson-synthetic',
          model: 'm-2',
          reasoning: 'medium',
          permissionMode: 'workspace_write',
          maxChildren: 2,
          requiredCapabilities: ['supportsCancel'],
          status: 'active',
          version: 2,
          updatedAtMs: 2000,
        });
      }
      if (url.endsWith('/profiles/prof-1/deprecate') && method === 'POST') {
        return jsonResponse({
          id: 'prof-1',
          name: 'Dev ACP v2',
          providerId: 'cli-ndjson-synthetic',
          model: 'm-2',
          reasoning: 'medium',
          permissionMode: 'workspace_write',
          maxChildren: 2,
          requiredCapabilities: ['supportsCancel'],
          status: 'deprecated',
          version: 3,
          updatedAtMs: 3000,
        });
      }
      if (url.endsWith('/roles') && method === 'POST') {
        return jsonResponse({
          id: 'role-1',
          name: 'Developer',
          knowledgeRefPath: 'roles/dev.md',
          defaultProfileId: 'prof-1',
          allowedProfileIds: ['prof-1'],
          maxSpawnDepth: 2,
          maxChildren: 2,
          version: 1,
          updatedAtMs: 1000,
        }, 201);
      }
      if (url.endsWith('/roles/role-1') && method === 'PUT') {
        return jsonResponse({
          id: 'role-1',
          name: 'Developer v2',
          knowledgeRefPath: 'roles/dev.md',
          defaultProfileId: 'prof-1',
          allowedProfileIds: ['prof-1'],
          maxSpawnDepth: 2,
          maxChildren: 2,
          version: 2,
          updatedAtMs: 2000,
        });
      }
      if (url.endsWith('/threads') && method === 'POST') {
        return jsonResponse({ id: 'thread-m1' }, 201);
      }
      if (url.endsWith('/threads/thread-m1/runs') && method === 'POST') {
        return jsonResponse({
          thread: { id: 'thread-m1' },
          run: {
            id: 'run-m1',
            threadId: 'thread-m1',
            providerId: 'acp-synthetic',
            permissionMode: 'workspace_write',
          },
          status: 'queued',
        }, 201);
      }
      if (url.endsWith('/runs/run-m1/snapshot') && method === 'GET') {
        return jsonResponse({
          runId: 'run-m1',
          threadId: 'thread-m1',
          profileId: 'prof-1',
          profileVersion: 1,
          roleId: 'role-1',
          roleVersion: 2,
          providerId: 'acp-synthetic',
          model: 'm-1',
          reasoning: 'high',
          permissionMode: 'workspace_write',
          knowledgeRefPath: 'roles/dev.md',
          spawnSource: 'direct',
          resolved: { providerId: 'acp-synthetic', profileVersion: 1 },
          createdAtMs: 1500,
        });
      }
      return jsonResponse({ error: 'not_found' }, 404);
    });

    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });
    await session.connect();

    const createdProfile = await session.createProfile({
      id: 'prof-1',
      name: 'Dev ACP',
      providerId: 'acp-synthetic',
      model: 'm-1',
      reasoning: 'high',
      permissionMode: 'workspace_write',
      maxChildren: 2,
      requiredCapabilities: ['supportsCancel'],
    });
    expect(createdProfile.version).toBe(1);
    expect(await session.listProfiles()).toHaveLength(1);

    const createdRole = await session.createRole({
      id: 'role-1',
      name: 'Developer',
      knowledgeRefPath: 'roles/dev.md',
      defaultProfileId: 'prof-1',
      allowedProfileIds: ['prof-1'],
      maxSpawnDepth: 2,
      maxChildren: 2,
    });
    expect(createdRole.version).toBe(1);

    const updatedRole = await session.updateRole('role-1', { name: 'Developer v2' });
    expect(updatedRole.version).toBe(2);

    const started = await session.startRun({
      operationId: 'op-m1-client',
      roleId: 'role-1',
      profileId: 'prof-1',
      prompt: 'Run with profile',
    });
    expect(started.run.id).toBe('run-m1');
    const startCall = calls.find((c) => c.url.endsWith('/threads/thread-m1/runs'));
    expect(startCall?.body).toMatchObject({
      operationId: 'op-m1-client',
      roleId: 'role-1',
      profileId: 'prof-1',
      prompt: 'Run with profile',
    });

    const snapshot = await session.getRunSnapshot('run-m1');
    expect(snapshot.profileId).toBe('prof-1');
    expect(snapshot.profileVersion).toBe(1);
    expect(snapshot.roleId).toBe('role-1');
    expect(snapshot.roleVersion).toBe(2);

    const updatedProfile = await session.updateProfile('prof-1', {
      name: 'Dev ACP v2',
      providerId: 'cli-ndjson-synthetic',
      model: 'm-2',
    });
    expect(updatedProfile.version).toBe(2);

    const deprecatedProfile = await session.deprecateProfile('prof-1');
    expect(deprecatedProfile.status).toBe('deprecated');
    expect(deprecatedProfile.version).toBe(3);

    session.disconnect();
  });

  it('supports Project, Agent, Authorization, IsolationBoundary, SessionLease, and scoped startRun/snapshot APIs', async () => {
    const calls: Array<{ method: string; url: string; body?: unknown }> = [];
    const fetchMock = jest.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string'
        ? input
        : input instanceof URL
          ? input.toString()
          : input.url;
      const method = init?.method ?? 'GET';
      const parsedBody = typeof init?.body === 'string' ? JSON.parse(init.body) : undefined;
      calls.push({ method, url, body: parsedBody });

      if (url.endsWith('/health/ready')) {
        return jsonResponse({ status: 'ready' });
      }
      if (url.endsWith('/snapshot')) {
        return jsonResponse({ threads: [], runs: [], watermark: 0, minRetainedSeq: 0 });
      }
      if (url.endsWith('/snapshot?projectId=proj-1')) {
        return jsonResponse({
          threads: [{ id: 'thread-p1', projectId: 'proj-1', agentId: 'agent-1' }],
          runs: [],
          watermark: 1,
          minRetainedSeq: 0,
        });
      }
      if (url.includes('/events/stream')) {
        return new Response('', { status: 200, headers: { 'Content-Type': 'text/event-stream' } });
      }
      if (url.endsWith('/projects') && method === 'POST') {
        return jsonResponse({
          id: 'proj-1',
          name: 'Alpha Project',
          rootScopePath: 'projects/alpha',
          isolationMode: 'job_object_process',
          isolationBoundary: {
            isolationMode: 'job_object_process',
            logicalSeparation: true,
            osSandbox: false,
            processOwnership: 'windows_job_object',
            summary: 'Logical project scope separation with Windows Job Object process tree ownership; no OS sandbox.',
          },
          defaultRoleId: 'role-1',
          version: 1,
          updatedAtMs: 1000,
        }, 201);
      }
      if (url.endsWith('/projects') && method === 'GET') {
        return jsonResponse({
          projects: [{
            id: 'proj-1',
            name: 'Alpha Project',
            rootScopePath: 'projects/alpha',
            isolationMode: 'job_object_process',
            isolationBoundary: {
              isolationMode: 'job_object_process',
              logicalSeparation: true,
              osSandbox: false,
              processOwnership: 'windows_job_object',
              summary: 'Logical project scope separation with Windows Job Object process tree ownership; no OS sandbox.',
            },
            defaultRoleId: 'role-1',
            version: 1,
            updatedAtMs: 1000,
          }],
        });
      }
      if (url.endsWith('/projects/proj-1/isolation') && method === 'GET') {
        return jsonResponse({
          isolationMode: 'job_object_process',
          logicalSeparation: true,
          osSandbox: false,
          processOwnership: 'windows_job_object',
          summary: 'Logical project scope separation with Windows Job Object process tree ownership; no OS sandbox.',
        });
      }
      if (url.endsWith('/projects/proj-1/authorizations') && method === 'POST') {
        return jsonResponse({
          projectId: 'proj-1',
          resourceKind: 'memory_ref',
          resourceRef: 'memory/alpha.md',
          createdAtMs: 1100,
        }, 201);
      }
      if (url.endsWith('/agents') && method === 'POST') {
        return jsonResponse({
          id: 'agent-1',
          name: 'Alpha Builder',
          projectId: 'proj-1',
          roleId: 'role-1',
          profileId: 'prof-acp',
          memoryRefs: ['memory/alpha.md'],
          status: 'dormant',
          version: 1,
          updatedAtMs: 1200,
        }, 201);
      }
      if (url.endsWith('/agents?projectId=proj-1') && method === 'GET') {
        return jsonResponse({
          agents: [{
            id: 'agent-1',
            name: 'Alpha Builder',
            projectId: 'proj-1',
            roleId: 'role-1',
            profileId: 'prof-acp',
            memoryRefs: ['memory/alpha.md'],
            status: 'dormant',
            version: 1,
            updatedAtMs: 1200,
          }],
        });
      }
      if (url.endsWith('/agents/agent-1') && method === 'PUT') {
        return jsonResponse({
          id: 'agent-1',
          name: 'Alpha Builder',
          projectId: 'proj-1',
          roleId: 'role-1',
          profileId: 'prof-cli',
          memoryRefs: ['memory/alpha.md'],
          status: 'active',
          version: 2,
          updatedAtMs: 1300,
        });
      }
      if (url.endsWith('/threads') && method === 'POST') {
        return jsonResponse({ id: 'thread-p1', projectId: 'proj-1', agentId: 'agent-1' }, 201);
      }
      if (url.endsWith('/threads/thread-p1/runs') && method === 'POST') {
        return jsonResponse({
          thread: { id: 'thread-p1', projectId: 'proj-1', agentId: 'agent-1' },
          run: {
            id: 'run-p1',
            threadId: 'thread-p1',
            projectId: 'proj-1',
            agentId: 'agent-1',
            providerId: 'cli-ndjson-synthetic',
            permissionMode: 'workspace_write',
          },
          status: 'queued',
        }, 201);
      }
      if (url.endsWith('/session-leases') && method === 'GET') {
        return jsonResponse({
          leases: [{
            providerId: 'acp-synthetic',
            nativeSessionId: 'sess-1',
            runId: 'run-p1',
            threadId: 'thread-p1',
            agentId: 'agent-1',
            acquiredAtMs: 1400,
          }],
        });
      }
      return jsonResponse({ error: 'not_found' }, 404);
    });

    const session = new CoreClientSession({
      baseUrl: 'http://127.0.0.1:49157',
      token: TEST_TOKEN,
      fetchImpl: fetchMock,
    });
    await session.connect();

    const project = await session.createProject({
      id: 'proj-1',
      name: 'Alpha Project',
      rootScopePath: 'projects/alpha',
      isolationMode: 'job_object_process',
      defaultRoleId: 'role-1',
    });
    expect(project.isolationBoundary.logicalSeparation).toBe(true);
    expect(project.isolationBoundary.osSandbox).toBe(false);
    expect(project.isolationBoundary.processOwnership).toBe('windows_job_object');
    expect(await session.listProjects()).toHaveLength(1);

    const isolation = await session.getProjectIsolation('proj-1');
    expect(isolation.osSandbox).toBe(false);
    expect(isolation.logicalSeparation).toBe(true);

    const auth = await session.addProjectAuthorization('proj-1', {
      resourceKind: 'memory_ref',
      resourceRef: 'memory/alpha.md',
    });
    expect(auth.resourceRef).toBe('memory/alpha.md');

    const agent = await session.createAgent({
      id: 'agent-1',
      name: 'Alpha Builder',
      projectId: 'proj-1',
      roleId: 'role-1',
      profileId: 'prof-acp',
      memoryRefs: ['memory/alpha.md'],
      status: 'dormant',
    });
    expect(agent.status).toBe('dormant');
    expect(await session.listAgents('proj-1')).toHaveLength(1);

    const switched = await session.updateAgent('agent-1', {
      profileId: 'prof-cli',
      status: 'active',
    });
    expect(switched.id).toBe('agent-1');
    expect(switched.profileId).toBe('prof-cli');
    expect(switched.memoryRefs).toEqual(['memory/alpha.md']);

    const started = await session.startRun({
      operationId: 'op-m2-client',
      projectId: 'proj-1',
      agentId: 'agent-1',
      memoryRefs: ['memory/alpha.md'],
      prompt: 'Execute in project scope',
    });
    expect(started.run.projectId).toBe('proj-1');
    expect(started.run.agentId).toBe('agent-1');

    const threadCreateCall = calls.find((c) => c.url.endsWith('/threads') && c.method === 'POST');
    expect(threadCreateCall?.body).toEqual({ projectId: 'proj-1', agentId: 'agent-1' });

    const scopedSnap = await session.getSnapshot('proj-1');
    expect(scopedSnap.threads).toHaveLength(1);
    expect(scopedSnap.threads[0].projectId).toBe('proj-1');

    const leases = await session.listSessionLeases();
    expect(leases).toHaveLength(1);
    expect(leases[0].nativeSessionId).toBe('sess-1');

    session.disconnect();
  });
});

describe('the default loopback transport', () => {
  it.each([
    ['before it answers', false],
    ['in the middle of its answer', true],
  ])('says a request timed out when Core is too slow %s', async (_when, answers) => {
    const server = createServer((_request, response) => {
      if (answers) response.writeHead(200, { 'Content-Type': 'application/json' }).write('{');
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    const { port } = server.address() as AddressInfo;
    const client = new CoreHttpClient({ baseUrl: `http://127.0.0.1:${port}`, token: TEST_TOKEN, timeoutMs: 200 });

    await expect(client.getRun('run-1')).rejects.toBeInstanceOf(CoreTimeoutError);

    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
  });

  it('does not call a Core that is not there slow', async () => {
    const server = createServer();
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    const { port } = server.address() as AddressInfo;
    await new Promise(resolve => server.close(resolve));
    const client = new CoreHttpClient({ baseUrl: `http://127.0.0.1:${port}`, token: TEST_TOKEN, timeoutMs: 5000 });

    const error: unknown = await client.getRun('run-1').catch((reason: unknown) => reason);

    expect(error).toBeInstanceOf(Error);
    expect(error).not.toBeInstanceOf(CoreTimeoutError);
  });

  it('describes a thread without the vault id to a Core from before it', async () => {
    const thread = {
      vaultName: 'notebooks',
      vaultId: 'pc-1',
      tools: ['ask_human'],
      origin: { conversationId: 'c', providerId: 'claude' as const, threadTitle: 'T' },
      openItems: [],
      openInVault: 0,
    };
    const told: Record<string, unknown>[] = [];
    const clientOf = (refuses: (body: Record<string, unknown>) => boolean) => new CoreHttpClient({
      baseUrl: 'http://127.0.0.1:4817',
      token: TEST_TOKEN,
      fetchImpl: async (_url, init) => {
        const body = JSON.parse(init?.body as string) as Record<string, unknown>;
        told.push(body);
        return refuses(body) ? jsonResponse({}, 422) : jsonResponse({ key: 'k', servesTools: true });
      },
    });

    expect(await clientOf(body => 'vaultId' in body).describeGrimoireTools('t', thread)).toMatchObject({ servesTools: true });
    const { vaultId, ...known } = thread;
    expect(told).toEqual([{ ...known, vaultId }, known]);
    await expect(clientOf(() => true).describeGrimoireTools('t', known)).rejects.toMatchObject({ status: 422 });
    expect(told).toHaveLength(3);
  });

  it('finishes a request Core answers with no content', async () => {
    const server = createServer((_request, response) => {
      response.writeHead(204).end();
    });
    await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
    const { port } = server.address() as AddressInfo;
    const client = new CoreHttpClient({ baseUrl: `http://127.0.0.1:${port}`, token: TEST_TOKEN, timeoutMs: 2000 });

    await expect(client.publishRolePolicy('role-1', { document: {}, sourceHash: 'h' })).resolves.toBeUndefined();

    await new Promise(resolve => server.close(resolve));
  });
});
