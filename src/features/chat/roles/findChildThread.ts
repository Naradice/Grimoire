import type GrimoirePlugin from '../../../main';
import type { TabData } from '../tabs/types';

/** The open tab of a thread this one started, found as `close_thread` and `send_to_thread` name it. */

export interface OpenTab<M> {
  readonly tab: TabData;
  readonly manager: M;
}

export type ChildLookup<M> =
  | ({ readonly ok: true } & OpenTab<M>)
  | { readonly ok: false; readonly reason: 'not-found' | 'not-yours' | 'ambiguous'; readonly message: string };

export function conversationOf(tab: TabData): string | null {
  return tab.state.currentConversationId ?? tab.conversationId;
}

/** By id first, then by tab title; only children of `parentConversationId` count. */
export function findChildThread<M extends { getAllTabs(): TabData[] }>(
  plugin: GrimoirePlugin,
  parentConversationId: string,
  wanted: string,
  titleOf: (tab: TabData) => string,
  /** How the refusal names what only children allow, for example "closed from here". */
  allowedOnly: string,
): ChildLookup<M> {
  const open: OpenTab<M>[] = [];
  for (const view of plugin.getAllViews()) {
    const manager = view.getTabManager() as unknown as M | null;
    if (!manager) continue;
    for (const tab of manager.getAllTabs()) open.push({ tab, manager });
  }

  const byId = open.filter(({ tab }) => conversationOf(tab) === wanted || tab.id === wanted);
  const lowered = wanted.toLowerCase();
  const matches = byId.length > 0
    ? byId
    : open.filter(({ tab }) => titleOf(tab).trim().toLowerCase() === lowered);
  const children = matches.filter(({ tab }) => tab.role?.parent?.conversationId === parentConversationId);

  if (children.length === 0) {
    return matches.length > 0
      ? { ok: false, reason: 'not-yours', message: `"${wanted}" is not a thread this one started; only those can be ${allowedOnly}.` }
      : { ok: false, reason: 'not-found', message: `No open thread matches "${wanted}". It may be closed already.` };
  }
  if (children.length > 1) {
    const ids = children.map(({ tab }) => conversationOf(tab) ?? tab.id).join(', ');
    return { ok: false, reason: 'ambiguous', message: `Several threads are titled "${wanted}". Name one by id: ${ids}.` };
  }
  return { ok: true, ...children[0] };
}
