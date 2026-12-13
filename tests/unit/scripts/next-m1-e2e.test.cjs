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
  const fixtureRoot = fs.mkdtempSync(path.join(parent, '.next-m1-e2e-'));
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

test('M1 E2E: same role across two providers, child override, fail-closed rejections, and non-destructive restart', async (t) => {
  const workspace = createIsolatedWorkspace(t);
  const { CoreClientSession, CoreHttpError } = loadClientModule(workspace.fixtureRoot);
  const token = crypto.randomBytes(32).toString('hex');

  const core1 = await startCoreProcess(t, workspace, token);
  const session1 = new CoreClientSession({
    baseUrl: core1.baseUrl,
    token,
  });
  t.after(() => session1.disconnect());
  await session1.connect();

  // 1. Create two profiles backed by two distinct providers + one role.
  const profAcp = await session1.createProfile({
    id: 'm1-prof-acp',
    name: 'M1 ACP Profile',
    providerId: 'acp-synthetic',
    model: 'acp-m1',
    reasoning: 'high',
    permissionMode: 'workspace_write',
    maxChildren: 1,
    requiredCapabilities: ['supportsCancel', 'sessionIsolation'],
  });
  assert.equal(profAcp.version, 1);
  assert.equal(profAcp.status, 'active');

  const profCli = await session1.createProfile({
    id: 'm1-prof-cli',
    name: 'M1 CLI Profile',
    providerId: 'cli-ndjson-synthetic',
    model: 'cli-m1',
    reasoning: 'medium',
    permissionMode: 'workspace_write',
    requiredCapabilities: ['supportsCancel', 'supportsResume'],
  });
  assert.equal(profCli.version, 1);

  const profUnsupported = await session1.createProfile({
    id: 'm1-prof-unsupported',
    name: 'M1 Unsupported Cap',
    providerId: 'acp-synthetic',
    requiredCapabilities: ['unverified_capability_xyz'],
  });
  assert.equal(profUnsupported.id, 'm1-prof-unsupported');

  const roleDev = await session1.createRole({
    id: 'm1-role-dev',
    name: 'M1 Developer',
    knowledgeRefPath: 'Development/policies/Role Developer.md',
    defaultProfileId: 'm1-prof-acp',
    allowedProfileIds: ['m1-prof-acp', 'm1-prof-cli'],
    maxSpawnDepth: 1,
    maxChildren: 1,
  });
  assert.equal(roleDev.version, 1);

  // 2. Execute same role with default profile (acp-synthetic) and explicit second profile (cli-ndjson-synthetic).
  const acpRun = await session1.startRun({
    threadId: 'm1-thread-acp',
    createThreadIfMissing: true,
    operationId: 'op-e2e-acp',
    roleId: 'm1-role-dev',
    prompt: 'm1 acp execution',
  });
  await waitForSessionState(
    session1,
    (s) => s.runs[acpRun.run.id]?.status === 'completed',
    'ACP run did not complete',
  );
  const acpSnap = await session1.getRunSnapshot(acpRun.run.id);
  assert.equal(acpSnap.providerId, 'acp-synthetic');
  assert.equal(acpSnap.profileId, 'm1-prof-acp');
  assert.equal(acpSnap.profileVersion, 1);
  assert.equal(acpSnap.roleId, 'm1-role-dev');
  assert.equal(acpSnap.roleVersion, 1);
  assert.equal(acpSnap.model, 'acp-m1');
  assert.equal(acpSnap.knowledgeRefPath, 'Development/policies/Role Developer.md');

  const cliRun = await session1.startRun({
    threadId: 'm1-thread-cli',
    createThreadIfMissing: true,
    operationId: 'op-e2e-cli',
    roleId: 'm1-role-dev',
    profileId: 'm1-prof-cli',
    prompt: 'm1 cli execution',
  });
  await waitForSessionState(
    session1,
    (s) => s.runs[cliRun.run.id]?.status === 'completed',
    'CLI run did not complete',
  );
  const cliSnap = await session1.getRunSnapshot(cliRun.run.id);
  assert.equal(cliSnap.providerId, 'cli-ndjson-synthetic');
  assert.equal(cliSnap.profileId, 'm1-prof-cli');
  assert.equal(cliSnap.profileVersion, 1);
  assert.equal(cliSnap.roleId, 'm1-role-dev');
  assert.equal(cliSnap.roleVersion, 1);

  // 3. Explicit child profile override (parent used m1-prof-acp, child explicitly uses m1-prof-cli).
  const childThread = await session1.createThread({
    threadId: 'm1-child-1',
    parentThreadId: 'm1-thread-acp',
  });
  assert.equal(childThread.parentThreadId, 'm1-thread-acp');

  const childRun = await session1.startRun({
    threadId: childThread.id,
    operationId: 'op-e2e-child',
    roleId: 'm1-role-dev',
    profileId: 'm1-prof-cli',
    prompt: 'child override execution',
  });
  await waitForSessionState(
    session1,
    (s) => s.runs[childRun.run.id]?.status === 'completed',
    'Child run did not complete',
  );
  const childSnap = await session1.getRunSnapshot(childRun.run.id);
  assert.equal(childSnap.profileId, 'm1-prof-cli');
  assert.equal(childSnap.providerId, 'cli-ndjson-synthetic');
  assert.equal(childSnap.spawnSource, 'child_spawn');

  // 4. Fail-closed rejections: maxChildren, maxSpawnDepth, unsupported required constraint, disallowed profile.
  await assert.rejects(
    () => session1.createThread({ threadId: 'm1-child-2', parentThreadId: 'm1-thread-acp' }),
    (err) => err instanceof CoreHttpError && err.status === 403 && err.code === 'limit_exceeded',
  );
  await assert.rejects(
    () => session1.createThread({ threadId: 'm1-grandchild', parentThreadId: 'm1-child-1' }),
    (err) => err instanceof CoreHttpError && err.status === 403 && err.code === 'limit_exceeded',
  );
  await assert.rejects(
    () => session1.startRun({
      threadId: 'm1-thread-acp',
      operationId: 'op-e2e-bad-cap',
      profileId: 'm1-prof-unsupported',
      prompt: 'should be rejected',
    }),
    (err) => err instanceof CoreHttpError
      && err.status === 403
      && err.code === 'unsupported_required_constraint',
  );
  await assert.rejects(
    () => session1.startRun({
      threadId: 'm1-thread-acp',
      operationId: 'op-e2e-not-allowed',
      roleId: 'm1-role-dev',
      profileId: 'm1-prof-unsupported',
      prompt: 'should be rejected',
    }),
    (err) => err instanceof CoreHttpError && err.status === 403 && err.code === 'profile_not_allowed',
  );

  // 5. Create & answer an Inbox question on m1-thread-acp before mutating/deprecating profile.
  const q = await session1.createInboxQuestion('m1-thread-acp', {
    operationId: 'op-e2e-ask',
    question: 'Keep inbox across profile deprecation?',
  });
  const ans = await session1.answerInboxQuestion('m1-thread-acp', q.externalId, {
    operationId: 'op-e2e-ans',
    expectedRevision: q.revision,
    answer: 'Confirmed',
  });
  assert.equal(ans.status, 'answered');

  // 6. Update & deprecate m1-prof-acp, verify deprecated profile is rejected with 409.
  const updatedProf = await session1.updateProfile('m1-prof-acp', {
    name: 'M1 ACP Profile v2',
    providerId: 'cli-ndjson-synthetic',
    model: 'cli-m2',
  });
  assert.equal(updatedProf.version, 2);

  const deprecatedProf = await session1.deprecateProfile('m1-prof-acp');
  assert.equal(deprecatedProf.status, 'deprecated');
  assert.equal(deprecatedProf.version, 3);

  await assert.rejects(
    () => session1.startRun({
      threadId: 'm1-thread-acp',
      operationId: 'op-e2e-deprecated',
      profileId: 'm1-prof-acp',
      prompt: 'should be rejected',
    }),
    (err) => err instanceof CoreHttpError && err.status === 409 && err.code === 'profile_deprecated',
  );

  // 7. Shutdown Core and restart against the same DB; verify snapshot, threads, runs, and inbox are intact.
  await session1.shutdown();
  await withTimeout(once(core1.child, 'exit'), 'Core 1 did not exit cleanly');
  await assertPortFree(core1.port);

  const core2 = await startCoreProcess(t, workspace, token);
  const session2 = new CoreClientSession({
    baseUrl: core2.baseUrl,
    token,
  });
  t.after(() => session2.disconnect());
  const state2 = await session2.connect();

  assert.equal(state2.threads['m1-thread-acp']?.id, 'm1-thread-acp');
  assert.equal(state2.threads['m1-child-1']?.parentThreadId, 'm1-thread-acp');
  assert.equal(state2.runs[acpRun.run.id]?.status, 'completed');
  assert.equal(state2.inbox[q.externalId]?.answer, 'Confirmed');

  const acpSnapAfter = await session2.getRunSnapshot(acpRun.run.id);
  assert.deepEqual(acpSnapAfter, acpSnap);

  await session2.shutdown();
  await withTimeout(once(core2.child, 'exit'), 'Core 2 did not exit cleanly');
  await assertPortFree(core2.port);
  assert.ok(!core1.stderrLines.join('\n').includes(token));
  assert.ok(!core2.stderrLines.join('\n').includes(token));
});
