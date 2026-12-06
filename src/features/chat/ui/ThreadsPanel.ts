import { setIcon } from 'obsidian';

import { t } from '../../../i18n/i18n';
import type { TranslationKey } from '../../../i18n/types';
import { markDecorative } from '../../../shared/components/activatable';

export type ThreadState = 'attention' | 'unread' | 'working' | 'idle';

/** One chat tab, as the list of threads draws it. */
export interface ThreadListItem {
  readonly id: string;
  readonly title: string;
  readonly state: ThreadState;
  /** The project it is filed under: its id, or null for the whole vault. */
  readonly projectId?: string | null;
  /** The project it is filed under, or the vault's own name. */
  readonly projectLabel?: string;
  /** The name of the role it was given, when it has one. */
  readonly roleName?: string;
  /** The tab of the thread that started it, when that thread is still open. */
  readonly parentId?: string;
  /** The title of the thread that started it, when one did and is still open. */
  readonly parentTitle?: string;
  readonly isActive: boolean;
  /** Working although no turn is running: something it started is still going. */
  readonly background?: true;
  /** Whether closing it from here would be allowed: not working, not the last in its project. */
  readonly canClose?: boolean;
}

export interface ThreadsPanelDeps {
  readonly listEl: HTMLElement;
  readonly countEl: HTMLElement;
  readonly getItems: () => readonly ThreadListItem[];
  readonly onOpen: (tabId: string) => void;
  readonly onClose?: (tabId: string) => void;
  /** The project the reader is in, for "this project only"; undefined where there is none to name. */
  readonly getCurrentProjectId?: () => string | null | undefined;
}

/** One line of the list: a thread and how deep under the one that started it. */
export interface ThreadRow {
  readonly item: ThreadListItem;
  readonly depth: number;
}

const STATE_ORDER: Record<ThreadState, number> = { attention: 0, unread: 1, working: 2, idle: 3 };

/** Deeper than this is drawn at this depth; the line stays readable in a narrow sidebar. */
const MAX_DEPTH = 3;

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
 * The lines to draw: threads under the one that started them, the most pressing
 * first at every level. Unless `showAll`, a quiet thread is kept only where
 * something under it is not, so a working child is never drawn without its parent.
 */
export function buildThreadRows(
  items: readonly ThreadListItem[],
  options: { readonly showAll: boolean; readonly projectId?: string | null },
): ThreadRow[] {
  const inScope = options.projectId === undefined
    ? items
    : items.filter(item => (item.projectId ?? null) === options.projectId);
  const byId = new Map(inScope.map(item => [item.id, item]));
  const keep = new Set<string>();
  for (const item of inScope) {
    if (!options.showAll && item.state === 'idle') continue;
    for (let at: ThreadListItem | undefined = item; at && !keep.has(at.id);
      at = at.parentId ? byId.get(at.parentId) : undefined) {
      keep.add(at.id);
    }
  }
  const visible = sortThreads(inScope.filter(item => keep.has(item.id)));
  const children = new Map<string, ThreadListItem[]>();
  const roots: ThreadListItem[] = [];
  for (const item of visible) {
    if (item.parentId && keep.has(item.parentId)) {
      children.set(item.parentId, [...(children.get(item.parentId) ?? []), item]);
    } else {
      roots.push(item);
    }
  }
  const rows: ThreadRow[] = [];
  const place = (item: ThreadListItem, depth: number, seen: ReadonlySet<string>): void => {
    rows.push({ item, depth: Math.min(depth, MAX_DEPTH) });
    for (const child of children.get(item.id) ?? []) {
      if (!seen.has(child.id)) place(child, depth + 1, new Set([...seen, child.id]));
    }
  };
  for (const root of roots) place(root, 0, new Set([root.id]));
  return rows;
}

/**
 * The threads that are working, waiting on the reader, or finished while the
 * reader was elsewhere. The rest are one button away, so a window of a dozen
 * quiet chats does not bury the three that matter.
 */
export class ThreadsPanel {
  private showAll = false;
  private thisProjectOnly = false;

  constructor(private readonly deps: ThreadsPanelDeps) {}

  update(): void {
    const { listEl, countEl } = this.deps;
    const all = this.deps.getItems();
    const projectId = this.thisProjectOnly ? this.deps.getCurrentProjectId?.() : undefined;
    const scoped = projectId === undefined ? all : all.filter(item => (item.projectId ?? null) === projectId);
    const activeCount = scoped.filter(item => item.state !== 'idle').length;
    countEl.setText(t('chat.ui.threads.count', { active: activeCount, total: scoped.length }));

    listEl.empty();
    const rows = buildThreadRows(all, { showAll: this.showAll, projectId });
    if (rows.length === 0) {
      listEl.createDiv({ cls: 'grimoire-child-agent-note', text: t('chat.ui.threads.empty') });
    }
    for (const row of rows) this.renderRow(row);

    if (this.deps.getCurrentProjectId) {
      this.renderToggle(
        this.thisProjectOnly ? t('chat.ui.threads.allProjects') : t('chat.ui.threads.thisProject'),
        this.thisProjectOnly,
        () => { this.thisProjectOnly = !this.thisProjectOnly; },
      );
    }
    const quiet = scoped.length - activeCount;
    if (quiet > 0 || this.showAll) {
      this.renderToggle(
        this.showAll ? t('chat.ui.threads.showActive') : t('chat.ui.threads.showAll', { count: scoped.length }),
        this.showAll,
        () => { this.showAll = !this.showAll; },
      );
    }
  }

  private renderToggle(label: string, pressed: boolean, flip: () => void): void {
    const toggle = this.deps.listEl.createEl('button', {
      cls: 'grimoire-child-agent-older',
      text: label,
      attr: { type: 'button', 'aria-pressed': String(pressed) },
    });
    toggle.addEventListener('click', () => {
      flip();
      this.update();
    });
  }

  private renderRow({ item, depth }: ThreadRow): void {
    const row = this.deps.listEl.createDiv({
      cls: 'grimoire-child-agent grimoire-thread-row',
      attr: { 'data-state': item.state, 'data-depth': String(depth) },
    });
    row.toggleClass('is-current', item.isActive);
    const line = row.createDiv({ cls: 'grimoire-thread-line' });
    const header = line.createEl('button', {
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

    const { onClose } = this.deps;
    if (onClose && item.canClose) {
      const close = line.createEl('button', {
        cls: 'grimoire-thread-close',
        attr: { type: 'button', 'aria-label': t('chat.ui.threads.close', { title: item.title }) },
      });
      const icon = close.createSpan({ cls: 'grimoire-thread-close-icon' });
      setIcon(icon, 'x');
      markDecorative(icon);
      close.addEventListener('click', () => onClose(item.id));
    }

    const meta = [
      t(item.background && item.state === 'working' ? 'chat.ui.threads.background' : STATE_LABELS[item.state]),
      ...(item.projectLabel ? [item.projectLabel] : []),
      ...(item.roleName ? [item.roleName] : []),
      ...(depth === 0 && item.parentTitle
        ? [t('chat.ui.threads.startedBy', { title: item.parentTitle })]
        : []),
    ];
    row.createDiv({ cls: 'grimoire-child-agent-meta', text: meta.join(' · ') });
  }
}
