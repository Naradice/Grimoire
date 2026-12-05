import type {
  ProviderSubagentListing,
  ProviderSubagentRecord,
} from '../../../core/providers/ProviderModule';
import { t } from '../../../i18n/i18n';
import { getToolLabel } from '../rendering/ToolCallRenderer';

/**
 * Silence this long and an agent with no finish record is no longer called
 * running. A long command is quiet too, which is why the card keeps saying when
 * it last wrote rather than deciding that it died.
 */
const QUIET_AFTER_MS = 10 * 60 * 1000;
const REFRESH_MS = 3000;

export type SubagentRecordReader = () => Promise<ProviderSubagentListing>;
export type SubagentCardState = 'running' | 'quiet' | 'finished';

export interface SubagentsPanelDeps {
  readonly listEl: HTMLElement;
  readonly countEl: HTMLElement;
  /** Null where the tab's provider keeps no record of child agents. */
  readonly resolveReader: () => Promise<SubagentRecordReader | null>;
  readonly onSupportChange: (supported: boolean) => void;
  /** Whether this is the tab's open view, which is the only time it keeps reading. */
  readonly isSelected: () => boolean;
  /** Whether the reader is looking; a tab behind another one waits without reading. */
  readonly isShowing: () => boolean;
  readonly renderMarkdown: (el: HTMLElement, markdown: string) => Promise<void>;
  readonly now?: () => number;
}

interface Card {
  readonly el: HTMLElement;
  readonly headerEl: HTMLButtonElement;
  readonly titleEl: HTMLElement;
  readonly metaEl: HTMLElement;
  readonly toolEl: HTMLElement;
  readonly bodyEl: HTMLElement;
  readonly labelEl: HTMLElement;
  readonly textEl: HTMLElement;
  expanded: boolean;
  record: ProviderSubagentRecord;
  renderedText: string | null;
}

export function subagentCardState(
  record: ProviderSubagentRecord,
  now: number,
): SubagentCardState {
  if (record.finished) return 'finished';
  return now - record.lastActivityAt < QUIET_AFTER_MS ? 'running' : 'quiet';
}

function elapsed(since: number, now: number): string {
  const minutes = Math.floor(Math.max(0, now - since) / 60_000);
  if (minutes < 1) return t('chat.ui.agents.justNow');
  if (minutes < 60) return t('chat.ui.agents.minutesAgo', { count: minutes });
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return t('chat.ui.agents.hoursAgo', { count: hours });
  return t('chat.ui.agents.daysAgo', { count: Math.floor(hours / 24) });
}

const STATE_LABELS = {
  running: 'chat.ui.agents.running',
  quiet: 'chat.ui.agents.quiet',
  finished: 'chat.ui.agents.finished',
} as const;

/** The child agents of the conversation in one tab, as their provider recorded them. */
export class SubagentsPanel {
  private readonly cards = new Map<string, Card>();
  private noteEl: HTMLElement | null = null;
  private timer: number | null = null;
  private refreshing: Promise<void> | null = null;
  private destroyed = false;

  constructor(private readonly deps: SubagentsPanelDeps) {}

  destroy(): void {
    this.destroyed = true;
    this.cancelNext();
    this.cards.clear();
  }

  /** One read at a time: a slow disk must not stack them. */
  refresh(): Promise<void> {
    this.cancelNext();
    this.refreshing ??= this.readAndRender().finally(() => {
      this.refreshing = null;
      this.scheduleNext();
    });
    return this.refreshing;
  }

  private scheduleNext(): void {
    this.cancelNext();
    if (this.destroyed || !this.deps.isSelected()) return;
    this.timer = window.setTimeout(() => void this.refresh(), REFRESH_MS);
  }

  private cancelNext(): void {
    if (this.timer !== null) window.clearTimeout(this.timer);
    this.timer = null;
  }

  private async readAndRender(): Promise<void> {
    if (this.destroyed) return;
    try {
      const reader = await this.deps.resolveReader();
      if (this.destroyed) return;
      this.deps.onSupportChange(reader !== null);
      if (!reader || !this.deps.isShowing()) return;
      const listing = await reader();
      if (!this.destroyed) this.render(listing);
    } catch {
      if (this.destroyed || !this.deps.isShowing()) return;
      this.clearCards();
      this.deps.countEl.setText('');
      this.setNote(t('chat.ui.agents.loadFailed'));
    }
  }

  private render(listing: ProviderSubagentListing): void {
    const now = this.deps.now?.() ?? Date.now();
    const records = [...listing.records].sort((a, b) => (
      Number(subagentCardState(b, now) === 'running') - Number(subagentCardState(a, now) === 'running')
      || (b.startedAt ?? b.lastActivityAt) - (a.startedAt ?? a.lastActivityAt)
    ));
    const running = records.filter(record => subagentCardState(record, now) === 'running').length;
    this.deps.countEl.setText(t('chat.ui.agents.runningCount', { running, total: records.length }));

    const present = new Set(records.map(record => record.id));
    for (const [id, card] of this.cards) {
      if (!present.has(id)) {
        card.el.remove();
        this.cards.delete(id);
      }
    }

    records.forEach((record, index) => {
      const card = this.cards.get(record.id) ?? this.createCard(record);
      card.record = record;
      // Moved only where it is out of place: a node that is re-inserted drops focus.
      const occupant = this.deps.listEl.children[index];
      if (!occupant) {
        this.deps.listEl.appendChild(card.el);
      } else if (occupant !== card.el) {
        this.deps.listEl.insertBefore(card.el, occupant);
      }
      this.updateCard(card, now);
    });

    this.setNote(listing.unreadable > 0
      ? t('chat.ui.agents.unreadable', { count: listing.unreadable })
      : records.length === 0 ? t('chat.ui.agents.empty') : null);
  }

  private createCard(record: ProviderSubagentRecord): Card {
    const el = this.deps.listEl.createDiv({ cls: 'grimoire-child-agent' });
    const headerEl = el.createEl('button', {
      cls: 'grimoire-child-agent-header',
      attr: { type: 'button', 'aria-expanded': 'false' },
    });
    headerEl.createSpan({ cls: 'grimoire-child-agent-dot', attr: { 'aria-hidden': 'true' } });
    const titleEl = headerEl.createSpan({ cls: 'grimoire-child-agent-title' });
    const metaEl = el.createDiv({ cls: 'grimoire-child-agent-meta' });
    const toolEl = el.createDiv({ cls: 'grimoire-child-agent-tool' });
    const bodyEl = el.createDiv({ cls: 'grimoire-child-agent-body' });
    bodyEl.hidden = true;
    const labelEl = bodyEl.createDiv({ cls: 'grimoire-child-agent-label' });
    const textEl = bodyEl.createDiv({ cls: 'grimoire-child-agent-text' });
    const card: Card = {
      el, headerEl, titleEl, metaEl, toolEl, bodyEl, labelEl, textEl,
      expanded: false,
      record,
      renderedText: null,
    };
    headerEl.addEventListener('click', () => {
      card.expanded = !card.expanded;
      this.updateCard(card, this.deps.now?.() ?? Date.now());
    });
    this.cards.set(record.id, card);
    return card;
  }

  private updateCard(card: Card, now: number): void {
    const { record } = card;
    const state = subagentCardState(record, now);
    card.el.dataset.state = state;
    card.titleEl.setText(record.description ?? t('chat.ui.agents.unnamed'));
    card.metaEl.setText([
      t(STATE_LABELS[state]),
      t('chat.ui.agents.lastActivity', { time: elapsed(record.lastActivityAt, now) }),
      record.agentType,
    ].filter(Boolean).join(' · '));

    const tool = state === 'finished' ? null : record.lastTool;
    card.toolEl.setText(tool ? getToolLabel(tool.name, { ...tool.input }) : '');
    card.toolEl.hidden = !tool;

    card.headerEl.setAttribute('aria-expanded', String(card.expanded));
    card.bodyEl.hidden = !card.expanded;
    if (!card.expanded) return;
    card.labelEl.setText(state === 'finished'
      ? t('chat.ui.agents.report')
      : t('chat.ui.agents.latestMessage'));
    const text = record.lastText ?? t('chat.ui.agents.noText');
    if (card.renderedText !== text) {
      card.renderedText = text;
      void this.deps.renderMarkdown(card.textEl, text);
    }
  }

  private clearCards(): void {
    for (const card of this.cards.values()) card.el.remove();
    this.cards.clear();
  }

  /** The line under the list: empty, partly unreadable, or not readable at all. */
  private setNote(note: string | null): void {
    if (!note) {
      this.noteEl?.remove();
      this.noteEl = null;
      return;
    }
    this.noteEl ??= this.deps.listEl.createDiv({ cls: 'grimoire-child-agent-note' });
    this.noteEl.setText(note);
    this.deps.listEl.appendChild(this.noteEl);
  }
}
