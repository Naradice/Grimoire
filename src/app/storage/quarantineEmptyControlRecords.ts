import { GRIMOIRE_STORAGE_PATH } from '../../core/bootstrap/StoragePaths';
import { GRIMOIRE_CONTROL_PATH } from '../../core/execution/ExecutionControlPaths';
import { INBOX_PATH } from '../../core/inbox/InboxStore';

/** Beside the control store, not inside it: nothing here is ever read back. */
export const CONTROL_QUARANTINE_PATH = `${GRIMOIRE_STORAGE_PATH}/control-quarantine`;

/** Beside the inbox, for the same reason. */
export const INBOX_QUARANTINE_PATH = `${GRIMOIRE_STORAGE_PATH}/inbox-quarantine`;

export interface EmptyControlRecordAdapter {
  exists(path: string): Promise<boolean>;
  rename(oldPath: string, newPath: string): Promise<void>;
  ensureFolder(path: string): Promise<void>;
  listFilesRecursive(path: string): Promise<string[]>;
  stat(path: string): Promise<{ size: number } | null>;
}

/**
 * Sets aside control records that hold no bytes at all.
 *
 * No writer here produces one, so an empty file is a write that never landed.
 * Left in place it reads as corrupt, and D5 then opens the whole store
 * read-only: one lost write stops every provider on every later start. It holds
 * nothing to guess at or to lose, which is why it alone is moved; a record with
 * any content stays where D5 wants it.
 *
 * Has to run before the stores are first read. `VaultDurableStorage` drops the
 * `.backup` and `.pending` beside a record that exists, and once the empty file
 * is gone it restores from them instead.
 */
export async function quarantineEmptyControlRecords(
  adapter: EmptyControlRecordAdapter,
  now: () => number = Date.now,
): Promise<string[]> {
  return quarantineEmptyRecords(adapter, GRIMOIRE_CONTROL_PATH, CONTROL_QUARANTINE_PATH, now);
}

/**
 * The same, for the human inbox (`docs/inbox-design.md` §3.4): an empty item
 * file is a write that never landed, and would otherwise be listed as an
 * unreadable record on every start.
 */
export async function quarantineEmptyInboxRecords(
  adapter: EmptyControlRecordAdapter,
  now: () => number = Date.now,
): Promise<string[]> {
  return quarantineEmptyRecords(adapter, INBOX_PATH, INBOX_QUARANTINE_PATH, now);
}

async function quarantineEmptyRecords(
  adapter: EmptyControlRecordAdapter,
  root: string,
  quarantine: string,
  now: () => number,
): Promise<string[]> {
  const moved: string[] = [];
  for (const path of await adapter.listFilesRecursive(root)) {
    if ((await adapter.stat(path))?.size !== 0) continue;

    await adapter.ensureFolder(quarantine);
    const name = path.slice(root.length + 1).replace(/\//g, '_');
    const target = `${quarantine}/${name}`;
    await adapter.rename(path, await adapter.exists(target) ? `${target}.${now()}` : target);
    moved.push(path);
  }
  return moved;
}
