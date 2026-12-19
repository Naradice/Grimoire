import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import type * as StorageModule from '@/app/storage/VaultDurableStorage';

const PATH = '.grimoire/control/runs/run-1.json';

/** A plugin reload evaluates the bundle again, so nothing held in the module carries over. */
function loadedPlugin(): typeof StorageModule.VaultDurableStorage {
  let loaded: typeof StorageModule.VaultDurableStorage | undefined;
  jest.isolateModules(() => {
    loaded = jest.requireActual<typeof StorageModule>(
      '@/app/storage/VaultDurableStorage',
    ).VaultDurableStorage;
  });
  return loaded!;
}

describe('VaultDurableStorage across a plugin reload', () => {
  it('lets the unloading instance finish a write before the new one recovers the record', async () => {
    const adapter = createDurableInMemoryVaultAdapter({ [PATH]: 'old' });
    const rename = adapter.rename.bind(adapter);
    let release!: () => void;
    let held!: () => void;
    const reached = new Promise<void>(resolve => { held = resolve; });
    const gate = new Promise<void>(resolve => { release = resolve; });
    adapter.rename = async (from: string, to: string) => {
      // Obsidian's adapter refuses to rename onto a file.
      if (adapter.files.has(to)) throw new Error('Destination file already exists!');
      // The old write stops between moving the record aside and publishing the new one.
      if (from === `${PATH}.pending`) {
        held();
        await gate;
        if (adapter.files.has(to)) throw new Error('Destination file already exists!');
      }
      return rename(from, to);
    };
    const unloading = new (loadedPlugin())(adapter);
    const starting = new (loadedPlugin())(adapter);

    const written = unloading.writeAtomic(PATH, 'new');
    await reached;
    const read = starting.read(PATH);
    await new Promise(resolve => setTimeout(resolve, 0));
    release();

    await expect(written).resolves.toBeUndefined();
    await expect(read).resolves.toBe('new');
    expect([...adapter.files]).toEqual([[PATH, 'new']]);
  });
});
