import { createInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { GRIMOIRE_SETTINGS_PATH, GrimoireSettingsStorage } from '@/app/settings/GrimoireSettingsStorage';
import {
  type SecretStorageLike,
  WORDSTATION_SECRET_ID,
  WORDSTATION_TOKEN_ENV_VAR,
  WordstationTokenStore,
} from '@/core/inbox/wordstationTokenStore';

function createFakeSecretStorage(): SecretStorageLike & { map: Map<string, string> } {
  const map = new Map<string, string>();
  return {
    map,
    getSecret: id => map.get(id) ?? null,
    setSecret: (id, secret) => {
      if (secret.length === 0) map.delete(id);
      else map.set(id, secret);
    },
  };
}

describe('WordstationTokenStore & vault settings hygiene', () => {
  it('reads, updates, and clears tokens via SecretStorage with env fallback', () => {
    const secretStorage = createFakeSecretStorage();
    const env = { [WORDSTATION_TOKEN_ENV_VAR]: 'ws_adp_from_env' };
    const store = new WordstationTokenStore({ secretStorage, env });

    // Falls back to environment variable when SecretStorage is empty
    expect(store.readStoredSecret()).toBe('');
    expect(store.getToken()).toBe('ws_adp_from_env');

    // Stored secret takes precedence over env fallback
    expect(store.setToken('  ws_adp_stored_v1  ')).toBe(true);
    expect(secretStorage.map.get(WORDSTATION_SECRET_ID)).toBe('ws_adp_stored_v1');
    expect(store.readStoredSecret()).toBe('ws_adp_stored_v1');
    expect(store.getToken()).toBe('ws_adp_stored_v1');

    // Rotation overwrites stored secret
    expect(store.setToken('ws_adp_stored_v2')).toBe(true);
    expect(store.getToken()).toBe('ws_adp_stored_v2');

    // Clearing removes stored secret and falls back to env
    expect(store.clearToken()).toBe(true);
    expect(store.readStoredSecret()).toBe('');
    expect(store.getToken()).toBe('ws_adp_from_env');
  });

  it('never writes wordstationToken to .grimoire/grimoire-settings.json and purges legacy values on load', async () => {
    const legacyContent = JSON.stringify({
      inboxBackend: 'wordstation',
      wordstationUrl: 'http://127.0.0.1:3840',
      wordstationToken: 'ws_adp_leaked_plaintext_token',
    });
    const adapter = createInMemoryVaultAdapter({ [GRIMOIRE_SETTINGS_PATH]: legacyContent });
    const storage = new GrimoireSettingsStorage(adapter);

    const loaded = await storage.load();
    expect('wordstationToken' in loaded).toBe(false);

    // Load must have purged the legacy plaintext token from disk
    const persistedAfterLoad = adapter.files.get(GRIMOIRE_SETTINGS_PATH) ?? '';
    expect(persistedAfterLoad).not.toContain('ws_adp_leaked_plaintext_token');
    expect(persistedAfterLoad).not.toContain('wordstationToken');

    // Explicitly saving with an injected wordstationToken property must still strip it
    await storage.save({
      ...loaded,
      wordstationToken: 'ws_adp_should_not_persist',
    });
    const persistedAfterSave = adapter.files.get(GRIMOIRE_SETTINGS_PATH) ?? '';
    expect(persistedAfterSave).not.toContain('ws_adp_should_not_persist');
    expect(persistedAfterSave).not.toContain('wordstationToken');
  });
});
