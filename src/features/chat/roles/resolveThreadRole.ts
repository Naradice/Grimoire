import type { App } from 'obsidian';

import {
  buildThreadRoleContext,
  type ThreadRole,
  type ThreadRoleTurnContext,
} from '../../../core/context/threadRole';
import { t } from '../../../i18n/i18n';
import { formatLocalDateTime } from '../../../utils/date';

/** A role that cannot be read stops the turn: without it, it is a different thread. */
export class ThreadRoleUnavailableError extends Error {}

export async function resolveThreadRole(
  app: App,
  role: ThreadRole,
  hasAnswer: boolean,
): Promise<ThreadRoleTurnContext> {
  let note: string | null = null;
  if (role.notePath) {
    const file = app.vault.getFileByPath(role.notePath);
    if (!file) {
      throw new ThreadRoleUnavailableError(t('chat.ui.roles.noteMissing', { note: role.notePath }));
    }
    note = await app.vault.cachedRead(file);
  }
  return { ...buildThreadRoleContext(role, note, hasAnswer), now: formatLocalDateTime(new Date()) };
}
