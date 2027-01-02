// The person's tool for the secretary AIs that may reach Grimoire Core. It runs with Core's own token,
// read from the connection file of the running Core, and writes a secretary's token to the client file
// scripts/secretary-mcp.cjs is started with, and nowhere else.
//
//   node scripts/secretary.cjs register <name> --connection <core-connection.json> --client <secretary.json> [--projects <ids>] [--operations <names>]
//   node scripts/secretary.cjs change <name> --connection <...> [--projects <ids>] [--operations <names>]   (what is left out is not limited)
//   node scripts/secretary.cjs renew <name> --connection <...> --client <secretary.json>                     (a new token; the old one ends)
//   node scripts/secretary.cjs remove <name> --connection <...>                                               (ends no work)
//   node scripts/secretary.cjs list --connection <...>
//   node scripts/secretary.cjs audit <name> --connection <...> [--after <n>]
const fs = require('node:fs');
const path = require('node:path');
const { request } = require('./secretary-mcp.cjs');

const USAGE = 'Usage: secretary.cjs register|change|renew|remove|list|audit [name] --connection <file> [--client <file>] [--projects <id,id>] [--operations <name,name>] [--after <n>]';
const TAKES = {
  register: ['client', 'projects', 'operations'],
  change: ['projects', 'operations'],
  renew: ['client'],
  remove: [],
  list: [],
  audit: ['after'],
};

function parse(argv) {
  const [command, ...rest] = argv;
  const takes = Object.hasOwn(TAKES, command ?? '') ? ['connection', ...TAKES[command]] : [];
  const options = {};
  let name;
  for (let i = 0; i < rest.length; i += 1) {
    const option = rest[i].startsWith('--') ? rest[i].slice(2) : undefined;
    if (option === undefined) {
      if (name !== undefined) throw new Error(USAGE);
      name = rest[i];
    } else if (takes.includes(option) && rest[i + 1] !== undefined && !rest[i + 1].startsWith('--') && options[option] === undefined) {
      options[option] = rest[i += 1];
    } else {
      throw new Error(USAGE);
    }
  }
  if (!options.connection || (command === 'list') !== (name === undefined) || (takes.includes('client') && !options.client)) {
    throw new Error(USAGE);
  }
  return { command, name, options };
}

const some = (list) => list?.split(',').map((one) => one.trim()).filter((one) => one !== '');

function accessOf({ projects, operations }) {
  return { ...(projects === undefined ? {} : { projects: some(projects) }), ...(operations === undefined ? {} : { operations: some(operations) }) };
}

async function main(argv, out) {
  const { command, name, options } = parse(argv);
  const connection = JSON.parse(fs.readFileSync(options.connection, 'utf8'));
  const call = async (method, route, body) => {
    const { status, value } = await request(connection, method, route, body);
    if (status !== 200 || value === undefined) throw new Error(`Core answered ${status}: ${value?.error ?? 'no reason given'}`);
    return value;
  };
  const route = `/a2a/secretaries/${encodeURIComponent(name ?? '')}`;
  const contents = (token) => `${JSON.stringify({ name, baseUrl: connection.baseUrl, token }, null, 2)}\n`;
  const client = options.client && path.resolve(options.client);
  let answer;
  if (command === 'register') {
    // The token is shown once: its file is made first, and one that is there is not written over.
    const file = fs.openSync(client, 'wx', 0o600);
    let kept = false;
    try {
      const { token, ...rest } = await call('POST', '/a2a/secretaries', { name, access: accessOf(options) });
      fs.writeFileSync(file, contents(token));
      kept = true;
      answer = { ...rest, client };
    } finally {
      fs.closeSync(file);
      if (!kept) fs.unlinkSync(client);
    }
  } else if (command === 'renew') {
    // Only over this secretary's own file, and whole: the secretary reads it at every call.
    if (fs.existsSync(client) && JSON.parse(fs.readFileSync(client, 'utf8')).name !== name) {
      throw new Error('The client file there is not this secretary\'s.');
    }
    const next = `${client}.new`;
    const file = fs.openSync(next, 'wx', 0o600);
    let kept = false;
    try {
      const { token, ...rest } = await call('POST', `${route}/token`, {});
      fs.writeFileSync(file, contents(token));
      kept = true;
      answer = { ...rest, client };
    } finally {
      fs.closeSync(file);
      if (!kept) fs.unlinkSync(next);
    }
    fs.renameSync(next, client);
  } else if (command === 'change') {
    answer = await call('PUT', route, { access: accessOf(options) });
  } else if (command === 'remove') {
    answer = await call('DELETE', route);
  } else if (command === 'list') {
    answer = await call('GET', '/a2a/secretaries');
  } else {
    answer = await call('GET', `${route}/audit?after=${Number(options.after) || 0}`);
  }
  out.write(`${JSON.stringify(answer, null, 2)}\n`);
}

module.exports = { main };

if (require.main === module) {
  main(process.argv.slice(2), process.stdout).catch((error) => {
    process.stderr.write(`${error.code === 'EEXIST' ? 'The client file is there already. Use renew, or another file.' : error.message}\n`);
    process.exitCode = 1;
  });
}
