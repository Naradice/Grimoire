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
  const fixtureRoot = fs.mkdtempSync(path.join(parent, '.next-m2-e2e-'));
  const localAppData = path.join(fixtureRoot, 'LocalAppData');
  const devRoot = path.join(localAppData, 'Grimoire-next-dev');
  const dbDir = path.join(devRoot, 'db');
  const binDir = path.join(devRoot, 'artifacts', 'rust-target', 'debug');
  fs.mkdirSync(dbDir, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });

  const isolatedExe = path.join(binDir, 'grimoire-core.exe');
  fs.copyFileSync(resolveCoreBinary(), isolatedExe);
  const dbPath = path.join(dbDir, `core-${crypto.randomUUID()}.sqlite3`);

  t.after(() => {
    for (const suffix of ['', '-journal', '-wal', '-shm']) {
      try {
        fs.rmSync(`${dbPath}${suffix}`, { force: true });
      } catch {
        // Ignore cleanup errors.
      }
    }
    try {
      fs.rmSync(fixtureRoot, { recursive: true, force: true });
    } catch {
      // Ignore cleanup errors.
    }
  });

  return { fixtureRoot, localAppData, dbPath, isolatedExe };
}

async function startCoreProcess(t, workspace, token) {
  const env = {
    ...process.env,
    LOCALAPPDATA: workspace.localAppData,
    GRIMOIRE_CORE_TOKEN: token,
    GRIMOIRE_CORE_DB_PATH: workspace.dbPath,
  };
  delete env.OBSIDIAN_VAULT;
  delete env.OBSIDIAN_PLUGIN_DIR;

  const child = childProcess.spawn(workspace.isolatedExe, ['127.0.0.1:0'], {
    env,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  const stderrLines = [];
  const rlErr = readline.createInterface({ input: child.stderr });
  rlErr.on('line', (line) => stderrLines.push(line));

  t.after(() => {
    rlErr.close();
    if (child.exitCode === null && !child.killed) {
      try {
        child.kill();
      } catch {
        // Ignore cleanup errors.
      }
    }
  });

  const rlOut = readline.createInterface({ input: child.stdout });
  const boundAddress = await withTimeout(
    new Promise((resolve, reject) => {
      rlOut.once('line', (line) => resolve(line.trim()));
      child.once('exit', (code) => reject(new Error(`Core exited early (${code}): ${stderrLines.join('\n')}`)));
    }),
    'Timed out waiting for grimoire-core.exe to bind loopback port',
  );
  rlOut.close();

  const [, portStr] = boundAddress.split(':');
  const port = Number(portStr);
  assert.ok(Number.isInteger(port) && port > 0, `Invalid bound address: ${boundAddress}`);

  return {
    child,
    port,
    baseUrl: `http://${boundAddress}`,
    stderrLines,
  };
}

async function getHandleDiagnostics(baseUrl, token) {
  const res = await fetch(`${baseUrl}/fixtures/diagnostics/handles`, {
    headers: { Authorization: `Bearer ${token}` },
  });
  assert.equal(res.status, 200);
  return res.json();
}

test('M2 E2E: profile switch preserves agent ID/memoryRefs, agentless run, 100 dormant agents zero CLI, project isolation, session lease 409/release, logical vs OS sandbox', async (t) => {
  const workspace = createIsolatedWorkspace(t);
  const { CoreClientSession, CoreHttpError } = loadClientModule(workspace.fixtureRoot);
  const token = crypto.randomBytes(32).toString('hex');

  const core = await startCoreProcess(t, workspace, token);
  const session = new CoreClientSession({
    baseUrl: core.baseUrl,
    token,
  });
  t.after(() => session.disconnect());
  await session.connect();

  // 1. Setup Profiles (2 providers), Role, and two Projects with distinct isolation modes.
  await session.createProfile({
    id: 'm2-e2e-prof-acp',
    name: 'M2 E2E ACP',
    providerId: 'acp-synthetic',
    model: 'acp-1',
    permissionMode: 'workspace_write',
  });
  await session.createProfile({
    id: 'm2-e2e-prof-cli',
    name: 'M2 E2E CLI',
    providerId: 'cli-ndjson-synthetic',
    model: 'cli-1',
    permissionMode: 'workspace_write',
  });
  await session.createRole({
    id: 'm2-e2e-role',
    name: 'M2 E2E Role',
    knowledgeRefPath: 'roles/m2-e2e.md',
  });

  const projAlpha = await session.createProject({
    id: 'm2-proj-alpha',
    name: 'Project Alpha',
    rootScopePath: 'projects/alpha',
    isolationMode: 'job_object_process',
    defaultRoleId: 'm2-e2e-role',
    authorizedMemoryRefs: ['memory/alpha-core.md'],
  });
  assert.equal(projAlpha.isolationBoundary.logicalSeparation, true);
  assert.equal(projAlpha.isolationBoundary.osSandbox, false);
  assert.equal(projAlpha.isolationBoundary.processOwnership, 'windows_job_object');
  assert.match(projAlpha.isolationBoundary.summary, /no OS sandbox/i);

  const projAlphaIso = await session.getProjectIsolation('m2-proj-alpha');
  assert.deepEqual(projAlphaIso, projAlpha.isolationBoundary);

  const projBeta = await session.createProject({
    id: 'm2-proj-beta',
    name: 'Project Beta',
    rootScopePath: 'projects/beta',
    isolationMode: 'logical_only',
    authorizedMemoryRefs: ['memory/beta-secret.md'],
  });
  assert.equal(projBeta.isolationBoundary.logicalSeparation, true);
  assert.equal(projBeta.isolationBoundary.osSandbox, false);

  // 2. Create persistent Agent in Alpha, run on ACP, switch to CLI, verify ID & memoryRefs preserved.
  const agentAlpha = await session.createAgent({
    id: 'm2-agent-alpha',
    name: 'Alpha Agent',
    projectId: 'm2-proj-alpha',
    roleId: 'm2-e2e-role',
    profileId: 'm2-e2e-prof-acp',
    memoryRefs: ['memory/alpha-core.md', 'memory/alpha-notes.md'],
    status: 'active',
  });
  assert.equal(agentAlpha.id, 'm2-agent-alpha');

  const run1 = await session.startRun({
    operationId: 'op-m2-e2e-1',
    projectId: 'm2-proj-alpha',
    agentId: 'm2-agent-alpha',
    prompt: 'first run on acp',
  });
  await waitForSessionState(
    session,
    (s) => s.runs[run1.run.id]?.status === 'completed',
    'Timed out waiting for run1 completion',
  );
  const snap1 = await session.getRunSnapshot(run1.run.id);
  assert.equal(snap1.projectId, 'm2-proj-alpha');
  assert.equal(snap1.agentId, 'm2-agent-alpha');
  assert.equal(snap1.providerId, 'acp-synthetic');
  assert.deepEqual(snap1.memoryRefs, ['memory/alpha-core.md', 'memory/alpha-notes.md']);
  assert.equal(snap1.isolationBoundary.logicalSeparation, true);
  assert.equal(snap1.isolationBoundary.osSandbox, false);

  // Switch Agent profile to cli-ndjson-synthetic.
  const switched = await session.updateAgent('m2-agent-alpha', {
    profileId: 'm2-e2e-prof-cli',
  });
  assert.equal(switched.id, 'm2-agent-alpha');
  assert.deepEqual(switched.memoryRefs, ['memory/alpha-core.md', 'memory/alpha-notes.md']);
  assert.equal(switched.version, 2);

  const run2 = await session.startRun({
    threadId: run1.thread.id,
    operationId: 'op-m2-e2e-2',
    agentId: 'm2-agent-alpha',
    prompt: 'second run on cli',
  });
  await waitForSessionState(
    session,
    (s) => s.runs[run2.run.id]?.status === 'completed',
    'Timed out waiting for run2 completion',
  );
  const snap2 = await session.getRunSnapshot(run2.run.id);
  assert.equal(snap2.agentId, 'm2-agent-alpha');
  assert.equal(snap2.agentVersion, 2);
  assert.equal(snap2.providerId, 'cli-ndjson-synthetic');
  assert.deepEqual(snap2.memoryRefs, ['memory/alpha-core.md', 'memory/alpha-notes.md']);

  // 3. Agentless run compatibility + unscoped isolation boundary.
  const agentlessRun = await session.startRun({
    operationId: 'op-m2-e2e-agentless',
    providerId: 'acp-synthetic',
    prompt: 'agentless compat check',
  });
  await waitForSessionState(
    session,
    (s) => s.runs[agentlessRun.run.id]?.status === 'completed',
    'Timed out waiting for agentless run completion',
  );
  const agentlessSnap = await session.getRunSnapshot(agentlessRun.run.id);
  assert.equal(agentlessSnap.projectId, null);
  assert.equal(agentlessSnap.agentId, null);
  assert.equal(agentlessSnap.isolationBoundary.logicalSeparation, false);
  assert.equal(agentlessSnap.isolationBoundary.osSandbox, false);

  // 4. 100 dormant agents spawn zero CLI processes.
  const diagBeforeDormant = await getHandleDiagnostics(core.baseUrl, token);
  assert.equal(diagBeforeDormant.activeJobs, 0);

  for (let i = 0; i < 100; i += 1) {
    await session.createAgent({
      id: `m2-dormant-${String(i).padStart(3, '0')}`,
      name: `Dormant ${i}`,
      projectId: 'm2-proj-beta',
      status: 'dormant',
    });
  }
  const betaAgents = await session.listAgents('m2-proj-beta');
  assert.equal(betaAgents.length, 100);
  const alphaAgents = await session.listAgents('m2-proj-alpha');
  assert.equal(alphaAgents.length, 1);

  const diagAfterDormant = await getHandleDiagnostics(core.baseUrl, token);
  assert.equal(diagAfterDormant.activeJobs, 0);

  // 5. Project isolation: cross-project agent & memoryRef rejected with 403 project_scope_violation.
  await assert.rejects(
    () => session.startRun({
      threadId: run1.thread.id,
      operationId: 'op-m2-e2e-cross-agent',
      providerId: 'acp-synthetic',
      agentId: 'm2-dormant-000',
      prompt: 'cross project agent',
    }),
    (err) => err instanceof CoreHttpError && err.status === 403 && err.code === 'project_scope_violation',
  );

  await assert.rejects(
    () => session.startRun({
      threadId: run1.thread.id,
      operationId: 'op-m2-e2e-cross-mem',
      providerId: 'acp-synthetic',
      agentId: 'm2-agent-alpha',
      memoryRefs: ['memory/beta-secret.md'],
      prompt: 'cross project memory',
    }),
    (err) => err instanceof CoreHttpError && err.status === 403 && err.code === 'project_scope_violation',
  );

  const alphaScopedSnap = await session.getSnapshot('m2-proj-alpha');
  assert.equal(alphaScopedSnap.threads.every((th) => th.projectId === 'm2-proj-alpha'), true);
  assert.equal(alphaScopedSnap.runs.every((r) => r.projectId === 'm2-proj-alpha'), true);

  // 6. Session lease conflict (409) during concurrent write and release on cancel.
  const seededRun = await session.getRun(agentlessRun.run.id);
  const nativeSessionId = seededRun.run.sessionId;
  assert.ok(nativeSessionId, 'Seeded run must have a native sessionId');

  const holdingRun = await session.startRun({
    operationId: 'op-m2-e2e-lease-hold',
    providerId: 'acp-synthetic',
    resumeSessionId: nativeSessionId,
    prompt: '[slow-cancel] hold lease in e2e',
  });
  await waitForSessionState(
    session,
    (s) => s.runs[holdingRun.run.id]?.status === 'running',
    'Timed out waiting for holdingRun to reach running',
  );

  const activeLeases = await session.listSessionLeases();
  assert.equal(activeLeases.length, 1);
  assert.equal(activeLeases[0].nativeSessionId, nativeSessionId);

  await assert.rejects(
    () => session.startRun({
      operationId: 'op-m2-e2e-lease-conflict',
      providerId: 'acp-synthetic',
      resumeSessionId: nativeSessionId,
      prompt: 'concurrent write must fail',
    }),
    (err) => err instanceof CoreHttpError && err.status === 409 && err.code === 'session_lease_conflict',
  );

  const cancelled = await session.cancelRun(holdingRun.run.id);
  assert.equal(cancelled.status, 'cancelled');
  assert.equal((await session.listSessionLeases()).length, 0);

  const followUpRun = await session.startRun({
    operationId: 'op-m2-e2e-lease-followup',
    providerId: 'acp-synthetic',
    resumeSessionId: nativeSessionId,
    prompt: 'follow-up after lease release',
  });
  await waitForSessionState(
    session,
    (s) => s.runs[followUpRun.run.id]?.status === 'completed',
    'Timed out waiting for followUpRun completion',
  );
  assert.equal((await session.listSessionLeases()).length, 0);

  // Clean shutdown & port release.
  session.disconnect();
  await session.http.shutdown();
  await withTimeout(once(core.child, 'exit'), 'Timed out waiting for core shutdown');
  await assertPortFree(core.port);
});
