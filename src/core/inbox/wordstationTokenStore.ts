/**
 * Secure, out-of-vault storage for the wordstation adapter token.
 *
 * Uses Obsidian's `app.secretStorage` (backed by OS credential storage on desktop)
 * with a read-only fallback to the `WORDSTATION_ADAPTER_TOKEN` environment variable.
 * Never persists tokens to `.grimoire/grimoire-settings.json` or any vault file.
 */

export const WORDSTATION_SECRET_ID = 'grimoire-wordstation-adapter-token';
export const WORDSTATION_TOKEN_ENV_VAR = 'WORDSTATION_ADAPTER_TOKEN';

/** Minimal structural contract matching Obsidian 1.11.4+ `SecretStorage`. */
export interface SecretStorageLike {
  getSecret(id: string): string | null;
  setSecret(id: string, secret: string): void;
}

export interface WordstationTokenStoreOptions {
  readonly secretStorage?: SecretStorageLike | null;
  readonly env?: Readonly<Record<string, string | undefined>>;
}

export class WordstationTokenStore {
  private readonly secretStorage: SecretStorageLike | null;
  private readonly env: Readonly<Record<string, string | undefined>>;

  constructor(options: WordstationTokenStoreOptions = {}) {
    this.secretStorage = options.secretStorage ?? null;
    this.env = options.env ?? process.env;
  }

  /**
   * Resolves the active adapter token: OS/Obsidian secret storage first,
   * falling back to `WORDSTATION_ADAPTER_TOKEN` in the process environment.
   */
  getToken(): string {
    const stored = this.readStoredSecret();
    if (stored.length > 0) {
      return stored;
    }
    const fromEnv = this.env[WORDSTATION_TOKEN_ENV_VAR];
    return typeof fromEnv === 'string' ? fromEnv.trim() : '';
  }

  /** Returns only the secret stored in Obsidian's SecretStorage (ignoring env fallback). */
  readStoredSecret(): string {
    if (!this.secretStorage) return '';
    try {
      const value = this.secretStorage.getSecret(WORDSTATION_SECRET_ID);
      return typeof value === 'string' ? value.trim() : '';
    } catch {
      return '';
    }
  }

  /** Stores or rotates the adapter token in Obsidian's SecretStorage. */
  setToken(token: string): boolean {
    if (!this.secretStorage) return false;
    try {
      this.secretStorage.setSecret(WORDSTATION_SECRET_ID, token.trim());
      return true;
    } catch {
      return false;
    }
  }

  /** Clears the stored adapter token from Obsidian's SecretStorage. */
  clearToken(): boolean {
    return this.setToken('');
  }
}
