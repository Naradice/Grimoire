import { createDurableInMemoryVaultAdapter } from '@test/helpers/inMemoryVaultAdapter';

import { VaultDurableStorage } from '@/app/storage/VaultDurableStorage';

const PATH = '.grimoire/control/transaction-intents/tx-1.json';
const BACKUP = `${PATH}.backup`;

function lockError(code = 'EBUSY'): Error {
  return Object.assign(new Error(`${code}: resource busy or locked`), { code });
}

/** Refuses the next `times` calls of one operation on one path, as a sync client does. */
function lock(
  adapter: ReturnType<typeof createDurableInMemoryVaultAdapter>,
  operation: 'delete' | 'rename' | 'write',
  path: string,
  times: number,
  code?: string,
): void {
  const target = adapter as unknown as Record<string, (...args: string[]) => Promise<void>>;
  const original = target[operation];
  let remaining = times;
  target[operation] = async (...args: string[]) => {
    if (args[0] === path && remaining > 0) {
      remaining -= 1;
      throw lockError(code);
    }
    return original(...args);
  };
}

describe('VaultDurableStorage with a file another process holds', () => {
  function setup() {
    const adapter = createDurableInMemoryVaultAdapter({ [PATH]: 'old' });
    const waits: number[] = [];
    const storage = new VaultDurableStorage(adapter, {
      wait: async milliseconds => {
        waits.push(milliseconds);
      },
    });
    return { adapter, storage, waits };
  }

  it.each(['EBUSY', 'EPERM', 'EACCES'])('waits out a short %s lock', async code => {
    const { adapter, storage, waits } = setup();
    lock(adapter, 'delete', BACKUP, 2, code);

    await storage.writeAtomic(PATH, 'new');

    expect([...adapter.files]).toEqual([[PATH, 'new']]);
    expect(waits).toHaveLength(2);
  });

  it.each([
    ['rename', PATH],
    ['rename', `${PATH}.pending`],
    ['write', `${PATH}.pending`],
  ] as const)('retries a locked %s of %s', async (operation, path) => {
    const { adapter, storage } = setup();
    lock(adapter, operation, path, 1);

    await storage.writeAtomic(PATH, 'new');

    expect([...adapter.files]).toEqual([[PATH, 'new']]);
  });

  it('reports a published write as done when its backup stays locked', async () => {
    const { adapter, storage } = setup();
    lock(adapter, 'delete', BACKUP, Number.POSITIVE_INFINITY);

    await expect(storage.compareAndSwap(PATH, 'old', 'new')).resolves.toBe(true);

    expect(adapter.files.get(PATH)).toBe('new');
    expect(adapter.files.get(BACKUP)).toBe('old');
    await expect(storage.read(PATH)).resolves.toBe('new');
    await expect(storage.list('.grimoire/control')).resolves.toEqual([PATH]);
  });

  it('keeps a record whose backup cannot be removed with it', async () => {
    const { adapter, storage } = setup();
    adapter.files.set(BACKUP, 'older');
    lock(adapter, 'delete', BACKUP, Number.POSITIVE_INFINITY);

    await expect(storage.remove(PATH)).rejects.toThrow('EBUSY');

    // Removing the record first would let recovery bring the older value back.
    expect(adapter.files.get(PATH)).toBe('old');
  });

  it('gives up on a rename that never succeeds, leaving the old value', async () => {
    const { adapter, storage, waits } = setup();
    lock(adapter, 'rename', PATH, Number.POSITIVE_INFINITY);

    await expect(storage.writeAtomic(PATH, 'new')).rejects.toThrow('EBUSY');

    expect(adapter.files.get(PATH)).toBe('old');
    expect(waits.reduce((sum, value) => sum + value, 0)).toBeLessThanOrEqual(3000);
  });

  it('does not retry a failure that is not a lock', async () => {
    const { adapter, storage, waits } = setup();
    lock(adapter, 'delete', BACKUP, 1, 'ENOSPC');

    await expect(storage.writeAtomic(PATH, 'new')).rejects.toThrow('ENOSPC');

    expect(waits).toEqual([]);
  });
});

describe('VaultDurableStorage listing', () => {
  const PREFIX = '.grimoire/control/execution-runs';

  it('touches no record whose listing shows no interrupted write', async () => {
    const adapter = createDurableInMemoryVaultAdapter({
      [`${PREFIX}/a.json`]: 'a',
      [`${PREFIX}/b.json`]: 'b',
    });
    const exists = jest.spyOn(adapter, 'exists');
    const remove = jest.spyOn(adapter, 'delete');

    await expect(new VaultDurableStorage(adapter).list(PREFIX))
      .resolves.toEqual([`${PREFIX}/a.json`, `${PREFIX}/b.json`]);
    expect(exists).not.toHaveBeenCalled();
    expect(remove).not.toHaveBeenCalled();
  });

  it('still recovers the records the listing shows as torn', async () => {
    const adapter = createDurableInMemoryVaultAdapter({
      [`${PREFIX}/clean.json`]: 'clean',
      [`${PREFIX}/left.json`]: 'new',
      [`${PREFIX}/left.json.backup`]: 'old',
      [`${PREFIX}/torn.json.backup`]: 'old',
      [`${PREFIX}/unpublished.json.pending`]: 'new',
    });

    await expect(new VaultDurableStorage(adapter).list(PREFIX)).resolves.toEqual(
      ['clean', 'left', 'torn', 'unpublished'].map(name => `${PREFIX}/${name}.json`),
    );
    expect([...adapter.files.keys()].sort()).toEqual(
      ['clean', 'left', 'torn', 'unpublished'].map(name => `${PREFIX}/${name}.json`),
    );
  });
});
