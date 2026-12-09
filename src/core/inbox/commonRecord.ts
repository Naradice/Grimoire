import {
  fromGrimoireFileItem,
  type GrimoireFileItemInput,
  type InboxRecord,
  msToIso,
  toGrimoireFileItem,
} from '@naradice/inbox';

import type { InboxItem } from './types';

/**
 * The edge between Grimoire's items and the shared inbox rules
 * (`@naradice/inbox`). Grimoire keeps its file shape (`.grimoire/inbox/*.json`)
 * in memory and on disk; the rules run on the common shape, and every result
 * is written back in the file shape.
 *
 * Only items that came through `decodeInboxItem` (`decodeGrimoireFileItem`)
 * or out of `fromCommonRecord` reach here, so they always fit the file schema.
 */

/** An item as the common rules read it. */
export function toCommonRecord(item: InboxItem): InboxRecord {
  return fromGrimoireFileItem(item as GrimoireFileItemInput);
}

/** A common record as Grimoire writes it. */
export function fromCommonRecord(record: InboxRecord): InboxItem {
  return toGrimoireFileItem(record);
}

/** Grimoire's epoch milliseconds as the rules' ISO time. */
export function isoTime(ms: number): string {
  return msToIso(ms);
}
