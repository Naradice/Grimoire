import type { FinishedRunIndex } from '@/core/execution/ExecutionLifecycleRegistry';
import type { DurableStorage } from '@/core/persistence/DurableStorage';

export const FINISHED_RUN_INDEX_PATH = '.grimoire/cache/finished-runs.json';

/**
 * Which stored runs had already ended, so that startup need not read them again.
 * A cache: missing or damaged, it is rebuilt from the records.
 */
export class FinishedRunIndexFile implements FinishedRunIndex {
  constructor(private readonly storage: DurableStorage) {}

  async load(): Promise<ReadonlyMap<string, string>> {
    try {
      const raw = JSON.parse(await this.storage.read(FINISHED_RUN_INDEX_PATH) ?? 'null') as
        { version?: unknown; runs?: unknown } | null;
      if (raw?.version !== 1 || !raw.runs || typeof raw.runs !== 'object') return new Map();
      return new Map(Object.entries(raw.runs)
        .filter((entry): entry is [string, string] => typeof entry[1] === 'string'));
    } catch {
      return new Map();
    }
  }

  async save(runs: ReadonlyMap<string, string>): Promise<void> {
    try {
      await this.storage.writeAtomic(
        FINISHED_RUN_INDEX_PATH,
        JSON.stringify({ version: 1, runs: Object.fromEntries(runs) }),
      );
    } catch {
      // The next start reads the records instead.
    }
  }
}
