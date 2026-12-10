import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import * as http from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { resolveExecutableFromPath } from '../../utils/resolveCliExecutable';
import {
  executeGrimoireTool,
  getGrimoireToolDefinitions,
  GRIMOIRE_TOOL_SERVER_NAME,
  type GrimoireToolCapabilities,
} from './grimoireToolDefinitions';

export interface GrimoireMcpStdioServerConfig {
  readonly type: 'stdio';
  readonly name: string;
  readonly command: string;
  readonly args: readonly string[];
  readonly env: readonly [];
}

function resolveNodeBinary(): string {
  // If running in Node.js (e.g. tests), process.execPath is node.exe / node
  if (
    process.execPath
    && !/obsidian(\.exe)?$/i.test(process.execPath)
    && !/electron(\.exe)?$/i.test(process.execPath)
  ) {
    return process.execPath;
  }
  // In Obsidian / Electron, process.execPath is Obsidian.exe, so find node on PATH
  return (
    resolveExecutableFromPath(process.platform === 'win32' ? 'node.exe' : 'node', process.env.PATH)
    || 'node'
  );
}

const PROXY_SCRIPT_CONTENT = `const http = require('node:http');
const readline = require('node:readline');

const targetUrl = process.argv[2];
if (!targetUrl) process.exit(1);

const url = new URL(targetUrl);
const rl = readline.createInterface({ input: process.stdin });

rl.on('line', (line) => {
  if (!line.trim()) return;
  const req = http.request(
    {
      hostname: url.hostname,
      port: url.port,
      path: url.pathname + url.search,
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'Content-Length': Buffer.byteLength(line),
      },
    },
    (res) => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', (chunk) => { body += chunk; });
      res.on('end', () => {
        const text = body.trim();
        let answer;
        try { answer = JSON.parse(text); } catch (_) {}
        const ok = res.statusCode >= 200 && res.statusCode < 300;
        const isAnswer = answer && typeof answer === 'object'
          && (Array.isArray(answer) ? answer.length > 0 : 'id' in answer);
        if (ok && isAnswer) {
          process.stdout.write(text + '\\n');
          return;
        }
        // Not a JSON-RPC answer (a refusal such as 401, 403 or 413, or no body
        // at all): the CLI would wait for its id forever, so it is answered
        // under that id. A notification (no id) is still never answered.
        const detail = answer && typeof answer.error === 'string'
          ? answer.error
          : (text ? text.slice(0, 200) : 'no answer body');
        fail('HTTP ' + res.statusCode + ': ' + detail);
      });
    },
  );
  function errorFor(id, message) {
    return { jsonrpc: '2.0', id, error: { code: -32603, message } };
  }
  function fail(message) {
    let parsed;
    try { parsed = JSON.parse(line); } catch (_) { return; }
    if (Array.isArray(parsed)) {
      // A batch: one error for each request in it that carried an id.
      const errors = parsed
        .filter((item) => item && typeof item === 'object' && 'id' in item)
        .map((item) => errorFor(item.id, message));
      if (errors.length > 0) process.stdout.write(JSON.stringify(errors) + '\\n');
      return;
    }
    if (parsed && typeof parsed === 'object' && 'id' in parsed) {
      process.stdout.write(JSON.stringify(errorFor(parsed.id, message)) + '\\n');
    }
  }
  req.on('error', (err) => { fail(err.message); });
  req.write(line);
  req.end();
});
`;

/** Largest request body accepted, in bytes. */
const MAX_BODY_BYTES = 1024 * 1024;

/** Compares two secrets without leaking, through timing, where they differ. */
function sameSecret(given: string | null | undefined, expected: string): boolean {
  if (typeof given !== 'string') return false;
  const a = Buffer.from(given, 'utf8');
  const b = Buffer.from(expected, 'utf8');
  return a.length === b.length && timingSafeEqual(a, b);
}

interface JsonRpcRequest {
  jsonrpc?: string;
  id?: string | number | null;
  method: string;
  params?: Record<string, unknown>;
}

export class GrimoireMcpServer {
  private server: http.Server | null = null;
  private port = 0;
  /** Never handed out: each session gets a token derived from it (`sessionToken`). */
  private readonly secret = randomBytes(32);
  private readonly sessions = new Map<string, GrimoireToolCapabilities>();
  private readonly cleanupTimers = new Set<number>();
  private startPromise: Promise<void> | null = null;
  /** Set once by `dispose`; a disposed server never listens again. */
  private disposed = false;
  private proxyScriptPath: string | null = null;
  private proxyScriptDirs: string[] = [];

  /** Whether the server is currently listening. */
  get isRunning(): boolean {
    return this.server !== null && this.port > 0;
  }

  /** Whether tools are registered for a session. */
  hasSession(sessionId: string): boolean {
    return this.sessions.has(sessionId);
  }

  /** How many sessions have tools registered. */
  get sessionCount(): number {
    return this.sessions.size;
  }

  /**
   * The token that lets a caller act as one session, and only that one.
   *
   * Derived from a secret no caller sees, so holding one conversation's token
   * (it is on that conversation's relay command line) says nothing about
   * another's, and a session id that can be guessed is not enough.
   */
  private sessionToken(sessionId: string): string {
    return createHmac('sha256', this.secret).update(`session:${sessionId}`).digest('hex');
  }

  /** The port the server is listening on, or 0 when not running. */
  getPort(): number {
    return this.port;
  }

  /**
   * Registers tool capabilities for a chat session.
   *
   * @param sessionId The session identifier to associate capabilities with
   * @param capabilities The capabilities (spawner, asker, reader) offered by this session
   * @returns Cleanup function that unregisters the session. By default it
   *   waits a little; `{ now: true }` (the tab closed) drops it at once. Either
   *   way only this registration: a newer one for the same session stays.
   */
  registerSession(
    sessionId: string,
    capabilities: GrimoireToolCapabilities,
  ): (options?: { readonly now?: boolean }) => void {
    this.sessions.set(sessionId, capabilities);
    return (options) => {
      if (options?.now) {
        if (this.sessions.get(sessionId) === capabilities) {
          this.sessions.delete(sessionId);
        }
        return;
      }
      // Delay deletion slightly so lingering or multi-turn tool calls on the same
      // retained CLI process can still resolve capabilities.
      const timer = window.setTimeout(() => {
        this.cleanupTimers.delete(timer);
        if (this.sessions.get(sessionId) === capabilities) {
          this.sessions.delete(sessionId);
        }
      }, 30000);
      this.cleanupTimers.add(timer);
    };
  }

  /**
   * Gets or creates the local stdio relay script for CLI clients.
   *
   * The script is run by node, so it is written to a fresh folder with a
   * random name (`mkdtemp`), created only by this, and checked to still hold
   * what was written each time it is handed out: one someone else wrote or
   * changed is never run. A write that fails throws rather than hand out a path
   * to whatever is there.
   */
  private ensureProxyScript(): string {
    if (this.proxyScriptPath && this.proxyScriptIntact(this.proxyScriptPath)) {
      return this.proxyScriptPath;
    }
    const dir = mkdtempSync(join(tmpdir(), 'grimoire-mcp-'));
    this.proxyScriptDirs.push(dir);
    const scriptPath = join(dir, 'stdio-proxy.cjs');
    writeFileSync(scriptPath, PROXY_SCRIPT_CONTENT, { encoding: 'utf8', flag: 'wx', mode: 0o600 });
    this.proxyScriptPath = scriptPath;
    return scriptPath;
  }

  private proxyScriptIntact(scriptPath: string): boolean {
    try {
      return readFileSync(scriptPath, 'utf8') === PROXY_SCRIPT_CONTENT;
    } catch {
      return false;
    }
  }

  private removeProxyScripts(): void {
    for (const dir of this.proxyScriptDirs) {
      try {
        rmSync(dir, { recursive: true, force: true });
      } catch {
        // A CLI may still hold it open on Windows; it is in the temp folder.
      }
    }
    this.proxyScriptDirs = [];
    this.proxyScriptPath = null;
  }

  /** Gets the stdio MCP server configuration object for a specific session. */
  getMcpServerConfig(sessionId: string): GrimoireMcpStdioServerConfig {
    if (this.disposed || !this.isRunning) {
      throw new Error('GrimoireMcpServer must be started before creating server config.');
    }
    const scriptPath = this.ensureProxyScript();
    const url = `http://127.0.0.1:${this.port}/mcp?session=${encodeURIComponent(sessionId)}&token=${this.sessionToken(sessionId)}`;
    return {
      type: 'stdio',
      name: GRIMOIRE_TOOL_SERVER_NAME,
      command: resolveNodeBinary(),
      args: [scriptPath, url],
      env: [],
    };
  }

  /** Gets a session-scoped endpoint for native Streamable HTTP clients. */
  getStreamableHttpConfig(sessionId: string): { url: string; token: string } {
    if (this.disposed || !this.isRunning) {
      throw new Error('GrimoireMcpServer must be started before creating server config.');
    }
    return {
      url: `http://127.0.0.1:${this.port}/mcp/stream?session=${encodeURIComponent(sessionId)}`,
      token: this.sessionToken(sessionId),
    };
  }

  /** Starts the local HTTP MCP server on a random loopback port. */
  async start(): Promise<void> {
    if (this.disposed) throw new Error('GrimoireMcpServer has been disposed.');
    if (this.isRunning) return;
    if (this.startPromise) return this.startPromise;

    this.startPromise = new Promise<void>((resolve, reject) => {
      const server = http.createServer((req, res) => this.handleRequest(req, res));

      server.on('error', err => {
        this.startPromise = null;
        reject(err);
      });

      // Bind to 127.0.0.1 loopback interface only for security
      server.listen(0, '127.0.0.1', () => {
        if (this.disposed) {
          // Disposed while this was binding: nothing may stay listening.
          server.close();
          server.closeAllConnections?.();
          reject(new Error('GrimoireMcpServer was disposed while starting.'));
          return;
        }
        this.server = server;
        const address = server.address() as AddressInfo;
        this.port = address.port;
        this.startPromise = null;
        resolve();
      });
    });

    return this.startPromise;
  }

  /** Stops the local HTTP MCP server. */
  async dispose(): Promise<void> {
    this.disposed = true;
    const starting = this.startPromise;
    for (const timer of this.cleanupTimers) {
      window.clearTimeout(timer);
    }
    this.cleanupTimers.clear();
    this.sessions.clear();
    const server = this.server;
    this.server = null;
    this.port = 0;
    this.startPromise = null;
    this.removeProxyScripts();

    // A start still binding closes its own server once it sees `disposed`;
    // waiting for it is what makes "disposed" mean "nothing listens".
    if (starting) await starting.catch(() => undefined);
    if (!server) return;

    return new Promise<void>((resolve) => {
      server.close(() => resolve());
      // Open SSE streams would otherwise keep the close waiting.
      server.closeAllConnections?.();
    });
  }

  private handleRequest(req: http.IncomingMessage, res: http.ServerResponse): void {
    // A page in a browser (an Origin header) or a name that resolves here by
    // DNS rebinding (another Host) is never a CLI relay.
    const host = req.headers.host ?? '';
    if (req.headers.origin !== undefined || !this.isLoopbackHost(host)) {
      res.writeHead(403, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'Forbidden' }));
      return;
    }
    // The Host is checked above; the base is fixed so a bad one cannot throw here.
    let url: URL;
    try {
      url = new URL(req.url ?? '/', 'http://127.0.0.1');
    } catch {
      res.writeHead(400, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'Bad Request' }));
      return;
    }

    // Validate authorization
    const authHeader = req.headers.authorization;
    const tokenQuery = url.searchParams.get('token');
    const bearer = typeof authHeader === 'string' && authHeader.startsWith('Bearer ')
      ? authHeader.slice('Bearer '.length)
      : null;
    const sessionId = url.searchParams.get('session')
      || (typeof req.headers['x-grimoire-session'] === 'string' ? req.headers['x-grimoire-session'] : '');
    // The token answers for one session: another conversation's is refused.
    const expected = this.sessionToken(sessionId);
    const isAuthorized = sameSecret(bearer, expected) || sameSecret(tokenQuery, expected);

    if (!isAuthorized) {
      res.writeHead(401, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'Unauthorized' }));
      return;
    }

    if (req.method === 'GET') {
      if (url.pathname === '/mcp/stream') {
        res.writeHead(405, { Allow: 'POST' });
        res.end();
        return;
      }
      const isSse = req.headers.accept?.includes('text/event-stream') || url.pathname.includes('/sse');
      if (isSse) {
        res.writeHead(200, {
          'Content-Type': 'text/event-stream',
          'Cache-Control': 'no-cache',
          'Connection': 'keep-alive',
        });
        const postUrl = `/mcp?session=${encodeURIComponent(sessionId)}&token=${expected}`;
        res.write(`event: endpoint\ndata: ${postUrl}\n\n`);
        req.on('close', () => {
          res.end();
        });
        return;
      }
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ status: 'ok', server: 'grimoire' }));
      return;
    }

    if (req.method !== 'POST') {
      res.writeHead(405, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'Method Not Allowed' }));
      return;
    }

    const declared = Number(req.headers['content-length']);
    if (Number.isFinite(declared) && declared > MAX_BODY_BYTES) {
      this.refuseTooLarge(req, res);
      return;
    }
    const chunks: Buffer[] = [];
    let size = 0;
    let refused = false;
    req.on('data', (chunk: Buffer) => {
      if (refused) return;
      size += chunk.length;
      if (size > MAX_BODY_BYTES) {
        refused = true;
        this.refuseTooLarge(req, res);
        return;
      }
      chunks.push(chunk);
    });

    req.on('end', () => {
      if (refused) return;
      const body = Buffer.concat(chunks).toString('utf8');
      this.processRpcPayload(sessionId, body, res).catch((error: unknown) => {
        if (res.headersSent) {
          res.end();
          return;
        }
        res.writeHead(500, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({
          jsonrpc: '2.0',
          id: null,
          error: { code: -32603, message: error instanceof Error ? error.message : String(error) },
        }));
      });
    });
  }

  private refuseTooLarge(req: http.IncomingMessage, res: http.ServerResponse): void {
    res.writeHead(413, { 'Content-Type': 'application/json', Connection: 'close' });
    res.end(JSON.stringify({ error: 'Payload Too Large' }));
    req.resume();
  }

  private isLoopbackHost(host: string): boolean {
    return host === `127.0.0.1:${this.port}` || host === `localhost:${this.port}`;
  }

  private async processRpcPayload(
    sessionId: string,
    body: string,
    res: http.ServerResponse,
  ): Promise<void> {
    let payload: unknown;
    try {
      payload = JSON.parse(body);
    } catch {
      res.writeHead(400, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({
        jsonrpc: '2.0',
        id: null,
        error: { code: -32700, message: 'Parse error' },
      }));
      return;
    }

    if (!payload || typeof payload !== 'object' || Array.isArray(payload)
      || typeof (payload as { method?: unknown }).method !== 'string') {
      res.writeHead(400, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({
        jsonrpc: '2.0',
        id: null,
        error: { code: -32600, message: 'Invalid Request' },
      }));
      return;
    }

    const rpc = payload as JsonRpcRequest;
    let response: Record<string, unknown> | undefined;
    try {
      response = await this.handleRpcMethod(sessionId, rpc);
    } catch (error) {
      // A tool that throws still gets an answer: the relay would wait forever.
      response = {
        jsonrpc: '2.0',
        id: rpc.id ?? null,
        error: { code: -32603, message: error instanceof Error ? error.message : String(error) },
      };
    }

    if (response === undefined) {
      // Notification, no content response
      res.writeHead(204);
      res.end();
      return;
    }

    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(response));
  }

  private async handleRpcMethod(
    sessionId: string,
    rpc: JsonRpcRequest,
  ): Promise<Record<string, unknown> | undefined> {
    const id = rpc.id ?? null;
    const capabilities = this.sessions.get(sessionId) ?? {};

    switch (rpc.method) {
      case 'initialize':
        return {
          jsonrpc: '2.0',
          id,
          result: {
            protocolVersion: '2024-11-05',
            capabilities: {
              tools: {},
            },
            serverInfo: {
              name: GRIMOIRE_TOOL_SERVER_NAME,
              version: '2.0.17',
            },
          },
        };

      case 'ping':
        return {
          jsonrpc: '2.0',
          id,
          result: {},
        };

      case 'tools/list': {
        const tools = getGrimoireToolDefinitions(capabilities);
        return {
          jsonrpc: '2.0',
          id,
          result: {
            tools,
          },
        };
      }

      case 'tools/call': {
        const params = rpc.params ?? {};
        const name = typeof params.name === 'string' ? params.name : '';
        const args = (params.arguments && typeof params.arguments === 'object' && !Array.isArray(params.arguments))
          ? (params.arguments as Record<string, unknown>)
          : {};
        const result = await executeGrimoireTool(capabilities, name, args);
        return {
          jsonrpc: '2.0',
          id,
          result,
        };
      }

      default:
        // A notification (no id) is never answered, whatever its method,
        // `notifications/initialized` included. Sent with an id it is a
        // request, and a request is always answered (here, as unknown).
        if (rpc.id === undefined && rpc.method.startsWith('notifications/')) return undefined;
        return {
          jsonrpc: '2.0',
          id,
          error: {
            code: -32601,
            message: `Method not found: ${rpc.method}`,
          },
        };
    }
  }
}
