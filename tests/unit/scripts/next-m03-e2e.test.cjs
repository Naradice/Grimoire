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
const {
  createBackup,
  loadLegacyImportPayload,
  restoreBackup,
  sha256File,
} = require('../../../scripts/next-dev-migration.cjs');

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
    await new Promise((resolve) => setTimeout(resolve, 30));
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

function createIsolatedWorkspace(t) {
  const parent = fs.realpathSync.native(__dirname);
  const fixtureRoot = fs.mkdtempSync(path.join(parent, '.next-m03-e2e-'));
  const localAppData = path.join(fixtureRoot, 'LocalAppData');
  const devRoot = path.join(localAppData, 'Grimoire-next-dev');
  const dbDir = path.join(devRoot, 'db');
  const vaultDir = path.join(devRoot, 'vault');
  const legacyDir = path.join(devRoot, 'legacy-export');
  const binDir = path.join(devRoot, 'artifacts', 'rust-target', 'debug');
  fs.mkdirSync(dbDir, { recursive: true });
  fs.mkdirSync(vaultDir, { recursive: true });
  fs.mkdirSync(legacyDir, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });

  const isolatedExe = path.join(binDir, 'grimoire-core.exe');
  fs.copyFileSync(resolveCoreBinary(), isolatedExe);
  const dbPath = path.join(dbDir, `core-${crypto.randomUUID()}.sqlite3`);

  t.after(() => {
    for (const suffix of ['', '-journal', '-wal', '-shm']) {
      fs.rmSync(dbPath + suffix, { force: true });
    }
    fs.rmSync(fixtureRoot, { recursive: true, force: true });
  });

  return { fixtureRoot, localAppData, devRoot, dbDir, vaultDir, legacyDir, isolatedExe, dbPath };
}

async function launchCore(workspace) {
  const token = crypto.randomBytes(32).toString('hex');
  const child = childProcess.spawn(workspace.isolatedExe, ['127.0.0.1:0'], {
    cwd: workspace.fixtureRoot,
    env: {
      LOCALAPPDATA: workspace.localAppData,
      GRIMOIRE_CORE_TOKEN: token,
      GRIMOIRE_CORE_DB_PATH: workspace.dbPath,
    },
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  let output = '';
  child.stdout.on('data', (chunk) => { output += chunk.toString('utf8'); });
  child.stderr.on('data', (chunk) => { output += chunk.toString('utf8'); });

  const lines = readline.createInterface({ input: child.stdout });
  const closed = new Promise((resolve) => child.once('close', (code, signal) => resolve({ code, signal })));
  const spawnError = new Promise((_, reject) => child.once('error', reject));

  const [bound] = await withTimeout(
    Promise.race([
      once(lines, 'line'),
      closed.then(({ code }) => { throw new Error(`Core exited early (${code}): ${output}`); }),
      spawnError,
    ]),
    'Core did not announce loopback listener',
  );
  const baseUrl = `http://${bound.trim()}`;
  const port = Number(new URL(baseUrl).port);

  const stop = async (httpClient) => {
    lines.close();
    try {
      if (httpClient && child.exitCode === null) {
        try {
          await httpClient.shutdown();
        } catch {
          // Fall back to kill below if already stopping.
        }
      }
      if (child.exitCode === null) {
        const result = await Promise.race([
          closed,
          new Promise((resolve) => setTimeout(() => resolve(null), 3000)),
        ]);
        if (result === null && child.exitCode === null) {
          child.kill();
          await withTimeout(closed, 'Core did not exit after kill');
        }
      } else {
        await closed;
      }
    } finally {
      assert.ok(!output.includes(token), 'Core output must never leak auth token');
    }
    await assertPortFree(port);
  };

  return { baseUrl, token, port, child, stop };
}

test('M0.3 E2E (a): idempotent legacy import (0 duplicates) and verified backup/restore rollback', async (t) => {
  const ws = createIsolatedWorkspace(t);
  const { CoreHttpClient } = loadClientModule(ws.fixtureRoot);

  // Prepare synthetic Vault note + legacy Grimoire JSON files inside isolated devRoot.
  const noteFile = path.join(ws.vaultDir, 'baseline.md');
  fs.writeFileSync(noteFile, '# Baseline Note\nOriginal state.\n', 'utf8');

  const threadsJsonPath = path.join(ws.legacyDir, 'threads.json');
  const inboxJsonPath = path.join(ws.legacyDir, 'inbox.json');
  fs.writeFileSync(
    threadsJsonPath,
    JSON.stringify({
      threads: [
        {
          id: 'legacy-thread-parent',
          runs: [
            {
              id: 'legacy-run-parent',
              status: 'completed',
              providerId: 'acp-synthetic',
              sessionId: 'legacy-sess-1',
              outputText: 'Legacy parent output',
            },
          ],
        },
        {
          id: 'legacy-thread-child',
          parentThreadId: 'legacy-thread-parent',
          runs: [
            {
              id: 'legacy-run-child',
              status: 'completed',
              providerId: 'acp-synthetic',
              outputText: 'Legacy child output',
            },
          ],
        },
      ],
    }),
    'utf8',
  );
  fs.writeFileSync(
    inboxJsonPath,
    JSON.stringify({
      items: [
        {
          externalId: 'legacy-inbox-1',
          threadId: 'legacy-thread-parent',
          question: 'Confirm migration?',
          answer: 'Confirmed',
          revision: 2,
          status: 'answered',
        },
      ],
    }),
    'utf8',
  );

  // Start Core once to initialize an empty Core SQLite DB, then shut down cleanly for pre-migration backup.
  let core = await launchCore(ws);
  let client = new CoreHttpClient({ baseUrl: core.baseUrl, token: core.token });
  const initialSnapshot = await client.getSnapshot();
  assert.equal(initialSnapshot.threads.length, 0);
  await core.stop(client);

  // Create pre-migration backup of Core DB + isolated Vault + legacy export.
  const backupDir = path.join(ws.devRoot, 'backups', 'pre-m03-migration');
  const preDbHash = sha256File(ws.dbPath).sha256;
  const preNoteHash = sha256File(noteFile).sha256;
  const backup = createBackup({
    devRoot: ws.devRoot,
    backupDir,
    label: 'pre-m03-migration',
    targets: [
      { name: 'core_db', path: ws.dbPath },
      { name: 'vault', path: ws.vaultDir },
      { name: 'legacy', path: ws.legacyDir },
    ],
  });
  assert.ok(fs.existsSync(backup.manifestPath));
  assert.ok(backup.manifest.files.length >= 4);

  // Start Core, run idempotent import twice, and mutate vault note.
  core = await launchCore(ws);
  client = new CoreHttpClient({ baseUrl: core.baseUrl, token: core.token });
  const payload = loadLegacyImportPayload({
    devRoot: ws.devRoot,
    threadsJsonPath,
    inboxJsonPath,
  });

  const firstImport = await client.importLegacyData(payload);
  assert.deepEqual(firstImport, {
    threadsImported: 2,
    threadsSkipped: 0,
    runsImported: 2,
    runsSkipped: 0,
    inboxImported: 1,
    inboxSkipped: 0,
  });

  const secondImport = await client.importLegacyData(payload);
  assert.deepEqual(secondImport, {
    threadsImported: 0,
    threadsSkipped: 2,
    runsImported: 0,
    runsSkipped: 2,
    inboxImported: 0,
    inboxSkipped: 1,
  });

  const afterImportSnap = await client.getSnapshot();
  assert.equal(afterImportSnap.threads.length, 2);
  assert.equal(afterImportSnap.runs.length, 2);
  assert.equal((afterImportSnap.inbox ?? []).length, 1);

  // Mutate vault note and add an extra file after backup.
  await client.writeKnowledgeNote({
    path: 'baseline.md',
    content: '# Baseline Note\nModified after migration.\n',
    expectedRevision: preNoteHash,
  });
  await client.writeKnowledgeNote({
    path: 'post-migration-extra.md',
    content: '# Extra Note\n',
    expectedRevision: null,
  });
  assert.notEqual(sha256File(noteFile).sha256, preNoteHash);
  await core.stop(client);

  // Restore backup (rollback) and verify exact match with pre-migration state.
  const restored = restoreBackup({ devRoot: ws.devRoot, backupDir });
  assert.equal(restored.verified, true);
  assert.ok(restored.removedExtraFiles >= 1);
  assert.equal(sha256File(ws.dbPath).sha256, preDbHash);
  assert.equal(sha256File(noteFile).sha256, preNoteHash);
  assert.equal(fs.existsSync(path.join(ws.vaultDir, 'post-migration-extra.md')), false);

  // Restart Core on restored DB and confirm pre-migration empty state is restored.
  core = await launchCore(ws);
  client = new CoreHttpClient({ baseUrl: core.baseUrl, token: core.token });
  const rolledBackSnap = await client.getSnapshot();
  assert.equal(rolledBackSnap.threads.length, 0);
  assert.equal(rolledBackSnap.runs.length, 0);
  assert.equal((rolledBackSnap.inbox ?? []).length, 0);
  await core.stop(client);
});

test('M0.3 E2E (b): child completion, parent notification, and Inbox answer during Client disconnect converge cleanly on reconnect', async (t) => {
  const ws = createIsolatedWorkspace(t);
  const { CoreClientSession, CoreHttpClient } = loadClientModule(ws.fixtureRoot);
  const core = await launchCore(ws);

  const session = new CoreClientSession({
    baseUrl: core.baseUrl,
    token: core.token,
  });
  // Separate operator/backend client simulating Core-side activity while the UI Client is disconnected.
  const backendClient = new CoreHttpClient({
    baseUrl: core.baseUrl,
    token: core.token,
  });

  try {
    // Create the synthetic parent fixture thread & run via Core HTTP API.
    const createParentRes = await fetch(`${core.baseUrl}/fixtures/thread-run`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${core.token}` },
    });
    assert.equal(createParentRes.status, 201);

    await session.connect();
    const childRun = await session.spawnChild('synthetic-thread', 'op-spawn-m03');
    assert.equal(childRun.thread.parentThreadId, 'synthetic-thread');

    // Disconnect UI Client completely.
    session.disconnect();
    assert.equal(session.getState().connectionState, 'disconnected');

    // While UI Client is disconnected: advance child to finalizing, complete child (enqueues parent notification),
    // create Local Inbox question, accept answer, and wait for Core delivery worker to reconcile both deliveries.
    for (let i = 0; i < 5; i += 1) {
      await backendClient.advanceChild('synthetic-thread', childRun.run.id);
    }
    const completedChild = await backendClient.completeChild(
      'synthetic-thread',
      childRun.run.id,
      'op-complete-m03',
    );
    assert.equal(completedChild.status, 'completed');

    const question = await backendClient.createInboxQuestion('synthetic-thread', {
      operationId: 'op-ask-m03',
      question: 'Approve child completion?',
    });
    const answered = await backendClient.answerInboxQuestion('synthetic-thread', question.externalId, {
      operationId: 'op-answer-m03',
      expectedRevision: question.revision,
      answer: 'Approved offline',
    });
    assert.equal(answered.status, 'answered');

    // Wait for Core delivery worker to deliver both child_completed and inbox_answered intents.
    const deliveredIntents = await waitUntil(async () => {
      const list = await backendClient.listDeliveries('synthetic-thread');
      return list.length === 2 && list.every((item) => item.status === 'delivered') ? list : null;
    }, 'Core did not reconcile both deliveries while Client was disconnected');

    assert.equal(deliveredIntents.length, 2);
    assert.ok(deliveredIntents.every((item) => item.attempts === 1));

    // Reconnect UI Client and verify full convergence with Core snapshot and zero duplicate deliveries.
    await session.reconnect();
    const converged = await waitForSessionState(
      session,
      (state) =>
        state.runs[childRun.run.id]?.status === 'completed'
        && state.inbox[question.externalId]?.status === 'answered'
        && state.inbox[question.externalId]?.answer === 'Approved offline'
        && Object.keys(state.deliveries).length === 2,
      'Client session did not converge with Core events after reconnect',
    );

    const coreSnapshot = await backendClient.getSnapshot();
    assert.equal(converged.watermark, coreSnapshot.watermark);
    assert.equal(converged.runs[childRun.run.id]?.status, 'completed');
    assert.deepEqual(converged.inbox[question.externalId], {
      externalId: question.externalId,
      threadId: 'synthetic-thread',
      question: 'Approve child completion?',
      answer: 'Approved offline',
      revision: 2,
      status: 'answered',
    });
    assert.equal((coreSnapshot.deliveries ?? []).length, 2);
    assert.equal(Object.keys(converged.deliveries).length, 2);
  } finally {
    session.disconnect();
    await core.stop(backendClient);
  }
});

test('M0.3 E2E (c): Obsidian-independent Knowledge read/conditional update and non-destructive 409 conflict', async (t) => {
  const ws = createIsolatedWorkspace(t);
  const { CoreClientSession, CoreHttpError } = loadClientModule(ws.fixtureRoot);
  const core = await launchCore(ws);
  const session = new CoreClientSession({
    baseUrl: core.baseUrl,
    token: core.token,
  });

  try {
    await session.connect();

    // Create note while Obsidian is not running.
    const created = await session.writeKnowledgeNote({
      path: 'knowledge/m03-note.md',
      content: '# M0.3 Knowledge\nLine 1\n',
      expectedRevision: null,
    });
    assert.equal(created.path, 'knowledge/m03-note.md');
    assert.equal(created.revision.length, 64);

    // Read back and verify revision matches.
    const readBack = await session.readKnowledgeNote('knowledge/m03-note.md');
    assert.equal(readBack.content, '# M0.3 Knowledge\nLine 1\n');
    assert.equal(readBack.revision, created.revision);

    // Conditional update with current revision succeeds.
    const updated = await session.writeKnowledgeNote({
      path: 'knowledge/m03-note.md',
      content: '# M0.3 Knowledge\nLine 1\nLine 2\n',
      expectedRevision: readBack.revision,
    });
    assert.notEqual(updated.revision, created.revision);

    // Conflicting update with stale revision is rejected with 409 Conflict and file stays intact.
    let conflictError = null;
    try {
      await session.writeKnowledgeNote({
        path: 'knowledge/m03-note.md',
        content: '# Corrupted Stale Overwrite\n',
        expectedRevision: created.revision,
      });
    } catch (error) {
      conflictError = error;
    }
    assert.ok(conflictError instanceof CoreHttpError);
    assert.equal(conflictError.status, 409);
    assert.equal(conflictError.code, 'revision_conflict');

    const diskContent = fs.readFileSync(path.join(ws.vaultDir, 'knowledge', 'm03-note.md'), 'utf8');
    assert.equal(diskContent, '# M0.3 Knowledge\nLine 1\nLine 2\n');
  } finally {
    session.disconnect();
    await core.stop(session.http);
  }
});
