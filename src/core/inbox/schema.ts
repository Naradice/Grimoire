import { decodeGrimoireFileItem } from '@naradice/inbox';

import type { RecordSchema } from '../persistence/VersionedRecord';
import { fromCommonRecord } from './commonRecord';
import { INBOX_SCHEMA_VERSION, type InboxItem } from './types';

/**
 * Reads a payload into an item, or throws. A record that does not decode is
 * listed as unreadable and left where it is (§3.6), never repaired by guess.
 *
 * The envelope stays `VersionedRepository`'s; only the payload is read by the
 * shared reader (`@naradice/inbox` `decodeGrimoireFileItem`), which never
 * throws and refuses what does not fit.
 */
export function decodeInboxItem(payload: unknown): InboxItem {
  const decoded = decodeGrimoireFileItem(payload);
  if (!decoded.ok) throw new Error(decoded.message);
  return fromCommonRecord(decoded.value);
}

export const INBOX_RECORD_SCHEMA: RecordSchema<InboxItem> = {
  currentVersion: INBOX_SCHEMA_VERSION,
  decode: decodeInboxItem,
};
