'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { setUp, testWordstationEnv } = require('../../../scripts/next-dev-wordstation.cjs');

test('gives Core the server only once it is set up, without printing Core\u2019s token', (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'grimoire-wordstation-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const manifest = { root, worktree: root, vault: path.join(root, 'vault') };
  assert.deepEqual(testWordstationEnv(manifest, 'node'), {});

  let issued = 0;
  const shown = setUp(root, (args) => (args[0] === 'init'
    ? { initialPairingCode: 'pair' }
    : { token: `value-${issued += 1}` }));

  assert.deepEqual(shown, { pairingCode: 'pair', pluginToken: 'value-1' });
  const env = testWordstationEnv(manifest, 'node');
  assert.equal(env.GRIMOIRE_CORE_WORDSTATION_URL, 'http://127.0.0.1:3843');
  assert.equal(fs.readFileSync(env.GRIMOIRE_CORE_WORDSTATION_TOKEN_FILE, 'utf8'), 'value-2');
  // No built tool script, so Core is not told to start one.
  assert.equal(env.GRIMOIRE_CORE_TOOLS_SCRIPT, undefined);
});
