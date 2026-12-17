import type { FinishedRecords, FinishedRunIndex } from '@/core/execution/ExecutionLifecycleRegistry';
import type { DurableStorage } from '@/core/persistence/DurableStorage';

export const FINISHED_RUN_INDEX_PATH = '.grimoire/cache/finished-runs.json';

/**
 * Which stored runs ended and which sessions were disposed, so that startup need
 * not read those records again.
 * A cache: missing or damaged, it is rebuilt from the records.
 */
export class FinishedRunIndexFile implements FinishedRunIndex {
  constructor(private readonly storage: DurableStorage) {}

  async load(): Promise<FinishedRecords> {
    try {
      const raw = JSON.parse(await this.storage.read(FINISHED_RUN_INDEX_PATH) ?? 'null') as
        { version?: unknown; runs?: unknown; sessions?: unknown } | null;
      if (raw?.version !== 1) return empty();
      const runs = raw.runs && typeof raw.runs === 'object'
        ? Object.entries(raw.runs).filter((entry): entry is [string, string] => typeof entry[1] === 'string')
        : [];
      const sessions = Array.isArray(raw.sessions)
        ? raw.sessions.filter((id): id is string => typeof id === 'string')
        : [];
      return { runs: new Map(runs), sessions: new Set(sessions) };
    } catch {
      return empty();
    }
  }

  async save(records: FinishedRecords): Promise<void> {
    try {
      await this.storage.writeAtomic(
        FINISHED_RUN_INDEX_PATH,
        JSON.stringify({
          version: 1,
          runs: Object.fromEntries(records.runs),
          sessions: [...records.sessions],
        }),
      );
    } catch {
      // The next start reads the records instead.
    }
  }
}

function empty(): FinishedRecords {
  return { runs: new Map(), sessions: new Set() };
}
