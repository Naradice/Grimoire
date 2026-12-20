/**
 * Tells Grimoire Core which conversations are gone, so that it delivers no queued wake to them.
 * The news is kept in the vault until Core has taken it: a delete made while Core is away must
 * not be lost.
 */
export const RETIRED_THREADS_PATH = '.grimoire/core-retired-threads.json';

export interface RetiredThreadFiles {
  exists(path: string): Promise<boolean>;
  read(path: string): Promise<string>;
  write(path: string, content: string): Promise<void>;
  delete(path: string): Promise<void>;
}

export interface RetiredThreadHost {
  files(): RetiredThreadFiles;
  /** Rejects while Core cannot be reached. */
  tellCore(threadId: string): Promise<void>;
}

export class RetiredCoreThreads {
  /** Null until the file has been read. */
  private pending: string[] | null = null;
  private queue: Promise<void> = Promise.resolve();

  constructor(private readonly host: RetiredThreadHost) {}

  retire(threadId: string): Promise<void> {
    return this.enqueue(async () => {
      const pending = await this.load();
      if (!pending.includes(threadId)) await this.save([...pending, threadId]);
      await this.send();
    });
  }

  /** Sends what Core has not taken yet. Never rejects. */
  flush(): Promise<void> {
    return this.enqueue(() => this.send());
  }

  private enqueue(work: () => Promise<void>): Promise<void> {
    this.queue = this.queue.then(work).catch(() => {
      // Core is away or older, or the file could not be written: the next flush tries again.
    });
    return this.queue;
  }

  private async send(): Promise<void> {
    for (const threadId of await this.load()) {
      await this.host.tellCore(threadId);
      await this.save((this.pending ?? []).filter(id => id !== threadId));
    }
  }

  private async load(): Promise<string[]> {
    if (this.pending) return this.pending;
    const files = this.host.files();
    let stored: unknown = [];
    if (await files.exists(RETIRED_THREADS_PATH)) {
      try {
        stored = JSON.parse(await files.read(RETIRED_THREADS_PATH));
      } catch {
        // A damaged list is dropped rather than blocking every later delete.
      }
    }
    this.pending = Array.isArray(stored) ? stored.filter((id): id is string => typeof id === 'string') : [];
    return this.pending;
  }

  private async save(pending: string[]): Promise<void> {
    this.pending = pending;
    const files = this.host.files();
    if (pending.length > 0) await files.write(RETIRED_THREADS_PATH, JSON.stringify(pending));
    else if (await files.exists(RETIRED_THREADS_PATH)) await files.delete(RETIRED_THREADS_PATH);
  }
}
