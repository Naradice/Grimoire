import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { INBOX_QUARANTINE_PATH, quarantineEmptyInboxRecords } from '@/app/storage/quarantineEmptyControlRecords';
import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';
import { InboxStore } from '@/core/inbox/InboxStore';

const EMPTY = '.grimoire/inbox/item-1.json';

describe('empty inbox records', () => {
  it('moves a zero-byte item aside before the store reads it', async () => {
    const adapter = createDurableInMemoryVaultAdapter({
      [EMPTY]: '',
      '.grimoire/control/execution-runs/run-1.json': '',
    });

    const moved = await quarantineEmptyInboxRecords(adapter);

    expect(moved).toEqual([EMPTY]);
    expect(INBOX_QUARANTINE_PATH).toBe('.grimoire/inbox-quarantine');
    expect([...adapter.files.keys()].sort()).toEqual([
      '.grimoire/control/execution-runs/run-1.json',
      '.grimoire/inbox-quarantine/item-1.json',
    ]);

    const store = new InboxStore(new VaultDurableStorage(adapter));
    await store.load();
    expect(store.unreadable()).toEqual([]);
  });
});
