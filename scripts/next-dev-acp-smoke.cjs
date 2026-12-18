const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const readline = require('node:readline');
const { checkDevelopmentEnvironment } = require('./next-dev-preflight.cjs');

const WORKTREE = 'C:\\AIWS\\tools\\obsidian_plugins\\Grimoire';
const HTTP_TIMEOUT_MS = 10_000;
const RUN_COMPLETE_TIMEOUT_MS = 90_000;
const RUN_START_TIMEOUT_MS = 30_000;

function resolveCoreBinary(manifest, env) {
  const artifacts = manifest.artifactDirectory;
  const target = env.CARGO_TARGET_DIR || path.join(artifacts, 'rust-target');
  const executable = path.join(target, 'debug', 'grimoire-core.exe');
  if (!fs.existsSync(executable)) {
    throw new Error(`Core executable not found at ${executable}`);
  }
  return executable;
}

function resolveAgyBinary(env) {
  const bin = env.GRIMOIRE_CORE_AGY_BIN || path.join(env.LOCALAPPDATA, 'agy', 'bin', 'agy.EXE');
  if (!fs.existsSync(bin)) {
    throw new Error(`agy executable not found at ${bin}`);
  }
  return bin;
}

function requestJson(agent, hostname, port, token, method, route, body = null) {
  return new Promise((resolve, reject) => {
    const payload = body === null ? null : JSON.stringify(body);
    const headers = {};
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    if (payload !== null) {
      headers['Content-Type'] = 'application/json';
      headers['Content-Length'] = Buffer.byteLength(payload);
    }
    const req = http.request(
      {
        agent,
        hostname,
        port,
        method,
        path: route,
        headers,
        signal: AbortSignal.timeout(HTTP_TIMEOUT_MS),
      },
      async (res) => {
        try {
          let raw = '';
          res.setEncoding('utf8');
          for await (const chunk of res) {
            raw += chunk;
          }
          resolve({
            status: res.statusCode,
            body: raw ? JSON.parse(raw) : null,
          });
        } catch (err) {
          reject(new Error(`Failed to parse Core response on ${method} ${route}: ${err.message}`));
        }
      },
    );
    req.once('error', (err) => reject(new Error(`Core HTTP request failed (${method} ${route}): ${err.message}`)));
    if (payload !== null) {
      req.write(payload);
    }
    req.end();
  });
}

function openSseStream(hostname, port, token, onEvent) {
  const controller = new AbortController();
  const req = http.request(
    {
      hostname,
      port,
      method: 'GET',
      path: '/events/stream?cursor=0',
      headers: {
        Authorization: `Bearer ${token}`,
        Accept: 'text/event-stream',
      },
      signal: controller.signal,
    },
    (res) => {
      if (res.statusCode !== 200) {
        onEvent({ __sseError: new Error(`SSE stream returned HTTP ${res.statusCode}`) });
        return;
      }
      res.setEncoding('utf8');
      let buffer = '';
      res.on('data', (chunk) => {
        buffer += chunk.replace(/\r\n/g, '\n');
        let sep;
        while ((sep = buffer.indexOf('\n\n')) !== -1) {
          const block = buffer.slice(0, sep);
          buffer = buffer.slice(sep + 2);
          let dataLines = [];
          for (const line of block.split('\n')) {
            if (line.startsWith('data:')) {
              dataLines.push(line.slice(5).trimStart());
            }
          }
          if (dataLines.length > 0) {
            try {
              onEvent(JSON.parse(dataLines.join('\n')));
            } catch {
              // ignore non-JSON frames
            }
          }
        }
      });
    },
  );
  req.once('error', () => {
    // Expected on abort during shutdown.
  });
  req.end();
  return {
    close() {
      controller.abort();
      req.destroy();
    },
  };
}

function isProcessAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) {
    return false;
  }
  try {
    process.kill(pid, 0);
    return true;
  } catch (err) {
    return Boolean(err && err.code === 'EPERM');
  }
}

function listProcessPids(names) {
  try {
    const filter = names.map((n) => `'${n}'`).join(',');
    const out = childProcess.execFileSync(
      'powershell.exe',
      [
        '-NoProfile',
        '-Command',
        `Get-Process -ErrorAction SilentlyContinue | Where-Object { @(${filter}) -contains $_.ProcessName } | Select-Object -ExpandProperty Id`,
      ],
      { encoding: 'utf8', windowsHide: true, timeout: 5000 },
    );
    return out
      .split(/\r?\n/)
      .map((s) => Number.parseInt(s.trim(), 10))
      .filter((n) => Number.isInteger(n) && n > 0);
  } catch {
    return [];
  }
}

function withTimeout(promise, message, timeoutMs) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(message)), timeoutMs);
    }),
  ]).finally(() => clearTimeout(timer));
}

async function waitForCondition(predicate, timeoutMs, message) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const value = await predicate();
    if (value) {
      return value;
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(message);
}

async function main() {
  if (process.platform !== 'win32' || path.relative(WORKTREE, path.resolve(__dirname, '..')) !== '') {
    throw new Error('Run this smoke script from the designated Windows Grimoire worktree (the checkout of the next branch).');
  }

  const env = { ...process.env };
  delete env.OBSIDIAN_VAULT;
  delete env.OBSIDIAN_PLUGIN_DIR;

  await checkDevelopmentEnvironment({ worktree: WORKTREE, cwd: WORKTREE, env });
  const manifestPath = path.join(env.LOCALAPPDATA, 'Grimoire-next-dev', 'environment.json');
  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));

  const coreExe = resolveCoreBinary(manifest, env);
  const agyBin = resolveAgyBinary(env);
  const workDir = manifest.vault;
  const { host, port } = manifest.listener;
  const address = `${host === '::1' ? '[::1]' : host}:${port}`;
  const dbPath = path.join(manifest.databaseDirectory, `core-acp-smoke-${crypto.randomUUID()}.sqlite3`);
  const token = crypto.randomBytes(32).toString('hex');

  const preExistingAgyPids = listProcessPids(['agy']);
  const preExistingObsidianPids = listProcessPids(['Obsidian']);

  const childEnv = {
    ...env,
    GRIMOIRE_CORE_TOKEN: token,
    GRIMOIRE_CORE_DB_PATH: dbPath,
    GRIMOIRE_CORE_ENABLE_AGY_ACP: '1',
    GRIMOIRE_CORE_AGY_BIN: agyBin,
    GRIMOIRE_CORE_WORK_DIR: workDir,
  };

  const child = childProcess.spawn(coreExe, [address], {
    cwd: WORKTREE,
    env: childEnv,
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });
  let coreStderr = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', (chunk) => {
    coreStderr += chunk;
  });

  const lines = readline.createInterface({ input: child.stdout });
  const closed = new Promise((resolve) => child.once('close', resolve));
  const agent = new http.Agent({ keepAlive: false });
  const req = (method, route, body = null, auth = true) =>
    requestJson(agent, host, port, auth ? token : null, method, route, body);

  const sseEvents = [];
  const sseWaiters = [];
  let sseStream = null;
  let listening = false;
  let exited = false;
  let coreExitCode = null;

  const notifyWaiters = () => {
    for (let i = sseWaiters.length - 1; i >= 0; i -= 1) {
      const w = sseWaiters[i];
      if (w.predicate(sseEvents)) {
        sseWaiters.splice(i, 1);
        w.resolve(true);
      }
    }
  };

  const waitForSse = (predicate, timeoutMs, message) => {
    if (predicate(sseEvents)) {
      return Promise.resolve(true);
    }
    return withTimeout(
      new Promise((resolve) => {
        sseWaiters.push({ predicate, resolve });
      }),
      message,
      timeoutMs,
    );
  };

  const summary = {
    agyBin,
    workDir,
    providersCheck: null,
    scenarioA: null,
    scenarioB: null,
    shutdown: null,
    isolationCheck: null,
  };

  try {
    const [bound] = await withTimeout(
      Promise.race([
        once(lines, 'line'),
        closed.then((code) => {
          throw new Error(`Core exited early with code ${code}. stderr: ${coreStderr.trim()}`);
        }),
      ]),
      'Core did not announce its listener.',
      HTTP_TIMEOUT_MS,
    );
    if (bound !== address) {
      throw new Error(`Unexpected Core listener: ${bound}`);
    }
    listening = true;

    const live = await req('GET', '/health/live');
    const ready = await req('GET', '/health/ready');
    if (live.status !== 200 || ready.status !== 200) {
      throw new Error('Core health check failed.');
    }

    const providersResp = await req('GET', '/providers');
    if (providersResp.status !== 200) {
      throw new Error(`GET /providers returned HTTP ${providersResp.status}`);
    }
    const providers = providersResp.body.providers || [];
    const agyEntry = providers.find((p) => p.id === 'acp-agy');
    if (!agyEntry || agyEntry.protocolFamily !== 'acp' || agyEntry.verified !== true) {
      throw new Error(`acp-agy missing or invalid in GET /providers: ${JSON.stringify(agyEntry)}`);
    }
    summary.providersCheck = {
      totalRegistered: providers.length,
      acpAgyVerified: agyEntry.verified,
      acpAgyProtocolFamily: agyEntry.protocolFamily,
      acpAgyFallbackRoute: agyEntry.fallbackRoute,
    };

    sseStream = openSseStream(host, port, token, (ev) => {
      sseEvents.push(ev);
      notifyWaiters();
    });

    const threadResp = await req('POST', '/threads', { threadId: 'acp-smoke-thread' });
    if (threadResp.status !== 201) {
      throw new Error(`POST /threads failed with HTTP ${threadResp.status}`);
    }

    // (a) Connect, stream, complete
    const run1Resp = await req('POST', '/threads/acp-smoke-thread/runs', {
      operationId: 'acp-smoke-complete',
      providerId: 'acp-agy',
      prompt: 'Reply with OK only. Do not call any tools or read any files.',
      permissionMode: 'read_only',
    });
    if (run1Resp.status !== 201) {
      throw new Error(`Scenario A start run failed: HTTP ${run1Resp.status} ${JSON.stringify(run1Resp.body)}`);
    }
    const run1Id = run1Resp.body.run.id;
    await waitForSse(
      (events) =>
        events.some(
          (e) =>
            e.runId === run1Id &&
            e.eventType === 'run_status_changed' &&
            (e.payload?.status === 'completed' || e.payload?.status === 'failed'),
        ),
      RUN_COMPLETE_TIMEOUT_MS,
      'Timed out waiting for Scenario A run to complete via SSE.',
    );
    const run1Detail = await req('GET', `/runs/${run1Id}`);
    const run1Events = sseEvents.filter((e) => e.runId === run1Id);
    const run1Deltas = run1Events.filter((e) => e.eventType === 'run_output_delta').map((e) => e.payload?.delta || '');
    const diagAfterA = await req('GET', '/fixtures/diagnostics/handles');
    summary.scenarioA = {
      runId: run1Id,
      status: run1Detail.body?.status,
      sessionId: run1Detail.body?.run?.sessionId || null,
      deltaCount: run1Deltas.length,
      outputText: run1Detail.body?.run?.outputText || '',
      errorMessage: run1Detail.body?.run?.errorMessage || null,
      activeJobsAfter: diagAfterA.body?.activeJobs,
      handleCountAfter: diagAfterA.body?.handleCount,
    };
    if (summary.scenarioA.status !== 'completed') {
      throw new Error(`Scenario A did not complete: ${JSON.stringify(summary.scenarioA)}`);
    }
    if (!summary.scenarioA.sessionId || summary.scenarioA.deltaCount === 0) {
      throw new Error(`Scenario A missing sessionId or SSE deltas: ${JSON.stringify(summary.scenarioA)}`);
    }

    // (b) Active cancel & process ownership boundary
    const run2Resp = await req('POST', '/threads/acp-smoke-thread/runs', {
      operationId: 'acp-smoke-cancel',
      providerId: 'acp-agy',
      prompt: 'Write a very detailed 1000-word essay explaining the history of mathematics without using any tools.',
      permissionMode: 'read_only',
    });
    if (run2Resp.status !== 201) {
      throw new Error(`Scenario B start run failed: HTTP ${run2Resp.status}`);
    }
    const run2Id = run2Resp.body.run.id;
    await waitForSse(
      (events) =>
        events.some(
          (e) => e.runId === run2Id && e.eventType === 'run_status_changed' && e.payload?.status === 'running',
        ),
      RUN_START_TIMEOUT_MS,
      'Timed out waiting for Scenario B run to enter running state.',
    );
    const runningEvent = sseEvents.find(
      (e) => e.runId === run2Id && e.eventType === 'run_status_changed' && e.payload?.status === 'running',
    );
    const spawnedChildPid = runningEvent?.payload?.pid || null;

    const cancelResp = await req('POST', `/runs/${run2Id}/cancel`);
    if (cancelResp.status !== 200 || cancelResp.body?.status !== 'cancelled') {
      throw new Error(`Scenario B cancel failed: HTTP ${cancelResp.status} ${JSON.stringify(cancelResp.body)}`);
    }

    const diagAfterB = await waitForCondition(
      async () => {
        const d = await req('GET', '/fixtures/diagnostics/handles');
        return d.status === 200 && d.body?.activeJobs === 0 ? d.body : null;
      },
      5000,
      'activeJobs did not return to 0 after cancel.',
    );
    const spawnedChildAliveAfterCancel = spawnedChildPid ? isProcessAlive(spawnedChildPid) : false;

    summary.scenarioB = {
      runId: run2Id,
      spawnedChildPid,
      cancelStatus: cancelResp.body?.status,
      spawnedChildAliveAfterCancel,
      activeJobsAfterCancel: diagAfterB.activeJobs,
      handleCountAfterCancel: diagAfterB.handleCount,
    };
    if (spawnedChildAliveAfterCancel) {
      throw new Error(`Spawned agy child PID ${spawnedChildPid} remained alive after cancel.`);
    }
  } finally {
    if (sseStream) {
      sseStream.close();
    }
    lines.close();
    try {
      if (listening) {
        const sd = await req('POST', '/admin/shutdown');
        if (sd.status !== 200) {
          throw new Error(`Core shutdown returned HTTP ${sd.status}`);
        }
        coreExitCode = await withTimeout(closed, 'Core did not finish shutting down.', HTTP_TIMEOUT_MS);
        exited = true;
      }
    } finally {
      agent.destroy();
      if (!exited) {
        child.kill();
        coreExitCode = await withTimeout(closed, 'Could not stop Core child.', HTTP_TIMEOUT_MS).catch(() => null);
      }
      for (const suffix of ['', '-journal', '-wal', '-shm']) {
        fs.rmSync(dbPath + suffix, { force: true });
      }
    }
  }

  const dbRemaining = ['', '-journal', '-wal', '-shm'].filter((s) => fs.existsSync(dbPath + s));
  const corePidsRemaining = listProcessPids(['grimoire-core']);
  const missingPreExistingAgy = preExistingAgyPids.filter((pid) => !isProcessAlive(pid));
  const missingPreExistingObsidian = preExistingObsidianPids.filter((pid) => !isProcessAlive(pid));

  summary.shutdown = {
    coreExitCode,
    tempDbCleaned: dbRemaining.length === 0,
    remainingGrimoireCorePids: corePidsRemaining,
  };
  summary.isolationCheck = {
    preExistingAgyCount: preExistingAgyPids.length,
    missingPreExistingAgy,
    preExistingObsidianCount: preExistingObsidianPids.length,
    missingPreExistingObsidian,
  };

  process.stdout.write(`${JSON.stringify(summary, null, 2)}\n`);

  if (coreExitCode !== 0) {
    throw new Error(`Core exited with non-zero code: ${coreExitCode}`);
  }
  if (dbRemaining.length > 0) {
    throw new Error(`Temp DB files remained: ${dbRemaining.join(', ')}`);
  }
  if (corePidsRemaining.length > 0) {
    throw new Error(`Remaining grimoire-core PIDs: ${corePidsRemaining.join(', ')}`);
  }
  if (missingPreExistingAgy.length > 0 || missingPreExistingObsidian.length > 0) {
    throw new Error('Pre-existing Agy or Obsidian process disappeared during smoke test.');
  }
}

main().catch((err) => {
  process.stderr.write(`Grimoire-next real ACP smoke failed: ${err.message}\n`);
  process.exitCode = 1;
});
