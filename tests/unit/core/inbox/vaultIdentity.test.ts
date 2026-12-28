import { inboxVaultId } from '../../../../src/core/inbox/vaultIdentity';

describe('inboxVaultId', () => {
  const appWith = (kept = new Map<string, unknown>()) => ({
    loadLocalStorage: (key: string) => kept.get(key) ?? null,
    saveLocalStorage: (key: string, data: unknown) => { kept.set(key, data); },
  });

  it('is made once for a vault on a computer', () => {
    const app = appWith();
    const id = inboxVaultId(app);
    expect(id).toBeTruthy();
    expect(inboxVaultId(app)).toBe(id);
    expect(inboxVaultId(appWith())).not.toBe(id);
  });

  it('is none where it could not be kept', () => {
    expect(inboxVaultId(undefined)).toBeUndefined();
    expect(inboxVaultId({ loadLocalStorage: () => null, saveLocalStorage: () => {} })).toBeUndefined();
    expect(inboxVaultId({ loadLocalStorage: () => { throw new Error('denied'); } })).toBeUndefined();
  });
});
