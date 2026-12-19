// A throwaway wordstation for the evaluation. Run it in your own terminal: it prints the pairing code.
//   node wordstation.cjs                  set up once, then serve
//   node wordstation.cjs new-core-token   give Core a new full token (the recovery step)
//   node wordstation.cjs use-narrow       make Core use a token with the old, too narrow scopes
//   node wordstation.cjs use-full         put the set-up token back
const childProcess = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const { HOME, REPO } = require('./paths.cjs');
const dev = require(path.join(REPO, 'scripts', 'next-dev-wordstation.cjs'));

const WORDSTATION = process.env.WORDSTATION_REPO || path.resolve(REPO, '..', '..', 'wordstation');
const paths = dev.testWordstationPaths(HOME);
const full = `${paths.coreToken}.full`;
const narrow = `${paths.coreToken}.narrow`;
const env = {
  ...process.env,
  WORDSTATION_ENV: 'development',
  WORDSTATION_HOST: '127.0.0.1',
  WORDSTATION_PORT: '3843',
  WORDSTATION_DATA_DIR: paths.data,
};
const server = path.join(WORDSTATION, 'packages', 'server', 'dist');
const cli = args => {
  const result = childProcess.spawnSync(process.execPath, [path.join(server, 'cli.js'), ...args],
    { env, cwd: WORDSTATION, encoding: 'utf8' });
  // The CLI's output holds tokens, so a failure reports only its status.
  if (result.status !== 0) throw new Error(`wordstation ${args[0]} failed (exit ${result.status}).`);
  return JSON.parse(result.stdout.slice(result.stdout.indexOf('{')));
};

const command = process.argv[2];
if (command === 'use-narrow' || command === 'use-full') {
  fs.copyFileSync(command === 'use-narrow' ? narrow : full, paths.coreToken);
  process.stdout.write(`Core now reads the ${command.slice(4)} token.\n`);
} else if (command === 'new-core-token') {
  dev.newCoreToken(HOME, cli);
  process.stdout.write('Core has a new token with the full scopes.\n');
} else {
  if (!fs.existsSync(paths.coreToken)) {
    const { pairingCode } = dev.setUp(HOME, cli);
    fs.copyFileSync(paths.coreToken, full);
    fs.writeFileSync(narrow, cli(['token', 'create', '--principal', 'adp_grimoire_core_old', '--type', 'adapter',
      '--name', 'Grimoire Core (old scopes)', '--source-system', 'grimoire', '--scopes', 'items:register,items:write']).token,
    { mode: 0o600 });
    process.stdout.write(`\nOpen http://127.0.0.1:3843 and pair with: ${pairingCode}\n\n`);
  }
  childProcess.spawn(process.execPath, [path.join(server, 'main.js')], { env, cwd: WORDSTATION, stdio: 'inherit' })
    .on('exit', code => { process.exitCode = code ?? 1; });
}
