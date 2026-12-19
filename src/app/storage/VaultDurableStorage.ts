import type { DurableStorage } from '../../core/persistence/DurableStorage';
import { delayThroughWindow } from '../execution/hostTimers';

/**
 * How long to wait before each new attempt at a file another process holds.
 * A sync client or a scanner opens a file the moment it changes and lets go
 * within a second or so.
 */
const LOCK_RETRY_DELAYS_MS = [25, 50, 100, 200, 400, 800];

const LOCK_ERROR_CODES = new Set(['EBUSY', 'EPERM', 'EACCES']);

/**
 * Kept on the vault object, not in the module: a plugin reload evaluates the
 * module again while the unloading instance is still writing, and a second set
 * of queues would let the new one "recover" a record halfway through its write.
 */
const QUEUES = Symbol.for('grimoire.durableStorage.queues');
type QueueHolder = { [QUEUES]?: Map<string, Promise<void>> };

export interface AtomicTextFileAdapter {
  /** Stable identity shared by every adapter instance for the same live vault. */
  readonly coordinationKey: object;
  exists(path: string): Promise<boolean>;
  read(path: string): Promise<string>;
  write(path: string, content: string): Promise<void>;
  rename(oldPath: string, newPath: string): Promise<void>;
  delete(path: string): Promise<void>;
  listFilesRecursive(path: string): Promise<string[]>;
}

/**
 * Recoverable same-directory replacement for vault adapters without a native
 * replace operation. Recovery always publishes either the old complete value
 * or the new complete value, never a partially written record.
 */
export class VaultDurableStorage implements DurableStorage {
  private readonly queues: Map<string, Promise<void>>;
  private readonly wait: (milliseconds: number) => Promise<void>;

  constructor(
    private readonly adapter: AtomicTextFileAdapter,
    options: { readonly wait?: (milliseconds: number) => Promise<void> } = {},
  ) {
    this.wait = options.wait ?? delayThroughWindow;
    const holder = adapter.coordinationKey as QueueHolder;
    this.queues = holder[QUEUES] ??= new Map<string, Promise<void>>();
  }

  read(path: string): Promise<string | null> {
    return this.enqueue(path, async () => {
      await this.recover(path);
      return await this.adapter.exists(path) ? this.adapter.read(path) : null;
    });
  }

  writeAtomic(path: string, content: string): Promise<void> {
    return this.enqueue(path, async () => {
      await this.recover(path);
      await this.writeAtomicUnlocked(path, content);
    });
  }

  compareAndSwap(
    path: string,
    expectedContent: string | null,
    nextContent: string | null,
  ): Promise<boolean> {
    return this.enqueue(path, async () => {
      await this.recover(path);
      const current = await this.adapter.exists(path)
        ? await this.adapter.read(path)
        : null;
      if (current !== expectedContent) {
        return false;
      }
      if (nextContent === null) {
        await this.removeUnlocked(path);
      } else {
        await this.writeAtomicUnlocked(path, nextContent);
      }
      return true;
    });
  }

  remove(path: string): Promise<void> {
    return this.enqueue(path, async () => {
      await this.removeUnlocked(path);
    });
  }

  /**
   * The records under a prefix, recovering any interrupted write first.
   *
   * Recovery is why this cannot be a bare directory listing: a write torn
   * between the temporary file and the rename leaves the destination missing
   * and the value in a sibling, so a listing that only looked would report a
   * record as gone. What it does not need is the *content* — this used to read
   * every file in full just to decide it existed, which on a heavy vault is the
   * whole control store read on every startup.
   *
   * Only a record with a sibling can be torn, and the listing already shows the
   * siblings, so the rest are not asked about again one file at a time.
   */
  async list(prefix: string): Promise<string[]> {
    const files = await this.adapter.listFilesRecursive(prefix);
    const listed = new Set(files);
    const basePaths = new Set(files.map(path => (
      path.endsWith('.pending')
        ? path.slice(0, -'.pending'.length)
        : path.endsWith('.backup')
          ? path.slice(0, -'.backup'.length)
          : path
    )));
    const recovered: string[] = [];
    for (const path of [...basePaths].sort()) {
      // A queued operation can be changing the file this listing saw.
      if (listed.has(path)
        && !listed.has(getPendingPath(path))
        && !listed.has(getBackupPath(path))
        && !this.queues.has(path)) {
        recovered.push(path);
        continue;
      }
      const present = await this.enqueue(path, async () => {
        await this.recover(path);
        return this.adapter.exists(path);
      });
      if (present) {
        recovered.push(path);
      }
    }
    return recovered;
  }

  private async recover(path: string): Promise<void> {
    const pendingPath = getPendingPath(path);
    const backupPath = getBackupPath(path);
    if (await this.adapter.exists(path)) {
      await this.discardLeftover(pendingPath);
      await this.discardLeftover(backupPath);
      return;
    }
    if (await this.adapter.exists(backupPath)) {
      await this.rename(backupPath, path);
      await this.discardLeftover(pendingPath);
      return;
    }
    if (await this.adapter.exists(pendingPath)) {
      await this.rename(pendingPath, path);
    }
  }

  private async writeAtomicUnlocked(path: string, content: string): Promise<void> {
    const pendingPath = getPendingPath(path);
    const backupPath = getBackupPath(path);
    await this.retryWhileLocked(() => this.adapter.write(pendingPath, content));
    if (await this.adapter.exists(path)) {
      await this.rename(path, backupPath);
    }
    await this.rename(pendingPath, path);
    await this.discardLeftover(backupPath);
  }

  private async removeUnlocked(path: string): Promise<void> {
    // The record goes last: a sibling that outlived it would be recovered as it.
    await this.delete(getPendingPath(path));
    await this.delete(getBackupPath(path));
    await this.delete(path);
  }

  /**
   * Removes a sibling the record no longer needs. One still held is left for
   * the next recovery: the value is already where it belongs, so failing here
   * would report as lost something that was saved.
   */
  private async discardLeftover(path: string): Promise<void> {
    try {
      await this.delete(path);
    } catch (error) {
      if (!isLockError(error)) {
        throw error;
      }
    }
  }

  private delete(path: string): Promise<void> {
    return this.retryWhileLocked(() => this.adapter.delete(path));
  }

  private rename(oldPath: string, newPath: string): Promise<void> {
    return this.retryWhileLocked(() => this.adapter.rename(oldPath, newPath));
  }

  private async retryWhileLocked(operation: () => Promise<void>): Promise<void> {
    for (const delay of LOCK_RETRY_DELAYS_MS) {
      try {
        return await operation();
      } catch (error) {
        if (!isLockError(error)) {
          throw error;
        }
        await this.wait(delay);
      }
    }
    return operation();
  }

  private enqueue<TResult>(path: string, task: () => Promise<TResult>): Promise<TResult> {
    const previous = this.queues.get(path) ?? Promise.resolve();
    const operation = previous.catch(() => undefined).then(task);
    const tail = operation.then(() => undefined, () => undefined);
    this.queues.set(path, tail);
    return operation.finally(() => {
      if (this.queues.get(path) === tail) {
        this.queues.delete(path);
      }
    });
  }
}

function isLockError(error: unknown): boolean {
  const code = (error as { code?: unknown } | null)?.code;
  return typeof code === 'string' && LOCK_ERROR_CODES.has(code);
}

function getPendingPath(path: string): string {
  return `${path}.pending`;
}

function getBackupPath(path: string): string {
  return `${path}.backup`;
}
