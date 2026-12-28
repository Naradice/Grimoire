import { CoreHttpError } from '../../../../src/core/next/CoreHttpClient';
import {
  assessWordstationRelay,
  coreWordstationAddress,
  type CoreWordstationRelayStatus,
  giveWordstationRelayToken,
  syncWordstationRelay,
  type WordstationRelayClient,
} from '../../../../src/core/next/wordstationRelay';

const status = (overrides: Partial<CoreWordstationRelayStatus> = {}): CoreWordstationRelayStatus => ({
  configured: true,
  url: 'http://127.0.0.1:3841',
  waiting: { queued: 0, withdrawals: 0, since: null },
  lastAttempt: null,
  ...overrides,
});

describe('coreWordstationAddress', () => {
  it.each([
    ['http://127.0.0.1:3841', 'http://127.0.0.1:3841'],
    ['http://127.0.0.1:3841/', 'http://127.0.0.1:3841'],
    ['  http://localhost:3841  ', 'http://127.0.0.1:3841'],
    ['http://[::1]:3841', 'http://[::1]:3841'],
    ['http://127.0.0.1', 'http://127.0.0.1:80'],
    ['https://ws.example.ts.net/', 'https://ws.example.ts.net'],
    ['https://ws.example.com:443', 'https://ws.example.com'],
    ['https://ws.example.com:8443/inbox/', 'https://ws.example.com:8443/inbox'],
  ])('writes %s as the address Core takes', (url, expected) => {
    expect(coreWordstationAddress(url)).toBe(expected);
  });

  it.each(['', 'not a url', 'https://user:pass@ws.example.com', 'https://ws.example.com/?a=b', 'http://wordstation.example.com:3841', 'http://100.64.0.1:3841'])(
    'has no address Core could take for %p',
    url => {
      expect(coreWordstationAddress(url)).toBeNull();
    },
  );
});

describe('assessWordstationRelay', () => {
  const pluginUrl = 'http://127.0.0.1:3841';

  it('reports Core following the same server as in agreement', () => {
    expect(assessWordstationRelay({ kind: 'status', status: status() }, pluginUrl))
      .toEqual({ ok: true, key: 'inSync', params: { url: pluginUrl } });
  });

  it.each([
    [{ state: 'missing-scopes', missing: ['items:read', 'deliveries:ack'] }, 'missingScopes'],
    [{ state: 'unauthorized' }, 'unauthorized'],
    [{ state: 'token-missing' }, 'tokenMissing'],
  ])('reports a token that cannot do its work (%p) with nothing waiting', (access, key) => {
    const reading = assessWordstationRelay({ kind: 'status', status: status({ access }) }, pluginUrl);
    expect(reading).toMatchObject({ ok: false, key });
  });

  it('says so when Core points somewhere else than the setting', () => {
    expect(assessWordstationRelay({ kind: 'status', status: status({ url: 'http://127.0.0.1:3840' }) }, pluginUrl))
      .toEqual({ ok: false, key: 'mismatch', params: { url: pluginUrl, coreUrl: 'http://127.0.0.1:3840' } });
  });

  it.each([
    ['unreachable', 'unreachable'],
    ['unavailable', 'unreachable'],
    ['unauthorized', 'unauthorized'],
    ['token-missing', 'tokenMissing'],
  ])('tells a %s server from the others while questions wait', (outcome, key) => {
    const waiting = { queued: 2, withdrawals: 1, since: 1 };
    expect(assessWordstationRelay(
      { kind: 'status', status: status({ waiting, lastAttempt: { outcome, at: 5 } }) },
      pluginUrl,
    )).toEqual({ ok: false, key, params: { url: pluginUrl, count: 3 } });
  });

  it('stays quiet about a failure nothing is waiting on', () => {
    expect(assessWordstationRelay(
      { kind: 'status', status: status({ lastAttempt: { outcome: 'unauthorized', at: 5 } }) },
      pluginUrl,
    ).ok).toBe(true);
  });

  it('explains a Core that has no wordstation, an old one, and an address it cannot take', () => {
    expect(assessWordstationRelay({ kind: 'status', status: status({ configured: false, url: null }) }, pluginUrl).key)
      .toBe('notConfigured');
    expect(assessWordstationRelay({ kind: 'not-configured' }, pluginUrl).key).toBe('notConfigured');
    expect(assessWordstationRelay({ kind: 'unsupported' }, pluginUrl).key).toBe('unsupported');
    expect(assessWordstationRelay({ kind: 'status', status: status() }, 'http://ws.example.com').key).toBe('insecure');
  });
});

describe('syncWordstationRelay', () => {
  const client = (overrides: Partial<WordstationRelayClient> = {}): WordstationRelayClient & { sent: string[] } => {
    const sent: string[] = [];
    return {
      sent,
      setWordstationRelayUrl: async url => { sent.push(url); return { url }; },
      getWordstationRelay: async () => status(),
      ...overrides,
    };
  };

  it('tells Core the new address before reading how it is doing', async () => {
    const core = client();
    const reading = await syncWordstationRelay(core, 'http://localhost:3841');
    expect(core.sent).toEqual(['http://127.0.0.1:3841']);
    expect(reading).toEqual({ kind: 'status', status: status() });
  });

  it('does not send an address Core would refuse', async () => {
    const core = client();
    expect(await syncWordstationRelay(core, 'http://ws.example.com')).toEqual({ kind: 'insecure' });
    expect(core.sent).toEqual([]);
  });

  it('tells Core a server on another computer, and an older Core that refuses it', async () => {
    const core = client();
    await syncWordstationRelay(core, 'https://ws.example.ts.net/');
    expect(core.sent).toEqual(['https://ws.example.ts.net']);
    const old = client({ setWordstationRelayUrl: async () => { throw new CoreHttpError('no', 400); } });
    expect(await syncWordstationRelay(old, 'https://ws.example.ts.net')).toEqual({ kind: 'unsupported' });
  });

  it('reads a Core with no wordstation, and one from before the route', async () => {
    const refuse = (statusCode: number) => client({
      setWordstationRelayUrl: async () => { throw new CoreHttpError('no', statusCode); },
    });
    expect(await syncWordstationRelay(refuse(503), 'http://127.0.0.1:3841')).toEqual({ kind: 'not-configured' });
    expect(await syncWordstationRelay(refuse(404), 'http://127.0.0.1:3841')).toEqual({ kind: 'unsupported' });
  });

  it('gives up quietly when Core cannot be asked', async () => {
    const down = client({ setWordstationRelayUrl: async () => { throw new Error('ECONNREFUSED'); } });
    expect(await syncWordstationRelay(down, 'http://127.0.0.1:3841')).toBeNull();
  });
});

describe('giveWordstationRelayToken', () => {
  const core = (fail?: unknown) => {
    const given: string[] = [];
    const client = {
      setWordstationRelayUrl: async (url: string) => ({ url }),
      getWordstationRelay: async () => status(),
      setWordstationRelayToken: async (token: string, url: string) => {
        if (fail) throw fail;
        given.push(`${token} for ${url}`);
      },
    };
    return { client, given };
  };

  it('hands Core the connection’s own token', async () => {
    const { client, given } = core();
    expect(await giveWordstationRelayToken(client, 'ws_adp_secret', 'http://localhost:3841')).toBe('given');
    expect(given).toEqual(['ws_adp_secret for http://127.0.0.1:3841']);
  });

  it('has nothing to hand over without a connection', async () => {
    const { client, given } = core();
    expect(await giveWordstationRelayToken(client, '', 'http://localhost:3841')).toBe('no-token');
    expect(given).toEqual([]);
  });

  it('tells a Core that follows another server, or takes no server name, from a failure', async () => {
    const give = (status: number) =>
      giveWordstationRelayToken(core(new CoreHttpError('no', status)).client, 'ws_adp_secret', 'https://ws.example.com');
    expect(await give(409)).toBe('mismatch');
    expect(await give(422)).toBe('unsupported');
  });

  it('reports a refusal or a Core that cannot be asked without repeating the token', async () => {
    expect(await giveWordstationRelayToken(core(new CoreHttpError('ws_adp_secret', 503)).client, 'ws_adp_secret', 'http://localhost:3841'))
      .toBe('not-configured');
    expect(await giveWordstationRelayToken(core(new CoreHttpError('x', 404)).client, 'ws_adp_secret', 'http://localhost:3841'))
      .toBe('unsupported');
    expect(await giveWordstationRelayToken(core(new Error('ws_adp_secret down')).client, 'ws_adp_secret', 'http://localhost:3841'))
      .toBe('failed');
  });
});
