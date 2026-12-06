import { t } from '../../../i18n/i18n';
import type { TranslationKey } from '../../../i18n/types';

export type ThreadState = 'attention' | 'unread' | 'working' | 'idle';

/** One chat tab, as the list of threads draws it. */
export interface ThreadListItem {
  readonly id: string;
  readonly title: string;
  readonly state: ThreadState;
  /** The project it is filed under, or the vault's own name. */
  readonly projectLabel?: string;
  /** The name of the role it was given, when it has one. */
  readonly roleName?: string;
  /** The title of the thread that started it, when one did and is still open. */
  readonly parentTitle?: string;
  readonly isActive: boolean;
}

export interface ThreadsPanelDeps {
  readonly listEl: HTMLElement;
  readonly countEl: HTMLElement;
  readonly getItems: () => readonly ThreadListItem[];
  readonly onOpen: (tabId: string) => void;
}

const STATE_ORDER: Record<ThreadState, number> = { attention: 0, unread: 1, working: 2, idle: 3 };

const STATE_LABELS: Record<ThreadState, TranslationKey> = {
  attention: 'chat.ui.threads.attention',
  unread: 'chat.ui.threads.unread',
  working: 'chat.ui.threads.working',
  idle: 'chat.ui.threads.idle',
};

/** What a thread is asking of the reader, ahead of the ones that need nothing. */
export function sortThreads(items: readonly ThreadListItem[]): ThreadListItem[] {
  return items
    .map((item, index) => ({ item, index }))
    .sort((a, b) => STATE_ORDER[a.item.state] - STATE_ORDER[b.item.state] || a.index - b.index)
    .map(({ item }) => item);
}

/**
 * The threads that are working, waiting on the reader, or finished while the
 * reader was elsewhere. The rest are one button away, so a window of a dozen
 * quiet chats does not bury the three that matter.
 */
export class ThreadsPanel {
  private showAll = false;

  constructor(private readonly deps: ThreadsPanelDeps) {}

  update(): void {
    const { listEl, countEl } = this.deps;
    const items = sortThreads(this.deps.getItems());
    const active = items.filter(item => item.state !== 'idle');
    countEl.setText(t('chat.ui.threads.count', { active: active.length, total: items.length }));

    listEl.empty();
    const shown = this.showAll ? items : active;
    if (shown.length === 0) {
      listEl.createDiv({ cls: 'grimoire-child-agent-note', text: t('chat.ui.threads.empty') });
    }
    for (const item of shown) this.renderRow(item);

    const quiet = items.length - active.length;
    if (quiet > 0 || this.showAll) {
      const toggle = listEl.createEl('button', {
        cls: 'grimoire-child-agent-older',
        text: this.showAll
          ? t('chat.ui.threads.showActive')
          : t('chat.ui.threads.showAll', { count: items.length }),
        attr: { type: 'button', 'aria-pressed': String(this.showAll) },
      });
      toggle.addEventListener('click', () => {
        this.showAll = !this.showAll;
        this.update();
      });
    }
  }

  private renderRow(item: ThreadListItem): void {
    const row = this.deps.listEl.createDiv({
      cls: 'grimoire-child-agent grimoire-thread-row',
      attr: { 'data-state': item.state },
    });
    row.toggleClass('is-current', item.isActive);
    const header = row.createEl('button', {
      cls: 'grimoire-child-agent-header',
      attr: {
        type: 'button',
        'aria-label': t('chat.ui.threads.open', { title: item.title }),
        ...(item.isActive ? { 'aria-current': 'true' } : {}),
      },
    });
    header.createSpan({ cls: 'grimoire-child-agent-dot' });
    header.createSpan({ cls: 'grimoire-child-agent-title', text: item.title });
    header.addEventListener('click', () => this.deps.onOpen(item.id));

    const meta = [
      t(STATE_LABELS[item.state]),
      ...(item.projectLabel ? [item.projectLabel] : []),
      ...(item.roleName ? [item.roleName] : []),
      ...(item.parentTitle ? [t('chat.ui.threads.startedBy', { title: item.parentTitle })] : []),
    ];
    row.createDiv({ cls: 'grimoire-child-agent-meta', text: meta.join(' · ') });
  }
}
