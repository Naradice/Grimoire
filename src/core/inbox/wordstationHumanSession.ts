/**
 * Connects Grimoire to wordstation with one code the person issues in the web
 * UI, and keeps the two credentials it returns apart.
 *
 * The adapter token is what the plugin, and so the AI in it, works with; the
 * server refuses it for answers. The person's session answers and dismisses,
 * and is used only for what the person does in the Inbox view. It is kept
 * outside the vault, bound to the server that issued it, and has no environment
 * fallback, which every process an agent starts would inherit.
 */

import { createHash } from 'node:crypto';

import { isLoopbackHostname, sanitizeWordstationDisplayUrl, WordstationHttpClient } from './wordstationClient';
import { type SecretStorageLike, WordstationTokenStore } from './wordstationTokenStore';

export const WORDSTATION_HUMAN_SECRET_ID = 'grimoire-wordstation-human-session';

export interface WordstationHumanSession {
  readonly baseUrl: string;
  readonly token: string;
  /** Which adapter token the same pairing issued. Absent from a pairing made before this was kept. */
  readonly adapterTokenSha256?: string;
}

function fingerprint(token: string): string {
  return createHash('sha256').update(token, 'utf8').digest('hex');
}

function isLocal(baseUrl: string): boolean {
  try {
    const url = new URL(baseUrl);
    return url.protocol === 'http:' && isLoopbackHostname(url.hostname);
  } catch {
    return false;
  }
}

export type WordstationPairResult =
  | { readonly ok: true }
  | {
    readonly ok: false;
    readonly reason: 'rejected' | 'wrong-code' | 'storage' | 'unreachable';
    readonly message: string;
  };

interface PairResponse {
  readonly token?: string;
  readonly adapterToken?: string;
}

interface MeResponse {
  readonly scopes?: readonly string[];
}

function sameServer(a: string, b: string): boolean {
  return sanitizeWordstationDisplayUrl(a) === sanitizeWordstationDisplayUrl(b);
}

export class WordstationHumanSessionStore {
  constructor(private readonly secretStorage: SecretStorageLike | null) {}

  /** The session token for this server, or '' when not paired with it. */
  getToken(baseUrl: string): string {
    const session = this.read();
    return session && sameServer(session.baseUrl, baseUrl) ? session.token : '';
  }

  /**
   * The adapter token, when it is known to be the one this server issued: '' when not paired with
   * the server, null when paired but the stored token cannot be told to be that pairing's. The
   * environment's token names no server, so it is never the answer.
   */
  getAdapterTokenFor(baseUrl: string): string | null {
    const session = this.read();
    if (!session || !sameServer(session.baseUrl, baseUrl)) return '';
    const token = new WordstationTokenStore({ secretStorage: this.secretStorage, env: {} }).getToken();
    if (!token) return '';
    // An older pairing with a server on this machine is taken at its word; no other is.
    const known = session.adapterTokenSha256 === undefined
      ? isLocal(session.baseUrl)
      : session.adapterTokenSha256 === fingerprint(token);
    return known ? token : null;
  }

  async pair(baseUrl: string, code: string, deviceName: string): Promise<WordstationPairResult> {
    if (!this.secretStorage) {
      return { ok: false, reason: 'storage', message: 'Secret storage is not available.' };
    }
    const paired = await new WordstationHttpClient({ baseUrl, token: '' }).request<PairResponse>(
      'POST',
      '/api/v1/auth/pair',
      { body: { code: code.trim(), deviceName, authMode: 'token' } },
    );
    if (!paired.ok) {
      return {
        ok: false,
        reason: paired.retryable ? 'unreachable' : 'rejected',
        message: paired.message,
      };
    }
    const { token, adapterToken } = paired.data;
    if (!token) {
      return { ok: false, reason: 'rejected', message: 'The server returned no session token.' };
    }

    // Only a Grimoire connection code yields both credentials. Any other kind
    // (a PC code can also manage devices) is ended at once and not kept.
    const client = new WordstationHttpClient({ baseUrl, token });
    const me = await client.request<MeResponse>('GET', '/api/v1/me');
    const usable = me.ok
      && adapterToken
      && me.data.scopes?.includes('answers:write')
      && !me.data.scopes.includes('sessions:manage');
    if (!usable) {
      await this.logout(baseUrl, token, adapterToken);
      return me.ok
        ? { ok: false, reason: 'wrong-code', message: 'That is not a Grimoire connection code.' }
        : { ok: false, reason: 'unreachable', message: me.message };
    }

    if (
      !new WordstationTokenStore({ secretStorage: this.secretStorage }).setToken(adapterToken)
      || !this.write({
        baseUrl: sanitizeWordstationDisplayUrl(baseUrl),
        token,
        adapterTokenSha256: fingerprint(adapterToken.trim()),
      })
    ) {
      await this.logout(baseUrl, token, adapterToken);
      return { ok: false, reason: 'storage', message: 'The session could not be saved.' };
    }
    return { ok: true };
  }

  /** Ends both sessions on their server (best effort) and forgets them here. */
  async unpair(): Promise<void> {
    const session = this.read();
    const tokens = new WordstationTokenStore({ secretStorage: this.secretStorage, env: {} });
    const adapterToken = tokens.getToken();
    this.write(null);
    tokens.clearToken();
    if (session) {
      await this.logout(session.baseUrl, session.token, adapterToken);
    }
  }

  private async logout(baseUrl: string, ...tokens: (string | undefined)[]): Promise<void> {
    for (const token of tokens) {
      if (token) {
        await new WordstationHttpClient({ baseUrl, token }).request('POST', '/api/v1/auth/logout', { body: {} });
      }
    }
  }

  private read(): WordstationHumanSession | null {
    try {
      const raw = this.secretStorage?.getSecret(WORDSTATION_HUMAN_SECRET_ID);
      if (!raw) return null;
      const parsed = JSON.parse(raw) as Partial<WordstationHumanSession>;
      return typeof parsed.baseUrl === 'string' && typeof parsed.token === 'string' && parsed.token
        ? {
          baseUrl: parsed.baseUrl,
          token: parsed.token,
          // Kept as it is, so that a damaged one matches nothing instead of passing for an older pairing.
          ...(parsed.adapterTokenSha256 === undefined ? {} : { adapterTokenSha256: parsed.adapterTokenSha256 }),
        }
        : null;
    } catch {
      return null;
    }
  }

  private write(session: WordstationHumanSession | null): boolean {
    if (!this.secretStorage) return false;
    try {
      this.secretStorage.setSecret(WORDSTATION_HUMAN_SECRET_ID, session ? JSON.stringify(session) : '');
      return true;
    } catch {
      return false;
    }
  }
}
