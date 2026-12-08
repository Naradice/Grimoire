import { ItemView, type WorkspaceLeaf } from 'obsidian';

import { VIEW_TYPE_GRIMOIRE_THREADS } from '../../core/types';
import { t } from '../../i18n/i18n';
import type GrimoirePlugin from '../../main';
import { revealWorkspaceLeaf } from '../../utils/obsidianCompat';
import { ThreadsPanel } from './ui/ThreadsPanel';

/**
 * Every open chat of every project, on a view of its own.
 *
 * The chat view's panels are all about the thread open in it; this one is about
 * the whole window, so it is a separate view that can sit in a sidebar while the
 * chats are elsewhere.
 */
export class ThreadsView extends ItemView {
  private panel: ThreadsPanel | null = null;

  constructor(leaf: WorkspaceLeaf, private readonly plugin: GrimoirePlugin) {
    super(leaf);
  }

  getViewType(): string {
    return VIEW_TYPE_GRIMOIRE_THREADS;
  }

  getDisplayText(): string {
    return t('chat.ui.threads.heading');
  }

  getIcon(): string {
    return 'git-branch';
  }

  onOpen(): Promise<void> {
    const root = this.contentEl;
    root.empty();
    root.addClass('grimoire-threads-view');
    const heading = root.createDiv({ cls: 'grimoire-panel-section-heading' });
    heading.createSpan({ text: t('chat.ui.threads.heading') });
    const countEl = heading.createSpan({ cls: 'grimoire-panel-section-count' });
    const listEl = root.createDiv({ cls: 'grimoire-child-agent-stack' });
    this.panel = new ThreadsPanel({
      listEl,
      countEl,
      getItems: () => this.plugin.getAllViews()
        .flatMap(view => view.getTabManager()?.getThreadItems() ?? []),
      onOpen: tabId => void this.openThread(tabId),
      onClose: tabId => void this.closeThread(tabId),
      getCurrentProjectId: () => this.plugin.getView()?.getTabManager()?.getShownScope(),
    });
    this.panel.update();
    return Promise.resolve();
  }

  onClose(): Promise<void> {
    this.panel = null;
    return Promise.resolve();
  }

  refresh(): void {
    this.panel?.update();
  }

  private async closeThread(tabId: string): Promise<void> {
    for (const view of this.plugin.getAllViews()) {
      const manager = view.getTabManager();
      if (manager?.getAllTabs().some(tab => tab.id === tabId)) {
        await manager.closeTab(tabId);
        return;
      }
    }
  }

  /**
   * Shows the chat view that has the tab, then the tab. `activateView()`
   * reveals the first chat view, which with two of them (one per sidebar) need
   * not be the one holding it (T-069); it is only the fallback when no view
   * has the tab any more.
   */
  private async openThread(tabId: string): Promise<void> {
    const owner = this.plugin.getAllViews()
      .find(view => view.getTabManager()?.getAllTabs().some(tab => tab.id === tabId) ?? false);
    if (!owner) {
      await this.plugin.activateView();
      return;
    }
    await revealWorkspaceLeaf(this.plugin.app.workspace, owner.leaf);
    await owner.getTabManager()?.switchToTab(tabId);
  }
}

export function isThreadsView(view: unknown): view is ThreadsView {
  return view instanceof ThreadsView;
}
