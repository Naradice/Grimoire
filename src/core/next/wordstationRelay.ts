import { validateWordstationBaseUrl } from '../inbox/wordstationClient';
import { CoreHttpError } from './CoreHttpClient';

/**
 * Core registers `ask_human` items with wordstation itself, so it needs the
 * address of the server the person chose in Grimoire's settings. The plugin is
 * the one place that address is set; Core is told it, never asked to guess it,
 * and says back where it is sending and what has not got there.
 */

export interface CoreWordstationRelayStatus {
  readonly configured: boolean;
  readonly url: string | null;
  readonly waiting: { readonly queued: number; readonly withdrawals: number; readonly since: number | null };
  readonly lastAttempt: { readonly outcome: string; readonly at: number } | null;
  /** What Core's token may do, asked of the server. Absent from a Core older than this check. */
  readonly access?: { readonly state: string; readonly missing?: readonly string[] } | null;
}

export interface WordstationRelayClient {
  setWordstationRelayUrl(url: string): Promise<{ url: string }>;
  getWordstationRelay(): Promise<CoreWordstationRelayStatus>;
  setWordstationRelayToken?(token: string, url: string): Promise<void>;
}

export type WordstationRelayTokenResult = 'given' | 'mismatch' | 'unbound' | 'no-token' | 'not-configured' | 'unsupported' | 'failed';

export type WordstationRelayReading =
  | { readonly kind: 'status'; readonly status: CoreWordstationRelayStatus }
  /** Core was started without a wordstation, so it has nowhere to send. */
  | { readonly kind: 'not-configured' }
  /** A Core from before the address could be set. */
  | { readonly kind: 'unsupported' }
  /** The setting names a server Core's token may not be sent to: plain HTTP to another computer, or no URL. */
  | { readonly kind: 'insecure' };

export type WordstationRelayKey =
  | 'inSync' | 'mismatch' | 'unreachable' | 'unauthorized' | 'tokenMissing' | 'missingScopes'
  | 'unsupported' | 'notConfigured' | 'insecure';

export interface WordstationRelayAssessment {
  readonly ok: boolean;
  /** Under `settings.wordstationRelay.` in the locale files. */
  readonly key: WordstationRelayKey;
  readonly params: Record<string, string | number>;
}

/**
 * The address as Core takes and repeats it: `http://<loopback ip>:<port>` on
 * this machine, or `https://<host>` anywhere. Core's token never crosses a
 * network in plain HTTP, so another host has no such address without TLS.
 */
export function coreWordstationAddress(url: string): string | null {
  let parsed: URL;
  try {
    parsed = new URL(url.trim());
  } catch {
    return null;
  }
  if (parsed.protocol === 'https:') {
    return validateWordstationBaseUrl(url).ok ? `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, '') : null;
  }
  if (parsed.protocol !== 'http:') return null;
  const host = parsed.hostname === 'localhost' ? '127.0.0.1' : parsed.hostname;
  const loopback = host === '[::1]' || /^127(?:\.\d{1,3}){3}$/.test(host);
  return loopback ? `http://${host}:${parsed.port || '80'}` : null;
}

/** Tells Core the address in the setting, then reads how it is doing. Null when Core cannot be asked. */
export async function syncWordstationRelay(
  client: WordstationRelayClient,
  pluginUrl: string,
): Promise<WordstationRelayReading | null> {
  const address = coreWordstationAddress(pluginUrl);
  if (!address) return { kind: 'insecure' };
  try {
    await client.setWordstationRelayUrl(address);
  } catch (error) {
    if (error instanceof CoreHttpError && error.status === 503) return { kind: 'not-configured' };
    // 400: a Core from before HTTPS takes only an address on this machine.
    if (error instanceof CoreHttpError && [400, 404, 405].includes(error.status ?? 0)) {
      return { kind: 'unsupported' };
    }
    return null;
  }
  return readWordstationRelay(client);
}

/**
 * Gives Core the token this plugin's own wordstation connection holds, so one
 * connection code serves both and nobody writes Core's token file by hand. It
 * is the same adapter principal, which holds the scopes Core registers with.
 * The value goes to Core over loopback and is never put in a result or message.
 * It goes with the server it is for, so a Core that follows another refuses it.
 * Null is a token that cannot be told to be that server's, which is not given.
 */
export async function giveWordstationRelayToken(
  client: WordstationRelayClient,
  token: string | null,
  pluginUrl: string,
): Promise<WordstationRelayTokenResult> {
  if (token === null) return 'unbound';
  const address = coreWordstationAddress(pluginUrl);
  if (!address) return 'failed';
  if (!token || !client.setWordstationRelayToken) return token ? 'unsupported' : 'no-token';
  try {
    await client.setWordstationRelayToken(token, address);
    return 'given';
  } catch (error) {
    if (error instanceof CoreHttpError && error.status === 503) return 'not-configured';
    if (error instanceof CoreHttpError && error.status === 409) return 'mismatch';
    // 422: a Core from before a token named its server.
    if (error instanceof CoreHttpError && [404, 405, 422].includes(error.status ?? 0)) return 'unsupported';
    return 'failed';
  }
}

export async function readWordstationRelay(client: WordstationRelayClient): Promise<WordstationRelayReading | null> {
  try {
    return { kind: 'status', status: await client.getWordstationRelay() };
  } catch (error) {
    return error instanceof CoreHttpError && error.status === 404 ? { kind: 'unsupported' } : null;
  }
}

const FAILURES: Record<string, WordstationRelayKey> = {
  unreachable: 'unreachable',
  unavailable: 'unreachable',
  unauthorized: 'unauthorized',
  'token-missing': 'tokenMissing',
};

export function assessWordstationRelay(
  reading: WordstationRelayReading,
  pluginUrl: string,
): WordstationRelayAssessment {
  const address = coreWordstationAddress(pluginUrl);
  if (reading.kind === 'insecure' || !address) {
    return { ok: false, key: 'insecure', params: { url: pluginUrl.trim() } };
  }
  if (reading.kind === 'unsupported') return { ok: false, key: 'unsupported', params: {} };
  if (reading.kind === 'not-configured' || !reading.status.configured) {
    return { ok: false, key: 'notConfigured', params: {} };
  }
  const { status } = reading;
  if (status.url !== address) {
    return { ok: false, key: 'mismatch', params: { url: address, coreUrl: status.url ?? '' } };
  }
  const count = status.waiting.queued + status.waiting.withdrawals;
  // Said with nothing waiting to be sent: what a narrow or refused token loses is the answers.
  if (status.access?.state === 'missing-scopes') {
    return { ok: false, key: 'missingScopes', params: { url: address, missing: (status.access.missing ?? []).join(', ') } };
  }
  const refused = status.access?.state === 'unauthorized' || status.access?.state === 'token-missing';
  if (refused) return { ok: false, key: FAILURES[status.access.state], params: { url: address, count } };
  const failure = count > 0 && status.lastAttempt ? FAILURES[status.lastAttempt.outcome] : undefined;
  if (failure) return { ok: false, key: failure, params: { url: address, count } };
  return { ok: true, key: 'inSync', params: { url: address } };
}
