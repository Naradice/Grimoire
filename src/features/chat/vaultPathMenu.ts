import { type App, type EventRef, type Menu, type TAbstractFile, TFile, TFolder } from 'obsidian';

import { isPathInExcludedFolder, normalizeExcludedFolders } from '../../core/context/exclusions';
import { t } from '../../i18n/i18n';
import type { TabData } from './tabs/types';

export interface VaultPathMenuHost {
  app: App;
  registerEvent: (ref: EventRef) => void;
  excludedFolders: () => string[];
  /** Brings the chat forward and answers its active tab. */
  openChatTab: () => Promise<TabData | null>;
}

export function insertVaultMentions(
  value: string,
  selectionStart: number,
  selectionEnd: number,
  mentions: readonly string[],
): { value: string; cursor: number } {
  const before = value.slice(0, selectionStart);
  const after = value.slice(selectionEnd);
  const lead = before && !/\s$/.test(before) ? ' ' : '';
  const spaceFollows = /^\s/.test(after);
  const inserted = `${lead}${mentions.join(' ')}${spaceFollows ? '' : ' '}`;

  return {
    value: `${before}${inserted}${after}`,
    cursor: before.length + inserted.length + (spaceFollows ? 1 : 0),
  };
}

/**
 * Offers "add to chat" on files and folders in Obsidian's menus.
 *
 * It writes what typing `@` would: the path, not the contents. A folder stays a
 * folder here, where dropping one on the composer lists every file inside it.
 */
export function registerVaultPathMenu(host: VaultPathMenuHost): void {
  const offer = (menu: Menu, targets: readonly TAbstractFile[]): void => {
    const excluded = normalizeExcludedFolders(host.excludedFolders());
    const entries = targets.filter(entry =>
      (entry instanceof TFile || entry instanceof TFolder)
      && entry.path !== '' && entry.path !== '/'
      && !isPathInExcludedFolder(entry.path, excluded));
    if (entries.length === 0) return;

    menu.addItem(item => item
      .setTitle(t('plugin.addPathToChat'))
      .setIcon('at-sign')
      .onClick(() => { void addToComposer(host, entries); }));
  };

  host.registerEvent(host.app.workspace.on('file-menu', (menu, file) => offer(menu, [file])));
  host.registerEvent(host.app.workspace.on('files-menu', offer));
}

async function addToComposer(host: VaultPathMenuHost, entries: readonly TAbstractFile[]): Promise<void> {
  const tab = await host.openChatTab();
  if (!tab) return;

  const files = tab.ui.fileContextManager;
  const mentions = entries.map((entry) => {
    if (entry instanceof TFolder) return `@${entry.path}/`;
    files?.attachFile(entry.path);
    return `@${entry.path}`;
  });

  const input = tab.dom.inputEl;
  const next = insertVaultMentions(input.value, input.selectionStart, input.selectionEnd, mentions);
  input.value = next.value;
  input.selectionStart = input.selectionEnd = next.cursor;
  input.focus();
  // The composer resizes and updates its indicators from this event.
  input.dispatchEvent(new Event('input'));
  files?.hideMentionDropdown();
}
