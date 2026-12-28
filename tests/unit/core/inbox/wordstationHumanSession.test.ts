import { createHash } from 'node:crypto';
import * as http from 'node:http';
import type { AddressInfo } from 'node:net';

import {
  WORDSTATION_HUMAN_SECRET_ID,
  WordstationHumanSessionStore,
} from '../../../../src/core/inbox/wordstationHumanSession';
import { WORDSTATION_SECRET_ID, WORDSTATION_TOKEN_ENV_VAR } from '../../../../src/core/inbox/wordstationTokenStore';
import { giveWordstationRelayToken } from '../../../../src/core/next/wordstationRelay';

const REMOTE_A = 'https://a.example.ts.net';
const REMOTE_B = 'https://b.example.ts.net';
const LOCAL = 'http://127.0.0.1:3841';

/** What the settings button does, and what reached Core. */
async function give(store: WordstationHumanSessionStore, url: string) {
  const given: string[] = [];
  const result = await giveWordstationRelayToken({
    setWordstationRelayUrl: async sent => ({ url: sent }),
    getWordstationRelay: async () => { throw new Error('not asked'); },
    setWordstationRelayToken: async (token, sent) => { given.push(`${token} for ${sent}`); },
  }, store.getAdapterTokenFor(url), url);
  return { result, given };
}

describe('the adapter token and the server that issued it', () => {
  let secrets: Map<string, string>;
  let store: WordstationHumanSessionStore;
  let server: http.Server;
  let serverUrl: string;

  beforeAll(async () => {
    server = http.createServer((request, response) => {
      response.setHeader('Content-Type', 'application/json');
      response.end(JSON.stringify(request.url === '/api/v1/auth/pair'
        ? { token: 'human', adapterToken: 'adapter-a' }
        : { scopes: ['answers:write'] }));
    });
    await new Promise<void>(resolve => { server.listen(0, '127.0.0.1', resolve); });
    serverUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  });

  afterAll(async () => {
    server.closeAllConnections();
    await new Promise(resolve => { server.close(resolve); });
  });

  beforeEach(async () => {
    secrets = new Map();
    store = new WordstationHumanSessionStore({
      getSecret: id => secrets.get(id) ?? null,
      setSecret: (id, secret) => { secrets.set(id, secret); },
    });
    await store.pair(serverUrl, 'code', 'device');
  });

  /** The record `pair` wrote, as though the server had been at `baseUrl`. */
  const pairedWith = (baseUrl: string, change: Record<string, unknown> = {}) => {
    const record = JSON.parse(secrets.get(WORDSTATION_HUMAN_SECRET_ID)!);
    secrets.set(WORDSTATION_HUMAN_SECRET_ID, JSON.stringify({ ...record, baseUrl, ...change }));
  };

  it('is given for the server this device was paired with', async () => {
    expect(await give(store, serverUrl)).toEqual({ result: 'given', given: [`adapter-a for ${serverUrl}`] });
    pairedWith(REMOTE_A);
    expect(await give(store, `${REMOTE_A}/`)).toEqual({ result: 'given', given: [`adapter-a for ${REMOTE_A}`] });
  });

  it.each([
    ['another computer to this one', REMOTE_A, LOCAL],
    ['another computer to a third', REMOTE_A, REMOTE_B],
    ['this computer to another', LOCAL, REMOTE_A],
    ['this computer to another port of it', LOCAL, 'http://127.0.0.1:3900'],
  ])('is not given after the address moved from %s', async (_name, from, to) => {
    pairedWith(from);
    expect(await give(store, to)).toEqual({ result: 'no-token', given: [] });
  });

  it.each([REMOTE_A, LOCAL])('is not given for %s once replaced, though the person is still paired', async url => {
    pairedWith(url);
    secrets.set(WORDSTATION_SECRET_ID, 'adapter-of-another');
    expect(store.getToken(url)).toBe('human');
    expect(await give(store, url)).toEqual({ result: 'unbound', given: [] });
  });

  it('is never the one in the environment', async () => {
    const before = process.env[WORDSTATION_TOKEN_ENV_VAR];
    process.env[WORDSTATION_TOKEN_ENV_VAR] = 'adapter-env';
    try {
      pairedWith(REMOTE_A);
      secrets.delete(WORDSTATION_SECRET_ID);
      expect(await give(store, REMOTE_A)).toEqual({ result: 'no-token', given: [] });
    } finally {
      if (before === undefined) delete process.env[WORDSTATION_TOKEN_ENV_VAR];
      else process.env[WORDSTATION_TOKEN_ENV_VAR] = before;
    }
  });

  it.each([
    ['from before the hash was kept', undefined],
    ['with a damaged hash', null],
  ])('is not given for a pairing %s', async (_name, adapterTokenSha256) => {
    for (const url of [LOCAL, REMOTE_A]) {
      pairedWith(url, { adapterTokenSha256 });
      expect(await give(store, url)).toEqual({ result: 'unbound', given: [] });
    }
  });

  describe.each([
    ['from before the hash was kept', { adapterTokenSha256: undefined }],
    ['that has it', { adapterTokenSha256: createHash('sha256').update('adapter-local').digest('hex') }],
  ])('when pairing with another server does not finish over a pairing %s', (_name, change) => {
    const REFUSED = new Error('storage is not available');

    /** Pairs again with the test server, stopping where the session record is written. */
    const pairAgain = (onRecord: () => void) => {
      secrets.set(WORDSTATION_SECRET_ID, 'adapter-local');
      pairedWith(LOCAL, change);
      return new WordstationHumanSessionStore({
        getSecret: id => secrets.get(id) ?? null,
        setSecret: (id, secret) => {
          if (id === WORDSTATION_HUMAN_SECRET_ID) onRecord();
          secrets.set(id, secret);
        },
      }).pair(serverUrl, 'code', 'device');
    };

    it('keeps the new token from the old server when the record cannot be written', async () => {
      const result = await pairAgain(() => { throw REFUSED; });
      expect(result).toMatchObject({ ok: false, reason: 'storage' });
      expect(secrets.get(WORDSTATION_SECRET_ID)).toBe('adapter-a');
      expect(await give(store, LOCAL)).toEqual({ result: 'unbound', given: [] });
      expect(await give(store, serverUrl)).toEqual({ result: 'no-token', given: [] });
    });

    it('keeps the new token from the old server when it stopped between the two writes', async () => {
      // What storage held at that moment is all that a restarted Obsidian finds.
      let left = new Map<string, string>();
      await pairAgain(() => { left = new Map(secrets); });
      secrets = left;
      expect(secrets.get(WORDSTATION_SECRET_ID)).toBe('adapter-a');
      expect(await give(store, LOCAL)).toEqual({ result: 'unbound', given: [] });
      expect(await give(store, serverUrl)).toEqual({ result: 'no-token', given: [] });
    });
  });
});
