const assert = require('node:assert/strict');
const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');
const readline = require('node:readline');
const { test } = require('node:test');
const esbuild = require('esbuild');

const TIMEOUT_MS = 10_000;

function loadClientModule(tempDir) {
  const entryPoint = path.resolve(__dirname, '../../helpers/coreClientEntry.ts');
  const outfile = path.join(tempDir, 'core-next-client.cjs');
  esbuild.buildSync({
    entryPoints: [entryPoint],
    bundle: true,
    format: 'cjs',
    platform: 'node',
    target: 'node24',
    outfile,
  });
  return require(outfile);
}

function resolveCoreBinary() {
  const localAppData = process.env.LOCALAPPDATA;
  const cargoTarget = process.env.CARGO_TARGET_DIR
    || path.join(localAppData, 'Grimoire-next-dev', 'artifacts', 'rust-target');
  const binaryPath = path.join(cargoTarget, 'debug', 'grimoire-core.exe');
  assert.ok(fs.existsSync(binaryPath), `grimoire-core.exe must exist at ${binaryPath}`);
  return binaryPath;
}

function withTimeout(promise, message, timeoutMs = TIMEOUT_MS) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(message)), timeoutMs);
    }),
  ]).finally(() => clearTimeout(timer));
}

async function waitUntil(predicate, message, timeoutMs = TIMEOUT_MS) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const result = await predicate();
    if (result) {
      return result;
    }
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  throw new Error(message);
}

function waitForSessionState(session, predicate, message, timeoutMs = TIMEOUT_MS) {
  const current = session.getState();
  if (predicate(current)) {
    return Promise.resolve(current);
  }
  return new Promise((resolve, reject) => {
    let settled = false;
    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        unsubscribe();
        reject(new Error(message));
      }
    }, timeoutMs);
    const unsubscribe = session.subscribe((state) => {
      if (!settled && predicate(state)) {
        settled = true;
        clearTimeout(timer);
        unsubscribe();
        resolve(state);
      }
    });
  });
}

function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error && error.code === 'EPERM';
  }
}

async function assertPortFree(port) {
  const server = net.createServer();
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen({ host: '127.0.0.1', port, exclusive: true }, resolve);
  });
  await new Promise((resolve, reject) => {
    server.close((error) => (error ? reject(error) : resolve()));
  });
}

async function startIsolatedCore(t, { retention } = {}) {
  const parent = fs.realpathSync.native(__dirname);
  const fixtureRoot = fs.mkdtempSync(path.join(parent, '.next-vertical-slice-'));
  const localAppData = path.join(fixtureRoot, 'LocalAppData');
  const devRoot = path.join(localAppData, 'Grimoire-next-dev');
  const dbDir = path.join(devRoot, 'db');
  const binDir = path.join(devRoot, 'artifacts', 'rust-target', 'debug');
  fs.mkdirSync(dbDir, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });

  const isolatedExe = path.join(binDir, 'grimoire-core.exe');
  fs.copyFileSync(resolveCoreBinary(), isolatedExe);

  const dbPath = path.join(dbDir, `core-${crypto.randomUUID()}.sqlite3`);
  const token = crypto.randomBytes(32).toString('hex');
  const env = {
    LOCALAPPDATA: localAppData,
    GRIMOIRE_CORE_TOKEN: token,
    GRIMOIRE_CORE_DB_PATH: dbPath,
  };
  if (retention !== undefined) {
    env.GRIMOIRE_CORE_EVENT_RETENTION = String(retention);
  }

  const child = childProcess.spawn(isolatedExe, ['127.0.0.1:0'], {
    cwd: fixtureRoot,
    env,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let output = '';
  child.stdout.on('data', (chunk) => { output += chunk.toString('utf8'); });
  child.stderr.on('data', (chunk) => { output += chunk.toString('utf8'); });

  const lines = readline.createInterface({ input: child.stdout });
  const closed = new Promise((resolve) => child.once('close', (code, signal) => resolve({ code, signal })));
  const spawnError = new Promise((_, reject) => child.once('error', reject));

  let cleanedUp = false;
  const cleanupDb = () => {
    for (const suffix of ['', '-journal', '-wal', '-shm']) {
      fs.rmSync(dbPath + suffix, { force: true });
    }
  };

  t.after(async () => {
    lines.close();
    if (!cleanedUp && child.exitCode === null) {
      child.kill();
      await withTimeout(closed, 'Core child did not exit during test cleanup.');
    }
    cleanupDb();
    assert.equal(path.dirname(fs.realpathSync.native(fixtureRoot)), parent);
    fs.rmSync(fixtureRoot, { recursive: true, force: true });
  });

  const [bound] = await withTimeout(
    Promise.race([
      once(lines, 'line'),
      closed.then(() => { throw new Error(`Core exited early: ${output}`); }),
      spawnError,
    ]),
    'Core did not announce its listener address.',
  );

  const match = /^127\.0\.0\.1:(\d+)$/.exec(bound.trim());
  assert.ok(match, `Expected loopback bind announcement, got: ${bound}`);
  const port = Number(match[1]);
  const baseUrl = `http://127.0.0.1:${port}`;

  async function readHandleDiagnostics() {
    const res = await fetch(`${baseUrl}/fixtures/diagnostics/handles`, {
      headers: { Authorization: `Bearer ${token}` },
    });
    assert.equal(res.status, 200);
    return res.json();
  }

  async function verifyCleanShutdown() {
    const result = await withTimeout(closed, 'Core did not exit after shutdown.');
    cleanedUp = true;
    lines.close();
    assert.equal(result.code, 0, 'Core must exit with code 0');
    assert.equal(result.signal, null, 'Core must not exit via signal');
    assert.ok(!output.includes(token), 'Core output must never contain the token');
    await assertPortFree(port);
    cleanupDb();
    assert.deepEqual(fs.readdirSync(dbDir), [], 'Temporary DB directory must be empty after cleanup');
  }

  return {
    fixtureRoot,
    baseUrl,
    port,
    token,
    dbDir,
    readHandleDiagnostics,
    verifyCleanShutdown,
  };
}

test('vertical slice: auth, acp-synthetic stream, disconnect/reconnect catch-up, cancel with zero descendants, and clean shutdown', async (t) => {
  const core = await startIsolatedCore(t);
  const { CoreClientSession, CoreHttpClient, CoreHttpError } = loadClientModule(core.fixtureRoot);

  // 1. Wrong token is rejected with 401 and never leaked.
  const wrongToken = 'f'.repeat(64);
  const unauthorizedClient = new CoreHttpClient({ baseUrl: core.baseUrl, token: wrongToken });
  await assert.rejects(
    unauthorizedClient.healthReady(),
    (error) => {
      assert.ok(error instanceof CoreHttpError);
      assert.equal(error.status, 401);
      assert.ok(!error.message.includes(wrongToken));
      return true;
    },
  );

  // 2. Connect TS Client session -> run acp-synthetic -> verify streamed deltas + completed + sessionId.
  const session = new CoreClientSession({ baseUrl: core.baseUrl, token: core.token });
  const observedDeltas = [];
  const unsubscribe = session.subscribe((state) => {
    for (const [runId, text] of Object.entries(state.outputByRunId)) {
      if (text) {
        observedDeltas.push({ runId, text });
      }
    }
  });

  await session.connect();
  assert.equal(session.getState().connectionState, 'connected');

  const firstRun = await session.startRun({
    operationId: 'vs-run-1',
    providerId: 'acp-synthetic',
    prompt: 'hello vertical slice',
  });
  // Idempotent operationId replay must return the same run without duplicating execution.
  const idempotentReplay = await session.startRun({
    threadId: firstRun.thread.id,
    operationId: 'vs-run-1',
    providerId: 'acp-synthetic',
    prompt: 'hello vertical slice',
  });
  assert.equal(idempotentReplay.run.id, firstRun.run.id);

  const afterFirst = await waitForSessionState(
    session,
    (state) => state.runs[firstRun.run.id]?.status === 'completed',
    'First acp-synthetic run did not complete in session projection.',
  );
  assert.equal(afterFirst.outputByRunId[firstRun.run.id], 'acp-echo: hello vertical slice');
  assert.match(afterFirst.runs[firstRun.run.id].sessionId, /^acp-sess-/);
  assert.ok(observedDeltas.some((entry) => entry.runId === firstRun.run.id));

  // 3. Disconnect during active run -> Core completes run -> reconnect -> zero gaps, zero duplicates.
  const secondRun = await session.startRun({
    threadId: firstRun.thread.id,
    operationId: 'vs-run-2',
    providerId: 'acp-synthetic',
    prompt: '[slow-stream] disconnect catch-up test',
  });
  session.disconnect();
  assert.equal(session.getState().connectionState, 'disconnected');

  // Verify Core continues and completes the run while client SSE is disconnected.
  await waitUntil(async () => {
    const view = await session.http.getRun(secondRun.run.id);
    return view.status === 'completed';
  }, 'Second run did not complete on Core while client was disconnected.');

  await session.reconnect();
  const afterReconnect = await waitForSessionState(
    session,
    (state) => state.runs[secondRun.run.id]?.status === 'completed',
    'Reconnected session did not catch up second run completion.',
  );
  assert.equal(
    afterReconnect.outputByRunId[secondRun.run.id],
    'acp-echo: [slow-stream] disconnect catch-up test',
  );
  assert.match(afterReconnect.runs[secondRun.run.id].sessionId, /^acp-sess-/);

  const serverSnapshot = await session.http.getSnapshot();
  assert.equal(afterReconnect.watermark, serverSnapshot.watermark);
  assert.equal(
    afterReconnect.outputByRunId[secondRun.run.id],
    serverSnapshot.runs.find((r) => r.id === secondRun.run.id).outputText,
  );

  // 4. Slow run cancel -> cancelled + zero owned descendants.
  const slowRun = await session.startRun({
    threadId: firstRun.thread.id,
    operationId: 'vs-run-cancel',
    providerId: 'acp-synthetic',
    prompt: '[slow-cancel] wait for cancel',
  });

  const stateWithPids = await waitForSessionState(
    session,
    (state) => /^pids:\d+:\d+/.test(state.outputByRunId[slowRun.run.id] || ''),
    'Slow cancel run did not emit child/grandchild PIDs.',
  );
  const pidMatch = /^pids:(\d+):(\d+)/.exec(stateWithPids.outputByRunId[slowRun.run.id]);
  const childPid = Number(pidMatch[1]);
  const grandchildPid = Number(pidMatch[2]);
  assert.equal(isProcessAlive(childPid), true, 'Child ACP process should be alive before cancel');
  assert.equal(isProcessAlive(grandchildPid), true, 'Grandchild leaf process should be alive before cancel');
  assert.equal((await core.readHandleDiagnostics()).activeJobs, 1);

  const cancelled = await session.cancelRun(slowRun.run.id);
  assert.equal(cancelled.status, 'cancelled');

  await waitUntil(
    () => !isProcessAlive(childPid) && !isProcessAlive(grandchildPid),
    'Owned child and grandchild processes were not reaped after cancel.',
  );
  await waitUntil(async () => {
    const diag = await core.readHandleDiagnostics();
    return diag.activeJobs === 0;
  }, 'Core activeJobs did not return to 0 after cancel.');

  const afterCancel = await waitForSessionState(
    session,
    (state) => state.runs[slowRun.run.id]?.status === 'cancelled',
    'Session did not project cancelled status.',
  );
  assert.equal(afterCancel.runs[slowRun.run.id].status, 'cancelled');

  // 5. Graceful shutdown -> exit 0, port released, DB cleaned up, zero lingering processes.
  unsubscribe();
  const shutdownResponse = await session.shutdown();
  assert.equal(shutdownResponse.status, 'shutting_down');
  assert.equal(session.getState().connectionState, 'disconnected');
  await core.verifyCleanShutdown();
});

test('vertical slice: narrow retention window triggers 410 resync_required -> /snapshot resync -> live continuation', async (t) => {
  const core = await startIsolatedCore(t, { retention: 3 });
  const { CoreClientSession } = loadClientModule(core.fixtureRoot);

  const session = new CoreClientSession({ baseUrl: core.baseUrl, token: core.token });
  await session.connect();

  const run1 = await session.startRun({
    operationId: 'ret-run-1',
    providerId: 'acp-synthetic',
    prompt: 'first run before pruning',
  });
  await waitForSessionState(
    session,
    (state) => state.runs[run1.run.id]?.status === 'completed',
    'Run 1 did not complete.',
  );
  const watermarkBeforeDisconnect = session.getState().watermark;
  assert.ok(watermarkBeforeDisconnect >= 1);

  // Disconnect so our cursor freezes at watermarkBeforeDisconnect.
  session.disconnect();

  // Execute a second run directly via HTTP while disconnected to push watermark beyond retention=3.
  const run2 = await session.http.startRun(run1.thread.id, {
    operationId: 'ret-run-2',
    providerId: 'acp-synthetic',
    prompt: 'second run while disconnected',
  });
  await waitUntil(async () => {
    const view = await session.http.getRun(run2.run.id);
    return view.status === 'completed';
  }, 'Run 2 did not complete on Core.');

  const snapshotBeforeReconnect = await session.http.getSnapshot();
  assert.ok(
    watermarkBeforeDisconnect < snapshotBeforeReconnect.minRetainedSeq - 1,
    `Expected frozen cursor (${watermarkBeforeDisconnect}) to fall before retention window (minRetainedSeq=${snapshotBeforeReconnect.minRetainedSeq})`,
  );

  // Reconnect: Core returns 410 resync_required -> client fetches /snapshot -> resumes stream at new watermark.
  await session.reconnect();
  const afterResync = session.getState();
  assert.equal(afterResync.connectionState, 'connected');
  assert.equal(afterResync.resyncCount, 1);
  assert.equal(afterResync.watermark, snapshotBeforeReconnect.watermark);
  assert.equal(afterResync.runs[run2.run.id]?.status, 'completed');
  assert.equal(afterResync.outputByRunId[run2.run.id], 'acp-echo: second run while disconnected');

  // Continue receiving live events after resync.
  const run3 = await session.startRun({
    threadId: run1.thread.id,
    operationId: 'ret-run-3',
    providerId: 'acp-synthetic',
    prompt: 'third run after resync',
  });
  const afterRun3 = await waitForSessionState(
    session,
    (state) => state.runs[run3.run.id]?.status === 'completed',
    'Run 3 did not stream to completion after resync.',
  );
  assert.equal(afterRun3.outputByRunId[run3.run.id], 'acp-echo: third run after resync');
  assert.match(afterRun3.runs[run3.run.id].sessionId, /^acp-sess-/);

  const shutdownResponse = await session.shutdown();
  assert.equal(shutdownResponse.status, 'shutting_down');
  await core.verifyCleanShutdown();
});
