import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { quarantineEmptyControlRecords } from '@/app/storage/quarantineEmptyControlRecords';
import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';

const INTENT = '.grimoire/control/transaction-intents/tx-1.json';
const QUARANTINED = '.grimoire/control-quarantine/transaction-intents_tx-1.json';

describe('empty control records', () => {
  it('moves an empty record out of the control store and leaves the rest', async () => {
    const adapter = createDurableInMemoryVaultAdapter({
      [INTENT]: '',
      '.grimoire/control/execution-runs/run-1.json': '{"kept":true}',
      '.grimoire/sessions/conv-1.meta.json': '',
    });

    const moved = await quarantineEmptyControlRecords(adapter);

    expect(moved).toEqual([INTENT]);
    expect([...adapter.files.keys()].sort()).toEqual([
      QUARANTINED,
      '.grimoire/control/execution-runs/run-1.json',
      '.grimoire/sessions/conv-1.meta.json',
    ]);
  });

  it('lets the write recovery bring back the value saved beside an empty record', async () => {
    const adapter = createDurableInMemoryVaultAdapter({
      [INTENT]: '',
      [`${INTENT}.backup`]: 'old value',
    });

    await quarantineEmptyControlRecords(adapter);

    await expect(new VaultDurableStorage(adapter).read(INTENT)).resolves.toBe('old value');
  });

  it('does not overwrite what an earlier start set aside', async () => {
    const adapter = createDurableInMemoryVaultAdapter({ [INTENT]: '', [QUARANTINED]: '' });

    await quarantineEmptyControlRecords(adapter, () => 42);

    expect([...adapter.files.keys()].sort()).toEqual([`${QUARANTINED}.42`, QUARANTINED].sort());
  });

  it('keeps a record that has content, however unreadable', async () => {
    const adapter = createDurableInMemoryVaultAdapter({ [INTENT]: 'not json' });

    await expect(quarantineEmptyControlRecords(adapter)).resolves.toEqual([]);
    expect(adapter.files.get(INTENT)).toBe('not json');
  });
});
