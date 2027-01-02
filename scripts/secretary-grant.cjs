// The person's tool for the secretary's grant. It runs with Core's own token, read from the
// connection file of the running Core, and writes a secretary's token to a file and nowhere else.
//
//   node scripts/secretary-grant.cjs create <name> --connection <core-connection.json> --terms <terms.json> --token-file <path>
//   node scripts/secretary-grant.cjs change <name> --connection <...> --terms <terms.json>   (renewal too; keeps the token)
//   node scripts/secretary-grant.cjs revoke <name> --connection <...>
//   node scripts/secretary-grant.cjs list --connection <...>
//   node scripts/secretary-grant.cjs audit <name> --connection <...> [--after <n>]
const fs = require('node:fs');
const http = require('node:http');

const USAGE = 'Usage: secretary-grant.cjs create|change|revoke|list|audit [name] --connection <file> [--terms <file>] [--token-file <path>] [--after <n>]';

function parse(argv) {
  const [command, ...rest] = argv;
  const options = {};
  let name;
  for (let i = 0; i < rest.length; i += 1) {
    if (!rest[i].startsWith('--')) {
      if (name !== undefined) throw new Error(USAGE);
      name = rest[i];
    } else if (['--connection', '--terms', '--token-file', '--after'].includes(rest[i]) && rest[i + 1] !== undefined) {
      options[rest[i].slice(2)] = rest[i + 1];
      i += 1;
    } else {
      throw new Error(USAGE);
    }
  }
  if (!['create', 'change', 'revoke', 'list', 'audit'].includes(command) || !options.connection
    || (command !== 'list' && !name)
    || (['create', 'change'].includes(command) && !options.terms)
    || (command === 'create' && !options['token-file'])) {
    throw new Error(USAGE);
  }
  return { command, name, options };
}

function call(connection, method, route, body) {
  const base = new URL(connection.baseUrl);
  // Core's token goes to this machine only.
  if (base.protocol !== 'http:' || !['127.0.0.1', '[::1]', 'localhost'].includes(base.hostname)) {
    return Promise.reject(new Error('The connection file must name a loopback address.'));
  }
  const text = body === undefined ? undefined : JSON.stringify(body);
  return new Promise((resolve, reject) => {
    const request = http.request(new URL(route, base), {
      method,
      agent: false,
      signal: AbortSignal.timeout(10000),
      headers: {
        Authorization: `Bearer ${connection.token}`,
        ...(text === undefined ? {} : { 'Content-Type': 'application/json', 'Content-Length': Buffer.byteLength(text) }),
      },
    }, (response) => {
      let answer = '';
      response.setEncoding('utf8');
      response.on('data', (chunk) => { answer += chunk; });
      response.on('end', () => {
        let value;
        try { value = JSON.parse(answer); } catch { value = undefined; }
        if (response.statusCode !== 200 || value === undefined) {
          reject(new Error(`Core answered ${response.statusCode}: ${value?.error ?? 'no reason given'}`));
        } else {
          resolve(value);
        }
      });
    });
    request.once('error', reject);
    request.end(text);
  });
}

async function main(argv, out) {
  const { command, name, options } = parse(argv);
  const connection = JSON.parse(fs.readFileSync(options.connection, 'utf8'));
  const route = name === undefined ? '/a2a/secretaries' : `/a2a/secretaries/${encodeURIComponent(name)}`;
  const terms = () => JSON.parse(fs.readFileSync(options.terms, 'utf8'));
  let answer;
  if (command === 'create') {
    const grant = terms();
    // The token is shown once: the file for it is made first, and an existing one is not written over.
    const file = fs.openSync(options['token-file'], 'wx', 0o600);
    let kept = false;
    try {
      const { token, ...rest } = await call(connection, 'POST', '/a2a/secretaries', { name, grant });
      fs.writeFileSync(file, token);
      kept = true;
      answer = rest;
    } finally {
      fs.closeSync(file);
      if (!kept) fs.unlinkSync(options['token-file']);
    }
  } else if (command === 'change') {
    answer = await call(connection, 'PUT', route, { grant: terms() });
  } else if (command === 'revoke') {
    answer = await call(connection, 'DELETE', route);
  } else if (command === 'list') {
    answer = await call(connection, 'GET', '/a2a/secretaries');
  } else {
    answer = await call(connection, 'GET', `${route}/audit?after=${Number(options.after) || 0}`);
  }
  out.write(`${JSON.stringify(answer, null, 2)}\n`);
}

module.exports = { main };

if (require.main === module) {
  main(process.argv.slice(2), process.stdout).catch((error) => {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  });
}
