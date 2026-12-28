import { randomUUID } from 'node:crypto';

const VAULT_ID_KEY = 'grimoire-inbox-vault-id';

export interface VaultLocalStorage {
  loadLocalStorage?(key: string): unknown;
  saveLocalStorage?(key: string, data: unknown): void;
}

/**
 * Which vault on which computer this is, for a wordstation several of them share. Names do not
 * tell them apart: a synced vault has one name everywhere. Obsidian's local storage is per vault
 * and per computer and does not sync. Undefined where it cannot be kept, rather than an id that
 * would differ next time.
 */
export function inboxVaultId(app: VaultLocalStorage | undefined): string | undefined {
  try {
    const kept = app?.loadLocalStorage?.(VAULT_ID_KEY);
    if (typeof kept === 'string' && kept) return kept;
    const made = randomUUID();
    app?.saveLocalStorage?.(VAULT_ID_KEY, made);
    return app?.loadLocalStorage?.(VAULT_ID_KEY) === made ? made : undefined;
  } catch {
    return undefined;
  }
}
