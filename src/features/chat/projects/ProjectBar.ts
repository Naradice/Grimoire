import { setIcon } from 'obsidian';

import { t } from '../../../i18n/i18n';
import type { ProjectBarItem } from '../tabs/types';

export interface ProjectBarCallbacks {
  onSelect: (projectId: string | null) => void;
  onAdd: (anchor: HTMLElement) => void;
  /** The actions of one project: from its tab's menu, or from the button. */
  onActions: (projectId: string, anchor: HTMLElement) => void;
}

/**
 * The scope strip above the conversation tabs: the whole vault, then one tab per
 * project. A narrow pane swaps the tabs for a menu — both are drawn and the
 * stylesheet shows one, because the pane is what gets resized.
 *
 * Like a conversation tab, a project says it is busy or waiting with a dot and
 * in its name, never with a colour alone.
 */
export class ProjectBar {
  private containerEl: HTMLElement;
  private callbacks: ProjectBarCallbacks;
  private drawn = '';

  constructor(containerEl: HTMLElement, callbacks: ProjectBarCallbacks) {
    this.containerEl = containerEl;
    this.callbacks = callbacks;
  }

  update(items: ProjectBarItem[]): void {
    // Streaming reports far more often than anything here changes, and a redraw
    // would take the focus, or an open menu, away from whoever is using it.
    const signature = JSON.stringify(items);
    if (signature === this.drawn) return;
    this.drawn = signature;
    this.containerEl.empty();

    const rowEl = this.containerEl.createDiv({ cls: 'grimoire-project-row' });
    this.renderTabs(rowEl, items);
    this.renderMenu(rowEl, items);
    this.renderControls(rowEl, items.find(item => item.isActive)?.id ?? null);
  }

  destroy(): void {
    this.containerEl.empty();
    this.drawn = '';
  }

  private renderTabs(parentEl: HTMLElement, items: ProjectBarItem[]): void {
    const listEl = parentEl.createEl('nav', {
      cls: 'grimoire-project-tabs',
      attr: { 'aria-label': t('chat.ui.projects.label') },
    });
    for (const item of items) {
      const state = item.needsAttention ? 'attention' : item.isStreaming ? 'streaming' : 'idle';
      const tabEl = listEl.createEl('button', {
        cls: `grimoire-project-tab grimoire-project-tab--${state}`,
        attr: { type: 'button', 'aria-label': this.describe(item) },
      });
      if (item.folder) tabEl.setAttribute('title', item.folder);
      tabEl.createSpan({ cls: 'grimoire-project-dot' });
      tabEl.createSpan({ cls: 'grimoire-project-name', text: item.label });
      if (item.isActive) {
        tabEl.addClass('grimoire-project-tab--active');
        tabEl.setAttribute('aria-current', 'true');
      }
      tabEl.addEventListener('click', () => this.callbacks.onSelect(item.id));
      const projectId = item.id;
      if (projectId) {
        tabEl.addEventListener('contextmenu', (event: MouseEvent) => {
          event.preventDefault();
          this.callbacks.onActions(projectId, tabEl);
        });
      }
      if (item.isActive) tabEl.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
    }
  }

  private renderMenu(parentEl: HTMLElement, items: ProjectBarItem[]): void {
    const selectEl = parentEl.createEl('select', {
      cls: 'dropdown grimoire-project-menu',
      attr: { 'aria-label': t('chat.ui.projects.label') },
    });
    for (const item of items) {
      selectEl.createEl('option', { text: this.describe(item), value: item.id ?? '' });
    }
    selectEl.value = items.find(item => item.isActive)?.id ?? '';
    selectEl.addEventListener('change', () => this.callbacks.onSelect(selectEl.value || null));
  }

  private renderControls(parentEl: HTMLElement, activeId: string | null): void {
    const addEl = this.createButton(parentEl, 'folder-plus', t('chat.ui.projects.add'));
    addEl.addEventListener('click', (event: MouseEvent) => {
      event.stopPropagation();
      this.callbacks.onAdd(addEl);
    });
    if (!activeId) return;
    const actionsEl = this.createButton(parentEl, 'more-horizontal', t('chat.ui.projects.actions'));
    actionsEl.setAttribute('aria-haspopup', 'menu');
    actionsEl.addEventListener('click', (event: MouseEvent) => {
      event.stopPropagation();
      this.callbacks.onActions(activeId, actionsEl);
    });
  }

  private createButton(parentEl: HTMLElement, icon: string, label: string): HTMLElement {
    const buttonEl = parentEl.createEl('button', {
      cls: 'grimoire-header-btn grimoire-project-control',
      attr: { type: 'button', 'aria-label': label },
    });
    setIcon(buttonEl, icon);
    return buttonEl;
  }

  private describe(item: ProjectBarItem): string {
    if (item.needsAttention) return t('chat.ui.projects.attention', { name: item.label });
    if (item.isStreaming) return t('chat.ui.projects.streaming', { name: item.label });
    return item.label;
  }
}
