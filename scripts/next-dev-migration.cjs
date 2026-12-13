const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

function isSamePath(a, b) {
  if (process.platform === 'win32') {
    return a.toLowerCase() === b.toLowerCase();
  }
  return a === b;
}

function isWithinDirectory(rootDir, candidatePath) {
  const rel = path.relative(rootDir, candidatePath);
  if (rel === '') {
    return true;
  }
  return rel !== '..' && !rel.startsWith(`..${path.sep}`) && !path.isAbsolute(rel);
}

function assertRealNonLink(targetPath) {
  const info = fs.lstatSync(targetPath);
  if (info.isSymbolicLink()) {
    throw new Error(`Symbolic link or junction is forbidden: ${targetPath}`);
  }
  const real = fs.realpathSync.native(targetPath);
  if (!isSamePath(targetPath, real)) {
    throw new Error(`Canonical path mismatch (link or alias detected): ${targetPath}`);
  }
  return info;
}

function resolveIsolatedDevRoot(env = process.env) {
  const localAppData = env.LOCALAPPDATA;
  if (!localAppData || !path.isAbsolute(localAppData)) {
    throw new Error('LOCALAPPDATA must be an absolute path.');
  }
  const devRoot = path.resolve(localAppData, 'Grimoire-next-dev');
  if (!fs.existsSync(devRoot)) {
    throw new Error(`Isolated development root does not exist: ${devRoot}`);
  }
  const info = assertRealNonLink(devRoot);
  if (!info.isDirectory()) {
    throw new Error(`Isolated development root is not a directory: ${devRoot}`);
  }
  return devRoot;
}

function assertInsideDevRoot(devRoot, candidatePath, { mustExist = false } = {}) {
  if (typeof candidatePath !== 'string' || candidatePath.trim().length === 0) {
    throw new Error('Target path must be a non-empty string.');
  }
  if (!path.isAbsolute(candidatePath)) {
    throw new Error(`Path must be absolute: ${candidatePath}`);
  }
  const resolved = path.resolve(candidatePath);
  if (!isWithinDirectory(devRoot, resolved)) {
    throw new Error(`Path escapes isolated dev root: ${resolved}`);
  }

  // Walk from devRoot down to candidatePath, checking every existing component is not a link.
  const rel = path.relative(devRoot, resolved);
  if (rel !== '') {
    let current = devRoot;
    for (const part of rel.split(path.sep)) {
      current = path.join(current, part);
      if (!fs.existsSync(current)) {
        if (mustExist) {
          throw new Error(`Path does not exist: ${resolved}`);
        }
        break;
      }
      assertRealNonLink(current);
    }
  } else {
    assertRealNonLink(devRoot);
  }
  return resolved;
}

function sha256File(filePath) {
  const hash = crypto.createHash('sha256');
  const data = fs.readFileSync(filePath);
  hash.update(data);
  return { sha256: hash.digest('hex'), size: data.length };
}

function walkDirectoryFiles(devRoot, rootDir, currentDir = rootDir, results = []) {
  const entries = fs.readdirSync(currentDir, { withFileTypes: true });
  entries.sort((a, b) => a.name.localeCompare(b.name));
  for (const entry of entries) {
    const fullPath = path.join(currentDir, entry.name);
    const info = assertRealNonLink(fullPath);
    if (!isWithinDirectory(devRoot, fullPath)) {
      throw new Error(`Walked path escapes dev root: ${fullPath}`);
    }
    if (info.isDirectory()) {
      walkDirectoryFiles(devRoot, rootDir, fullPath, results);
    } else if (info.isFile()) {
      results.push({
        fullPath,
        relativeToTarget: path.relative(rootDir, fullPath).split(path.sep).join('/'),
      });
    } else {
      throw new Error(`Unsupported filesystem entry in backup target: ${fullPath}`);
    }
  }
  return results;
}

function createBackup({ devRoot, targets, backupDir, label = 'pre-migration' }) {
  const validatedDevRoot = assertInsideDevRoot(devRoot, devRoot, { mustExist: true });
  const validatedBackupDir = assertInsideDevRoot(validatedDevRoot, backupDir, { mustExist: false });
  if (isSamePath(validatedDevRoot, validatedBackupDir)) {
    throw new Error('backupDir must be a subdirectory inside devRoot.');
  }
  if (!Array.isArray(targets) || targets.length === 0) {
    throw new Error('targets must be a non-empty array.');
  }

  fs.mkdirSync(validatedBackupDir, { recursive: true });
  const blobsDir = path.join(validatedBackupDir, 'blobs');
  fs.mkdirSync(blobsDir, { recursive: true });

  const manifestTargets = [];
  const manifestFiles = [];
  const seenNames = new Set();

  for (const target of targets) {
    if (!target || typeof target.name !== 'string' || !/^[A-Za-z0-9_-]+$/.test(target.name)) {
      throw new Error('Each backup target must have an alphanumeric/dash/underscore name.');
    }
    if (seenNames.has(target.name)) {
      throw new Error(`Duplicate backup target name: ${target.name}`);
    }
    seenNames.add(target.name);

    const resolvedTarget = assertInsideDevRoot(validatedDevRoot, target.path, { mustExist: true });
    const targetInfo = assertRealNonLink(resolvedTarget);
    const targetRel = path.relative(validatedDevRoot, resolvedTarget).split(path.sep).join('/');

    if (targetInfo.isFile()) {
      manifestTargets.push({
        name: target.name,
        kind: 'file',
        relativePath: targetRel,
      });
      const fileName = path.basename(resolvedTarget);
      const backupRel = `blobs/${target.name}/${fileName}`;
      const destPath = path.join(validatedBackupDir, ...backupRel.split('/'));
      fs.mkdirSync(path.dirname(destPath), { recursive: true });
      fs.copyFileSync(resolvedTarget, destPath);
      const { sha256, size } = sha256File(resolvedTarget);
      manifestFiles.push({
        targetName: target.name,
        relativePath: targetRel,
        backupRelativePath: backupRel,
        sha256,
        size,
      });
    } else if (targetInfo.isDirectory()) {
      manifestTargets.push({
        name: target.name,
        kind: 'directory',
        relativePath: targetRel,
      });
      const files = walkDirectoryFiles(validatedDevRoot, resolvedTarget);
      for (const file of files) {
        const fileRelToDevRoot = path.relative(validatedDevRoot, file.fullPath).split(path.sep).join('/');
        const backupRel = `blobs/${target.name}/${file.relativeToTarget}`;
        const destPath = path.join(validatedBackupDir, ...backupRel.split('/'));
        fs.mkdirSync(path.dirname(destPath), { recursive: true });
        fs.copyFileSync(file.fullPath, destPath);
        const { sha256, size } = sha256File(file.fullPath);
        manifestFiles.push({
          targetName: target.name,
          relativePath: fileRelToDevRoot,
          backupRelativePath: backupRel,
          sha256,
          size,
        });
      }
    } else {
      throw new Error(`Unsupported target type: ${resolvedTarget}`);
    }
  }

  const manifest = {
    version: 1,
    label,
    createdAt: new Date().toISOString(),
    devRoot: validatedDevRoot,
    targets: manifestTargets,
    files: manifestFiles,
  };
  const manifestPath = path.join(validatedBackupDir, 'manifest.json');
  fs.writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');

  return {
    backupDir: validatedBackupDir,
    manifestPath,
    manifest,
  };
}

function restoreBackup({ devRoot, backupDir }) {
  const validatedDevRoot = assertInsideDevRoot(devRoot, devRoot, { mustExist: true });
  const validatedBackupDir = assertInsideDevRoot(validatedDevRoot, backupDir, { mustExist: true });
  const manifestPath = assertInsideDevRoot(
    validatedDevRoot,
    path.join(validatedBackupDir, 'manifest.json'),
    { mustExist: true },
  );

  const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  if (!manifest || manifest.version !== 1 || !Array.isArray(manifest.targets) || !Array.isArray(manifest.files)) {
    throw new Error('Invalid backup manifest format.');
  }

  // Phase 1: Verify every backup blob against recorded SHA-256 before modifying any target.
  const verifiedBlobs = new Map();
  for (const entry of manifest.files) {
    const blobPath = assertInsideDevRoot(
      validatedDevRoot,
      path.join(validatedBackupDir, ...entry.backupRelativePath.split('/')),
      { mustExist: true },
    );
    const { sha256, size } = sha256File(blobPath);
    if (sha256 !== entry.sha256 || size !== entry.size) {
      throw new Error(`Backup blob checksum mismatch for ${entry.relativePath}`);
    }
    const targetPath = assertInsideDevRoot(
      validatedDevRoot,
      path.join(validatedDevRoot, ...entry.relativePath.split('/')),
      { mustExist: false },
    );
    verifiedBlobs.set(entry.relativePath, { entry, blobPath, targetPath });
  }

  // Phase 2: Remove extra files created after backup inside backed-up directories or SQLite sidecars.
  let removedExtraFiles = 0;
  for (const target of manifest.targets) {
    const targetPath = assertInsideDevRoot(
      validatedDevRoot,
      path.join(validatedDevRoot, ...target.relativePath.split('/')),
      { mustExist: false },
    );
    if (target.kind === 'file') {
      if (targetPath.endsWith('.sqlite3')) {
        for (const suffix of ['-journal', '-wal', '-shm']) {
          const sidecar = `${targetPath}${suffix}`;
          const sidecarRel = path.relative(validatedDevRoot, sidecar).split(path.sep).join('/');
          if (!verifiedBlobs.has(sidecarRel) && fs.existsSync(sidecar)) {
            assertInsideDevRoot(validatedDevRoot, sidecar, { mustExist: true });
            fs.rmSync(sidecar, { force: true });
            removedExtraFiles += 1;
          }
        }
      }
    } else if (target.kind === 'directory' && fs.existsSync(targetPath)) {
      const currentFiles = walkDirectoryFiles(validatedDevRoot, targetPath);
      for (const file of currentFiles) {
        const rel = path.relative(validatedDevRoot, file.fullPath).split(path.sep).join('/');
        if (!verifiedBlobs.has(rel)) {
          fs.rmSync(file.fullPath, { force: true });
          removedExtraFiles += 1;
        }
      }
    }
  }

  // Phase 3: Restore every file from verified blobs.
  let restoredFiles = 0;
  for (const { entry, blobPath, targetPath } of verifiedBlobs.values()) {
    fs.mkdirSync(path.dirname(targetPath), { recursive: true });
    fs.copyFileSync(blobPath, targetPath);
    const { sha256, size } = sha256File(targetPath);
    if (sha256 !== entry.sha256 || size !== entry.size) {
      throw new Error(`Restored file checksum mismatch for ${entry.relativePath}`);
    }
    restoredFiles += 1;
  }

  return {
    restoredFiles,
    removedExtraFiles,
    verified: true,
    manifest,
  };
}

function loadLegacyImportPayload({ devRoot, threadsJsonPath, inboxJsonPath }) {
  const validatedDevRoot = assertInsideDevRoot(devRoot, devRoot, { mustExist: true });
  const threads = [];
  const inbox = [];

  if (threadsJsonPath) {
    const resolved = assertInsideDevRoot(validatedDevRoot, threadsJsonPath, { mustExist: true });
    const raw = JSON.parse(fs.readFileSync(resolved, 'utf8'));
    const list = Array.isArray(raw) ? raw : (Array.isArray(raw?.threads) ? raw.threads : []);
    for (const entry of list) {
      const runs = Array.isArray(entry.runs)
        ? entry.runs.map((run) => ({
            id: run.id,
            status: run.status,
            providerId: run.providerId,
            sessionId: run.sessionId,
            permissionMode: run.permissionMode,
            errorMessage: run.errorMessage,
            outputText: run.outputText,
          }))
        : [];
      threads.push({
        id: entry.id,
        parentThreadId: entry.parentThreadId ?? undefined,
        runs,
      });
    }
  }

  if (inboxJsonPath) {
    const resolved = assertInsideDevRoot(validatedDevRoot, inboxJsonPath, { mustExist: true });
    const raw = JSON.parse(fs.readFileSync(resolved, 'utf8'));
    const list = Array.isArray(raw)
      ? raw
      : (Array.isArray(raw?.items) ? raw.items : (Array.isArray(raw?.inbox) ? raw.inbox : []));
    for (const entry of list) {
      inbox.push({
        externalId: entry.externalId ?? entry.id,
        threadId: entry.threadId,
        question: entry.question,
        answer: entry.answer ?? undefined,
        revision: entry.revision ?? undefined,
        status: entry.status ?? undefined,
      });
    }
  }

  return { threads, inbox };
}

module.exports = {
  assertInsideDevRoot,
  createBackup,
  loadLegacyImportPayload,
  resolveIsolatedDevRoot,
  restoreBackup,
  sha256File,
};
