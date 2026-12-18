const fs = require('node:fs');
const net = require('node:net');
const path = require('node:path');

// Run from the Grimoire checkout with `node scripts/next-dev-preflight.cjs`.
// Read the provisioned %LOCALAPPDATA%\Grimoire-next-dev\environment.json.
// Its six data directories must already exist separately below that dedicated root.
const NEXT_WORKTREE = 'C:\\AIWS\\tools\\obsidian_plugins\\Grimoire';
const DIRECTORY_FIELDS = ['vault', 'databaseDirectory', 'sessionDirectory', 'configDirectory', 'artifactDirectory', 'toolCache'];
const MANIFEST_FIELDS = ['environment', 'readyForLaunch', 'worktree', 'root', ...DIRECTORY_FIELDS, 'listener', 'remoteInboxEnabled'];

function absolutePath(value, label) {
  if (typeof value !== 'string' || !path.isAbsolute(value) || value !== path.resolve(value)) {
    throw new Error(`${label} must be a normalized absolute path.`);
  }
  if (process.platform === 'win32') {
    const root = path.parse(value).root;
    const components = value.slice(root.length).split(path.sep).filter(Boolean);
    if (!/^[a-z]:\\$/i.test(root) || components.some((part) =>
      /[.: ]$|[<>:"|?*\x00-\x1f]/.test(part) ||
      /^(?:CON|PRN|AUX|NUL|COM[0-9¹²³]|LPT[0-9¹²³]|CONIN\$|CONOUT\$)(?:\.|$)/i.test(part))) {
      throw new Error(`${label} must use a local drive path without device names or path aliases.`);
    }
  }
  return value;
}

function contains(parent, entry) {
  const relative = path.relative(parent, entry);
  return relative === '' || (relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative));
}

function overlaps(first, second) {
  return contains(first, second) || contains(second, first);
}

function inspectPath(entry, label, type = 'directory') {
  const parent = path.dirname(entry);
  if (parent !== entry) inspectPath(parent, label);

  // Check each ancestor before accessing its children so a junction cannot redirect the walk.
  let info;
  let physicalPath;
  try {
    info = fs.lstatSync(entry, { bigint: true });
    if (!info.isSymbolicLink()) physicalPath = fs.realpathSync.native(entry);
  } catch (error) {
    throw new Error(`Cannot inspect ${label} (${error.code}).`);
  }
  if (info.isSymbolicLink() || path.relative(entry, physicalPath) !== '') {
    throw new Error(`${label} uses a link or filesystem alias.`);
  }
  if (type === 'directory' ? !info.isDirectory() : !info.isFile()) {
    throw new Error(`${label} must be an existing ${type}.`);
  }
  return info;
}

function readManifest(developmentRoot) {
  const manifestPath = path.join(developmentRoot, 'environment.json');
  const info = inspectPath(manifestPath, 'environment manifest', 'file');
  if (info.nlink !== 1n) throw new Error('The environment manifest must have a single filesystem link.');

  let manifest;
  try {
    manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
  } catch {
    throw new Error('Cannot read the environment manifest as JSON.');
  }
  if (!manifest || typeof manifest !== 'object' || Object.keys(manifest).length !== MANIFEST_FIELDS.length ||
      !MANIFEST_FIELDS.every((field) => Object.hasOwn(manifest, field))) {
    throw new Error(`The environment manifest must contain exactly ${MANIFEST_FIELDS.join(', ')}.`);
  }
  if (manifest.environment !== 'next-dev' || manifest.readyForLaunch !== false || manifest.remoteInboxEnabled !== false) {
    throw new Error('The environment manifest must identify next-dev with readyForLaunch and remoteInboxEnabled set to false.');
  }
  const listener = manifest.listener;
  if (!listener || typeof listener !== 'object' || Object.keys(listener).length !== 3 ||
      !['host', 'port', 'recheckBeforeLaunch'].every((field) => Object.hasOwn(listener, field)) ||
      listener.recheckBeforeLaunch !== true) {
    throw new Error('The manifest listener must contain host, port, and recheckBeforeLaunch set to true.');
  }
  return manifest;
}

function checkAutoDeployment(worktree, env) {
  if (env.OBSIDIAN_VAULT) throw new Error('Unset OBSIDIAN_VAULT to disable Vault auto-deployment.');
  if (env.OBSIDIAN_PLUGIN_DIR) throw new Error('Unset OBSIDIAN_PLUGIN_DIR to disable plugin auto-deployment.');
  try {
    fs.lstatSync(path.join(worktree, '.env.local'));
  } catch (error) {
    if (error.code === 'ENOENT') return;
    throw new Error(`Cannot check for .env.local (${error.code}).`);
  }
  // The regular build can load OBSIDIAN_VAULT from this file, which may also contain secrets.
  throw new Error('The worktree contains .env.local, which can enable Vault auto-deployment.');
}

function checkLoopbackPort(host, port) {
  if (host !== '127.0.0.1' && host !== '::1') {
    throw new Error('The host must be an explicit loopback address (127.0.0.1 or ::1).');
  }
  if (!Number.isInteger(port) || port < 1 || port > 65535) {
    throw new Error('The port must be an integer from 1 to 65535.');
  }
  return new Promise((resolve, reject) => {
    const server = net.createServer((socket) => socket.destroy());
    server.once('error', (error) => reject(new Error(`Cannot bind the loopback port (${error.code}).`)));
    server.listen({ host, port, exclusive: true, ipv6Only: host === '::1' }, () => {
      server.close((error) => error ? reject(error) : resolve());
    });
  });
}

async function checkDevelopmentEnvironment({ worktree, cwd, env }) {
  if (path.relative(worktree, absolutePath(cwd, 'Invocation directory')) !== '') {
    throw new Error('Run the preflight from the Grimoire worktree root.');
  }
  const localAppData = absolutePath(env.LOCALAPPDATA, 'LOCALAPPDATA');
  const developmentRoot = path.join(localAppData, 'Grimoire-next-dev');
  const currentCheckout = path.join(path.dirname(worktree), 'Grimoire');
  if (overlaps(developmentRoot, worktree) || overlaps(developmentRoot, currentCheckout)) {
    throw new Error('The development root overlaps a Grimoire checkout.');
  }

  inspectPath(worktree, 'Grimoire worktree');
  checkAutoDeployment(worktree, env);
  const manifest = readManifest(developmentRoot);
  if (path.relative(worktree, absolutePath(manifest.worktree, 'Manifest worktree')) !== '') {
    throw new Error('The manifest worktree does not match the Grimoire worktree.');
  }

  if (path.relative(developmentRoot, absolutePath(manifest.root, 'Manifest root')) !== '') {
    throw new Error('The manifest root must match the dedicated development root.');
  }
  const directories = DIRECTORY_FIELDS.map((label) => ({ label, entry: absolutePath(manifest[label], label) }));
  for (const { entry, label } of directories) {
    if (!contains(developmentRoot, entry) || path.relative(developmentRoot, entry) === '') {
      throw new Error(`${label} must be strictly below the development root.`);
    }
  }
  for (let index = 0; index < directories.length; index++) {
    for (const other of directories.slice(index + 1)) {
      if (overlaps(directories[index].entry, other.entry)) throw new Error('Development directory paths overlap.');
    }
  }
  const identities = new Set();
  for (const { entry, label } of directories) {
    const info = inspectPath(entry, label);
    const identity = `${info.dev}:${info.ino}`;
    if (identities.has(identity)) throw new Error('Development paths refer to the same directory.');
    identities.add(identity);
  }

  await checkLoopbackPort(manifest.listener.host, manifest.listener.port);
}

module.exports = { checkDevelopmentEnvironment };

if (require.main === module) {
  const worktree = path.resolve(__dirname, '..');
  Promise.resolve().then(() => {
    if (process.platform !== 'win32' || path.relative(NEXT_WORKTREE, worktree) !== '') {
      throw new Error('Run the preflight from the designated Windows Grimoire worktree (the checkout of the next branch).');
    }
    return checkDevelopmentEnvironment({ worktree, cwd: process.cwd(), env: process.env });
  }).then(() => {
    process.stdout.write('Grimoire-next preflight passed. The loopback port was free during the check and is now released.\n');
  }).catch((error) => {
    process.stderr.write(`Grimoire-next preflight failed. ${error.message}\n`);
    process.exitCode = 1;
  });
}
