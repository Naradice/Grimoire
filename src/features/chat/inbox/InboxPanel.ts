import { Platform, setIcon } from 'obsidian';

import type { FailedInboxRegistration, InboxConnectionStatus } from '../../../core/inbox/InboxBackend';
import type { InboxEntry, InboxItem } from '../../../core/inbox/types';
import { sanitizeWordstationDisplayUrl } from '../../../core/inbox/wordstationClient';
import { t } from '../../../i18n/i18n';
import { markDecorative } from '../../../shared/components/activatable';
import {
  buildInboxLanes,
  countCollapsed,
  countUnanswered,
  countUnread,
  INBOX_ROW_STATE_LABELS,
  inboxDeliveryErrorReason,
  type InboxHeldThread,
  type InboxLane,
  inboxRowState,
  isInboxItemAwaitingDelivery,
  isInboxItemOverdue,
  isInboxItemUnread,
} from './inboxList';

/**
 * The person's side of the inbox: the lanes, the rows and the card that answers
 * one (`docs/inbox-design.md` §5).
 *
 * The card is the one decision shape (design-system §11.6): a glyph, the
 * question, its material, numbered choices, one filled action. Answering saves
 * the answer; delivery to the thread follows, and the row says where it stands.
 */

export type InboxActionResult = { readonly ok: true } | { readonly ok: false; readonly message: string };

/** A file the store could not use, told to the person once (§7.1). */
export interface InboxProblem {
  readonly path: string;
  readonly reason: 'future' | 'corrupt' | 'quarantined';
}

export interface InboxPanelDeps {
  readonly rootEl: HTMLElement;
  readonly getEntries: () => readonly InboxEntry[];
  readonly getProblems: () => readonly InboxProblem[];
  /** The person has read the report; it is not shown again. */
  readonly dismissProblems: () => void;
  /** Permanently failed outbound registrations awaiting explicit retry or discard. */
  readonly getFailedRegistrations?: () => readonly FailedInboxRegistration[];
  readonly retryFailedRegistration?: (id: string) => Promise<InboxActionResult>;
  readonly discardFailedRegistration?: (id: string) => Promise<InboxActionResult>;
  /** Connection status for remote inbox backends (absent or local for built-in store). */
  readonly getConnectionStatus?: () => InboxConnectionStatus | null;
  /** Manually retries connecting/resyncing the remote backend without changing settings. */
  readonly reconnectBackend?: () => Promise<InboxActionResult>;
  /** Explicitly switches settings back to the built-in local inbox backend. */
  readonly switchToLocalBackend?: () => Promise<InboxActionResult>;
  readonly isReady: () => boolean;
  /** The Human inbox setting. Off, threads cannot add items; the ones here can still be answered. */
  readonly isEnabled: () => boolean;
  /** `YYYY-MM-DD` in the person's calendar. */
  readonly today: () => string;
  readonly projectLabel: (projectId: string) => string | undefined;
  readonly vaultLabel: () => string;
  readonly answer: (
    id: string,
    answer: { readonly optionId?: string; readonly text?: string },
  ) => Promise<InboxActionResult>;
  readonly dismiss: (id: string) => Promise<InboxActionResult>;
  /** Tries a failed delivery again (§6.3 step 4). */
  readonly retry: (id: string) => Promise<InboxActionResult>;
  /** Sends one held answer alone, now (§6.6). */
  readonly sendNow: (id: string) => Promise<InboxActionResult>;
  /** Sends every held answer of the thread as one message (§6.6). */
  readonly sendHeld: (conversationId: string) => Promise<InboxActionResult>;
  /**
   * Sends the person's question about an open item to the thread that asked it
   * (§6.7). The item stays open. `message` says, in words, why it did not go.
   */
  readonly askBack: (id: string, question: string) => Promise<InboxActionResult>;
  /**
   * Whether the item's delivery waits in a chat queue that is paused, and goes
   * only when the person presses Resume there (T-033). Absent, never.
   */
  readonly waitsInPausedQueue?: (id: string) => boolean;
  /** The provider's name, for a reason that names it; the id when absent. */
  readonly providerName?: (providerId: string) => string;
  readonly openLink: (link: string) => void;
  readonly linkExists: (link: string) => boolean;
  readonly renderMarkdown: (markdown: string, el: HTMLElement) => void;
  /**
   * When the person last opened each item. In memory only, like a tab's unread
   * state. An explanation from the thread after that makes the row new again (§6.7).
   */
  readonly seen: Map<string, number>;
  /** The clock read when a row is opened. Absent, `Date.now`. */
  now?: () => number;
  /**
   * When the plugin started. The heading's "new" counts only what came after
   * it: an item made, or an item explained (T-083).
   */
  readonly startedAt: number;
}

const PROBLEM_LABELS = {
  future: 'chat.ui.inbox.problemFuture',
  corrupt: 'chat.ui.inbox.problemCorrupt',
  quarantined: 'chat.ui.inbox.problemQuarantined',
} as const;

/** Choices are numbered 1–6, which is also the most a decision may offer. */
const MAX_KEYED_CHOICES = 6;

interface Draft {
  optionId?: string;
  text: string;
  /** The question-back field is open (§6.7). */
  asking?: boolean;
  askText?: string;
}

type FocusControl =
  | 'field' | 'option' | 'link' | 'header' | 'send' | 'dismiss' | 'retry' | 'sendNow' | 'sendHeld' | 'toggle'
  | 'problems' | 'askBack' | 'askField' | 'askSend' | 'askCancel' | 'reconnect' | 'switchLocal' | 'switchedDismiss'
  | 'other';

/** The answer's field, not the question-back field beside it. */
const ANSWER_FIELD = 'textarea.grimoire-inbox-field:not(.grimoire-inbox-ask-field)';

interface FocusSpot {
  /** The row the focus was in; null for the controls outside the rows. */
  readonly itemId: string | null;
  readonly control: FocusControl;
  /** Which choice or link, for the controls a row has several of. */
  readonly key: string | null;
  readonly selection: {
    readonly start: number;
    readonly end: number;
    readonly direction: 'forward' | 'backward' | 'none';
  } | null;
}

let nextPanelId = 0;

export class InboxPanel {
  private readonly headingEl: HTMLElement;
  private readonly countEl: HTMLElement;
  private readonly bodyEl: HTMLElement;
  private readonly idPrefix = `grimoire-inbox-${nextPanelId++}`;
  private expandedId: string | null = null;
  private showAll = false;
  private readonly drafts = new Map<string, Draft>();
  private readonly errors = new Map<string, string>();
  /** Why a question asked back did not go, by item. Shown in the question field. */
  private readonly askErrors = new Map<string, string>();
  private sendingId: string | null = null;
  private askingId: string | null = null;
  private reconnecting = false;
  private switchingToLocal = false;
  private connectionActionError: string | null = null;
  private switchedToLocalNotice = false;
  /** Focus put back after a redraw is not the person reading. */
  private restoringFocus = false;

  constructor(private readonly deps: InboxPanelDeps) {
    const root = deps.rootEl;
    root.empty();
    root.addClass('grimoire-inbox');
    // The heading takes focus when the last open item is answered, so focus is
    // never left on <body>.
    this.headingEl = root.createDiv({ cls: 'grimoire-panel-section-heading grimoire-inbox-heading', attr: { tabindex: '-1' } });
    this.headingEl.createSpan({ text: t('chat.ui.inbox.heading') });
    // Kept across redraws so a screen reader hears the count change.
    this.countEl = this.headingEl.createSpan({
      cls: 'grimoire-panel-section-count grimoire-inbox-count',
      attr: { 'aria-live': 'polite' },
    });
    this.bodyEl = root.createDiv({ cls: 'grimoire-inbox-body' });
  }

  /**
   * Redraws the view. The store changes under the person (another thread asks,
   * withdraws, a setting flips), so focus and the caret are carried over the
   * redraw rather than dropped on <body> (§5.4).
   */
  update(): void {
    const focus = this.captureFocus();
    this.render();
    if (!focus) return;
    this.restoringFocus = true;
    try {
      this.restoreFocus(focus);
    } finally {
      this.restoringFocus = false;
    }
  }

  private render(): void {
    const entries = this.deps.getEntries();
    const items = entries.map(entry => entry.item);
    this.setCount(items);
    if (this.expandedId && !items.some(item => item.id === this.expandedId && item.status === 'open')) {
      this.expandedId = null;
    }

    const body = this.bodyEl;
    body.empty();
    const connection = this.deps.getConnectionStatus?.() ?? null;
    const isDisconnected = connection?.backend === 'wordstation' && connection.state === 'disconnected';
    if (!isDisconnected) {
      this.connectionActionError = null;
    }
    if (connection?.backend === 'wordstation') {
      this.switchedToLocalNotice = false;
    }
    this.renderConnectionBanner(connection);
    if (this.switchedToLocalNotice && (!connection || connection.backend === 'local')) {
      this.renderSwitchedToLocalNotice();
    }
    this.renderProblems();
    const failedRegistrations = this.deps.getFailedRegistrations?.() ?? [];
    this.renderFailedRegistrations(failedRegistrations);
    if (!this.deps.isReady()) {
      this.note(t('chat.ui.inbox.notReady'));
      return;
    }
    if (!this.deps.isEnabled()) this.note(t('chat.ui.inbox.disabled'));

    const lanes = buildInboxLanes(entries, {
      showAll: this.showAll,
      today: this.deps.today(),
      projectLabel: this.deps.projectLabel,
      vaultLabel: this.deps.vaultLabel(),
    });
    if (lanes.length === 0 && failedRegistrations.length === 0 && !isDisconnected && this.deps.isEnabled()) {
      this.note(t('chat.ui.inbox.empty'));
    }
    for (const lane of lanes) this.renderLane(lane);

    const collapsed = countCollapsed(items);
    if (collapsed > 0 || this.showAll) {
      const toggle = body.createEl('button', {
        cls: 'grimoire-inbox-toggle',
        text: this.showAll ? t('chat.ui.inbox.hideCollapsed') : t('chat.ui.inbox.showCollapsed', { count: collapsed }),
        attr: { type: 'button', 'aria-pressed': String(this.showAll) },
      });
      toggle.addEventListener('click', () => {
        this.showAll = !this.showAll;
        this.update();
      });
    }
  }

  /** Unanswered items, and how many of them are new to the person. */
  private setCount(items: readonly InboxItem[]): void {
    const count = countUnanswered(items);
    const unread = countUnread(items, this.deps.seen, this.deps.startedAt);
    this.countEl.setText(unread > 0
      ? t('chat.ui.inbox.countUnread', { count, unread })
      : t('chat.ui.inbox.count', { count }));
  }

  private note(text: string): void {
    this.bodyEl.createDiv({ cls: 'grimoire-inbox-note', text });
  }

  private renderConnectionBanner(connection: InboxConnectionStatus | null): void {
    if (!connection || connection.backend !== 'wordstation' || connection.state !== 'disconnected') {
      return;
    }
    const banner = this.bodyEl.createDiv({
      cls: 'grimoire-inbox-connection-banner',
      attr: { role: 'alert' },
    });
    banner.createDiv({
      cls: 'grimoire-inbox-connection-title',
      text: t('chat.ui.inbox.disconnectedTitle'),
    });
    if (connection.targetUrl) {
      const displayUrl = sanitizeWordstationDisplayUrl(connection.targetUrl);
      if (displayUrl) {
        banner.createDiv({
          cls: 'grimoire-inbox-connection-url',
          text: t('chat.ui.inbox.disconnectedUrl', { url: displayUrl }),
        });
      }
    }
    if (connection.reason) {
      banner.createDiv({
        cls: 'grimoire-inbox-connection-reason',
        text: t('chat.ui.inbox.disconnectedReason', { reason: connection.reason }),
      });
    }
    const pendingCount = connection.pendingOutboxCount ?? 0;
    if (pendingCount > 0) {
      banner.createDiv({
        cls: 'grimoire-inbox-connection-pending',
        text: t('chat.ui.inbox.disconnectedPending', { count: pendingCount }),
      });
    }
    banner.createDiv({
      cls: 'grimoire-inbox-connection-note',
      text: t('chat.ui.inbox.switchToLocalNote'),
    });
    if (this.connectionActionError) {
      banner.createDiv({
        cls: 'grimoire-inbox-error',
        text: this.connectionActionError,
        attr: { role: 'alert' },
      });
    }
    const actions = banner.createDiv({ cls: 'grimoire-inbox-connection-actions' });
    const busy = this.reconnecting || this.switchingToLocal;
    const reconnectBtn = actions.createEl('button', {
      cls: 'grimoire-inbox-connection-reconnect',
      text: this.reconnecting ? t('chat.ui.inbox.reconnecting') : t('chat.ui.inbox.reconnect'),
      attr: { type: 'button' },
    });
    reconnectBtn.disabled = busy || !this.deps.reconnectBackend;
    reconnectBtn.addEventListener('click', () => {
      void this.handleReconnect();
    });
    const switchBtn = actions.createEl('button', {
      cls: 'grimoire-inbox-connection-switch-local',
      text: t('chat.ui.inbox.switchToLocal'),
      attr: { type: 'button' },
    });
    switchBtn.disabled = busy || !this.deps.switchToLocalBackend;
    switchBtn.addEventListener('click', () => {
      void this.handleSwitchToLocal();
    });
  }

  private renderSwitchedToLocalNotice(): void {
    const notice = this.bodyEl.createDiv({
      cls: 'grimoire-inbox-switched-notice',
      attr: { role: 'status' },
    });
    notice.createDiv({
      cls: 'grimoire-inbox-switched-text',
      text: t('chat.ui.inbox.switchedToLocalNotice'),
    });
    const dismiss = notice.createEl('button', {
      cls: 'grimoire-inbox-switched-dismiss',
      text: t('chat.ui.inbox.problemsDismiss'),
      attr: { type: 'button' },
    });
    dismiss.addEventListener('click', () => {
      this.switchedToLocalNotice = false;
      this.update();
      this.headingEl.focus();
    });
  }

  private async handleReconnect(): Promise<void> {
    if (this.reconnecting || this.switchingToLocal || !this.deps.reconnectBackend) return;
    this.reconnecting = true;
    this.connectionActionError = null;
    this.update();
    let result: InboxActionResult;
    try {
      result = await this.deps.reconnectBackend();
    } catch (error) {
      result = { ok: false, message: error instanceof Error ? error.message : String(error) };
    }
    this.reconnecting = false;
    this.connectionActionError = result.ok ? null : result.message;
    this.update();
  }

  private async handleSwitchToLocal(): Promise<void> {
    if (this.reconnecting || this.switchingToLocal || !this.deps.switchToLocalBackend) return;
    this.switchingToLocal = true;
    this.connectionActionError = null;
    this.update();
    let result: InboxActionResult;
    try {
      result = await this.deps.switchToLocalBackend();
    } catch (error) {
      result = { ok: false, message: error instanceof Error ? error.message : String(error) };
    }
    this.switchingToLocal = false;
    if (!result.ok) {
      this.connectionActionError = result.message;
      this.update();
      return;
    }
    this.connectionActionError = null;
    this.switchedToLocalNotice = true;
    this.update();
  }

  private renderProblems(): void {
    const problems = this.deps.getProblems();
    if (problems.length === 0) return;
    const report = this.bodyEl.createDiv({ cls: 'grimoire-inbox-problems', attr: { role: 'status' } });
    report.createDiv({ cls: 'grimoire-inbox-problems-title', text: t('chat.ui.inbox.problems', { count: problems.length }) });
    const list = report.createEl('ul', { cls: 'grimoire-inbox-problems-list' });
    for (const problem of problems) {
      list.createEl('li', { text: t(PROBLEM_LABELS[problem.reason], { path: problem.path }) });
    }
    const dismiss = report.createEl('button', {
      cls: 'grimoire-inbox-problems-dismiss',
      text: t('chat.ui.inbox.problemsDismiss'),
      attr: { type: 'button' },
    });
    dismiss.addEventListener('click', () => {
      this.deps.dismissProblems();
      this.update();
      this.headingEl.focus();
    });
  }

  private renderFailedRegistrations(failed: readonly FailedInboxRegistration[]): void {
    if (failed.length === 0) return;
    const section = this.bodyEl.createDiv({
      cls: 'grimoire-inbox-failed-registrations',
      attr: { role: 'status' },
    });
    section.createDiv({
      cls: 'grimoire-inbox-failed-reg-title',
      text: t('chat.ui.inbox.failedRegistrationsTitle', { count: failed.length }),
    });
    for (const entry of failed) {
      const row = section.createDiv({
        cls: 'grimoire-inbox-failed-reg-item',
        attr: { 'data-failed-registration-id': entry.id },
      });
      row.createDiv({
        cls: 'grimoire-inbox-failed-reg-question',
        text: entry.threadTitle ? `${entry.threadTitle} · ${entry.question}` : entry.question,
      });
      const reasonParts = [entry.errorCode, entry.errorMessage].filter((part): part is string => !!part);
      if (reasonParts.length > 0) {
        row.createDiv({
          cls: 'grimoire-inbox-failed-reg-error',
          text: reasonParts.join(': '),
        });
      }
      const actions = row.createDiv({ cls: 'grimoire-inbox-failed-reg-actions' });
      const retryBtn = actions.createEl('button', {
        cls: 'grimoire-inbox-failed-reg-retry',
        text: t('chat.ui.inbox.retry'),
        attr: {
          type: 'button',
          'aria-label': t('chat.ui.inbox.failedRegistrationRetryLabel', { question: entry.question }),
        },
      });
      const discardBtn = actions.createEl('button', {
        cls: 'grimoire-inbox-failed-reg-discard',
        text: t('chat.ui.inbox.discard'),
        attr: {
          type: 'button',
          'aria-label': t('chat.ui.inbox.failedRegistrationDiscardLabel', { question: entry.question }),
        },
      });
      retryBtn.addEventListener('click', () => {
        if (!this.deps.retryFailedRegistration) return;
        retryBtn.disabled = true;
        discardBtn.disabled = true;
        void this.deps.retryFailedRegistration(entry.id).finally(() => {
          retryBtn.disabled = false;
          discardBtn.disabled = false;
          this.update();
        });
      });
      discardBtn.addEventListener('click', () => {
        if (!this.deps.discardFailedRegistration) return;
        retryBtn.disabled = true;
        discardBtn.disabled = true;
        void this.deps.discardFailedRegistration(entry.id).finally(() => {
          retryBtn.disabled = false;
          discardBtn.disabled = false;
          this.update();
        });
      });
    }
  }

  private renderLane(lane: InboxLane): void {
    const headingId = `${this.idPrefix}-lane-${lane.projectId ?? 'vault'}`;
    const section = this.bodyEl.createEl('section', {
      cls: 'grimoire-inbox-lane',
      attr: { 'aria-labelledby': headingId },
    });
    const heading = section.createDiv({ cls: 'grimoire-inbox-lane-heading', attr: { id: headingId } });
    heading.createSpan({ cls: 'grimoire-inbox-lane-label', text: lane.label });
    heading.createSpan({
      cls: 'grimoire-inbox-lane-count',
      text: t('chat.ui.inbox.laneCount', { count: lane.openCount }),
    });
    for (const thread of lane.heldThreads) this.renderHeldThread(section, thread);
    for (const item of lane.items) this.renderRow(section, item);
  }

  /**
   * A thread with answers the person has not sent: its name, how many, and
   * the one action that sends them as one message (§6.6). Plain, not filled:
   * the answers were given already; this only says when they go.
   */
  private renderHeldThread(parent: HTMLElement, thread: InboxHeldThread): void {
    const line = parent.createDiv({
      cls: 'grimoire-inbox-held',
      attr: { 'data-conversation-id': thread.conversationId },
    });
    line.createSpan({
      cls: 'grimoire-inbox-held-label',
      text: t('chat.ui.inbox.heldThread', { thread: thread.threadTitle, count: thread.count }),
    });
    const send = line.createEl('button', {
      cls: 'grimoire-inbox-send-held',
      text: t('chat.ui.inbox.sendHeld', { count: thread.count }),
      attr: {
        type: 'button',
        'aria-label': t('chat.ui.inbox.sendHeldLabel', { thread: thread.threadTitle, count: thread.count }),
      },
    });
    send.addEventListener('click', () => {
      send.disabled = true;
      void this.deps.sendHeld(thread.conversationId).finally(() => { send.disabled = false; });
    });
  }

  private kindWord(item: InboxItem): string {
    return t(item.kind === 'task' ? 'chat.ui.inbox.kindTask' : 'chat.ui.inbox.kindDecision');
  }

  private renderRow(parent: HTMLElement, item: InboxItem): void {
    const today = this.deps.today();
    const state = inboxRowState(item, today, this.deps.waitsInPausedQueue);
    const open = item.status === 'open';
    const unread = isInboxItemUnread(item, this.deps.seen);
    const row = parent.createDiv({
      cls: 'grimoire-inbox-row',
      attr: { 'data-item-id': item.id, 'data-state': state, 'data-kind': item.kind },
    });
    row.toggleClass('is-unread', unread);
    row.toggleClass('is-expanded', this.expandedId === item.id);
    // A paused queue waits on the person's Resume, so that row is not quieted.
    row.toggleClass('is-awaiting-delivery', isInboxItemAwaitingDelivery(item) && state !== 'waitingPaused');

    // Only an open item is a control: there is nothing left to do with the rest.
    const line = open
      ? row.createEl('button', {
        cls: 'grimoire-inbox-row-header',
        attr: {
          type: 'button',
          'aria-expanded': String(this.expandedId === item.id),
          'aria-label': t(unread ? 'chat.ui.inbox.unreadItem' : 'chat.ui.inbox.openItem', {
            kind: this.kindWord(item),
            question: item.question,
          }),
        },
      })
      : row.createDiv({ cls: 'grimoire-inbox-row-header' });
    line.createSpan({ cls: 'grimoire-inbox-dot' });
    const glyph = line.createSpan({ cls: 'grimoire-inbox-row-glyph' });
    setIcon(glyph, item.kind === 'task' ? 'square-check' : 'message-circle-question');
    markDecorative(glyph);
    line.createSpan({ cls: 'grimoire-inbox-row-title', text: item.question });
    if (open) line.addEventListener('click', () => this.toggle(item.id));

    const meta = [this.kindWord(item), item.origin.threadTitle];
    if (open) {
      if (item.dueAt) {
        meta.push(isInboxItemOverdue(item, today)
          ? t('chat.ui.inbox.overdue', { date: item.dueAt })
          : t('chat.ui.inbox.due', { date: item.dueAt }));
      }
      // What came last of a talk about the item (§6.7), in words.
      const last = item.clarifications?.[item.clarifications.length - 1];
      if (last) meta.push(t(last.by === 'thread' ? 'chat.ui.inbox.clarified' : 'chat.ui.inbox.askedBack'));
    } else {
      meta.push(t(INBOX_ROW_STATE_LABELS[state], { thread: item.origin.threadTitle }));
    }
    row.createDiv({ cls: 'grimoire-inbox-row-meta', text: meta.join(' · ') });

    const summary = this.answerSummary(item);
    if (summary) row.createDiv({ cls: 'grimoire-inbox-row-answer', text: summary });
    if (state === 'failed') this.renderFailure(row, item);
    if (state === 'held' || state === 'heldDismissed') this.renderSendNow(row, item);

    if (open && this.expandedId === item.id) this.renderCard(row, item);
  }

  /**
   * A failed delivery is never left to a console (§6.5): the reason in words,
   * and one action that tries again. Plain, not filled: the answer was already
   * sent once by the person.
   */
  private renderFailure(row: HTMLElement, item: InboxItem): void {
    const said = inboxDeliveryErrorReason(item, this.deps.providerName ?? (providerId => providerId));
    if (said) {
      const reason = 'text' in said ? said.text : t(said.key, said.params);
      row.createDiv({ cls: 'grimoire-inbox-row-error', text: t('chat.ui.inbox.failedReason', { reason }) });
    }
    const retry = row.createEl('button', {
      cls: 'grimoire-inbox-retry',
      text: t('chat.ui.inbox.retry'),
      attr: { type: 'button', 'aria-label': t('chat.ui.inbox.retryLabel', { thread: item.origin.threadTitle }) },
    });
    retry.addEventListener('click', () => {
      retry.disabled = true;
      void this.deps.retry(item.id).finally(() => { retry.disabled = false; });
    });
  }

  /** A held answer can go alone, ahead of the thread's others (§6.6). */
  private renderSendNow(row: HTMLElement, item: InboxItem): void {
    const now = row.createEl('button', {
      cls: 'grimoire-inbox-send-now',
      text: t('chat.ui.inbox.sendNow'),
      attr: { type: 'button', 'aria-label': t('chat.ui.inbox.sendNowLabel', { thread: item.origin.threadTitle }) },
    });
    now.addEventListener('click', () => {
      now.disabled = true;
      void this.deps.sendNow(item.id).finally(() => { now.disabled = false; });
    });
  }

  private answerSummary(item: InboxItem): string | null {
    if (!item.answer) return null;
    const parts: string[] = [];
    const option = item.options?.find(candidate => candidate.id === item.answer?.optionId);
    if (option) parts.push(t('chat.ui.inbox.chosen', { label: option.label }));
    if (item.answer.text) parts.push(t('chat.ui.inbox.written', { text: item.answer.text }));
    return parts.length > 0 ? parts.join(' · ') : null;
  }

  private toggle(id: string): void {
    if (this.expandedId === id) {
      this.collapse(id);
      return;
    }
    this.expandedId = id;
    this.deps.seen.set(id, this.readTime());
    this.update();
    this.focusFirstControl(id);
  }

  /** The person closed the card they had open: what was in it is read. */
  private collapse(id: string): void {
    this.deps.seen.set(id, this.readTime());
    this.expandedId = null;
    this.update();
    this.rowHeader(id)?.focus();
  }

  private readTime(): number {
    return (this.deps.now ?? Date.now)();
  }

  /**
   * The person works in a card that was open when the thread explained it:
   * that is reading it. Marked read in place, without a redraw, so the click
   * or key that moved focus here lands on the control it was aimed at.
   */
  private markReadInPlace(item: InboxItem): void {
    if (this.restoringFocus || !isInboxItemUnread(item, this.deps.seen)) return;
    this.deps.seen.set(item.id, this.readTime());
    this.rowEl(item.id)?.toggleClass('is-unread', false);
    this.rowHeader(item.id)?.setAttribute('aria-label', t('chat.ui.inbox.openItem', {
      kind: this.kindWord(item),
      question: item.question,
    }));
    this.setCount(this.deps.getEntries().map(entry => entry.item));
  }

  private rowEl(id: string): HTMLElement | null {
    // Compared rather than put in a selector: an id is a thread's text until validated.
    return [...this.deps.rootEl.querySelectorAll<HTMLElement>('.grimoire-inbox-row')]
      .find(row => row.getAttribute('data-item-id') === id) ?? null;
  }

  private rowHeader(id: string): HTMLButtonElement | null {
    return this.rowEl(id)?.querySelector<HTMLButtonElement>('button.grimoire-inbox-row-header') ?? null;
  }

  private focusFirstControl(id: string): void {
    const card = this.rowEl(id)?.querySelector<HTMLElement>('.grimoire-inbox-card');
    const target = card?.querySelector<HTMLElement>('button[role="radio"][tabindex="0"]')
      ?? card?.querySelector<HTMLElement>(ANSWER_FIELD)
      ?? card?.querySelector<HTMLElement>('button.grimoire-primary-action');
    target?.focus();
  }

  private draftOf(id: string): Draft {
    let draft = this.drafts.get(id);
    if (!draft) {
      draft = { text: '' };
      this.drafts.set(id, draft);
    }
    return draft;
  }

  private renderCard(row: HTMLElement, item: InboxItem): void {
    const draft = this.draftOf(item.id);
    const questionId = `${this.idPrefix}-q-${item.id}`;
    const card = row.createDiv({
      cls: 'grimoire-inbox-card',
      attr: { role: 'group', 'aria-labelledby': questionId },
    });
    card.addEventListener('focusin', () => this.markReadInPlace(item));

    const head = card.createDiv({ cls: 'grimoire-inbox-card-head' });
    const glyph = head.createSpan({ cls: 'grimoire-inbox-glyph' });
    setIcon(glyph, item.kind === 'task' ? 'square-check' : 'message-circle-question');
    markDecorative(glyph);
    head.createDiv({ cls: 'grimoire-inbox-question', text: item.question, attr: { id: questionId } });

    if (item.detail) {
      const detail = card.createDiv({ cls: 'grimoire-inbox-detail' });
      this.deps.renderMarkdown(item.detail, detail);
    }
    if (item.links && item.links.length > 0) {
      const links = card.createDiv({ cls: 'grimoire-inbox-links' });
      for (const link of item.links) {
        if (this.deps.linkExists(link)) {
          const button = links.createEl('button', { cls: 'grimoire-inbox-link', text: link, attr: { type: 'button' } });
          button.addEventListener('click', () => this.deps.openLink(link));
        } else {
          // The link was true when written; a path that moved is shown, not hidden.
          links.createSpan({ cls: 'grimoire-inbox-link is-unresolved', text: link });
        }
      }
    }

    this.renderClarifications(card, item);

    const options = item.kind === 'decision' ? (item.options ?? []) : [];
    let choiceButtons: HTMLButtonElement[] = [];
    if (options.length > 0) {
      const group = card.createDiv({
        cls: 'grimoire-inbox-opts',
        attr: { role: 'radiogroup', 'aria-labelledby': questionId },
      });
      const focusIndex = Math.max(0, options.findIndex(option => option.id === draft.optionId));
      choiceButtons = options.map((option, index) => {
        const chosen = option.id === draft.optionId;
        const button = group.createEl('button', {
          cls: 'grimoire-inbox-opt',
          attr: {
            type: 'button',
            role: 'radio',
            'aria-checked': String(chosen),
            tabindex: index === focusIndex ? '0' : '-1',
            'data-option-id': option.id,
          },
        });
        button.toggleClass('is-selected', chosen);
        if (index < MAX_KEYED_CHOICES) {
          button.createSpan({ cls: 'grimoire-inbox-opt-key', text: String(index + 1) });
        }
        const words = button.createSpan({ cls: 'grimoire-inbox-opt-words' });
        words.createSpan({ cls: 'grimoire-inbox-opt-label', text: option.label });
        if (option.recommended) {
          words.createSpan({ cls: 'grimoire-inbox-opt-recommended', text: t('chat.ui.inbox.recommended') });
        }
        if (option.description) {
          words.createSpan({ cls: 'grimoire-inbox-opt-desc', text: option.description });
        }
        // Choosing never sends: sending is the explicit action below (§5.3).
        button.addEventListener('click', () => this.choose(item, index, choiceButtons));
        return button;
      });
    }

    const takesText = item.kind === 'task' || item.allowFreeform;
    let textarea: HTMLTextAreaElement | null = null;
    if (takesText) {
      const fieldId = `${this.idPrefix}-text-${item.id}`;
      const labelKey = item.kind === 'task'
        ? 'chat.ui.inbox.noteLabel'
        : options.length > 0 ? 'chat.ui.inbox.freeformLabel' : 'chat.ui.inbox.answerLabel';
      card.createEl('label', { cls: 'grimoire-inbox-field-label', text: t(labelKey), attr: { for: fieldId } });
      textarea = card.createEl('textarea', { cls: 'grimoire-inbox-field', attr: { id: fieldId, rows: '2' } });
      textarea.value = draft.text;
      const field = textarea;
      field.addEventListener('input', () => {
        draft.text = field.value;
      });
    }

    const error = this.errors.get(item.id);
    if (error) card.createDiv({ cls: 'grimoire-inbox-error', text: error, attr: { role: 'alert' } });

    const actions = card.createDiv({ cls: 'grimoire-inbox-actions' });
    const sending = this.sendingId === item.id;
    const send = actions.createEl('button', {
      cls: 'grimoire-primary-action',
      text: t(item.kind === 'task' ? 'chat.ui.inbox.markDone' : 'chat.ui.inbox.send'),
      attr: { type: 'button' },
    });
    send.disabled = sending;
    send.addEventListener('click', () => void this.send(item));
    const dismiss = actions.createEl('button', {
      cls: 'grimoire-inbox-dismiss',
      text: t('chat.ui.inbox.dismiss'),
      attr: { type: 'button' },
    });
    dismiss.disabled = sending;
    dismiss.addEventListener('click', () => void this.dismiss(item));
    // Plain, like Not needed: asking answers nothing, and the item stays open (§6.7).
    const askBack = actions.createEl('button', {
      cls: 'grimoire-inbox-ask-back',
      text: t('chat.ui.inbox.askBack'),
      attr: {
        type: 'button',
        'aria-expanded': String(draft.asking === true),
        'aria-label': t('chat.ui.inbox.askBackLabel', { thread: item.origin.threadTitle }),
      },
    });
    askBack.disabled = sending;
    askBack.addEventListener('click', () => this.toggleAsk(item, !draft.asking));
    if (draft.asking) this.renderAsk(card, item, draft);

    // In the field Enter is a new line and Mod+Enter sends, so the hints say so
    // while it has focus.
    const hints = card.createDiv({ cls: 'grimoire-inbox-hints' });
    const keyHints = t(item.kind === 'task' ? 'chat.ui.inbox.keymapTask' : 'chat.ui.inbox.keymap');
    const fieldHints = t(item.kind === 'task' ? 'chat.ui.inbox.keymapFieldTask' : 'chat.ui.inbox.keymapField', {
      mod: Platform.isMacOS ? '⌘' : 'Ctrl+',
    });
    const askHints = t('chat.ui.inbox.keymapAsk', { mod: Platform.isMacOS ? '⌘' : 'Ctrl+' });
    const askField = card.querySelector<HTMLTextAreaElement>('textarea.grimoire-inbox-ask-field');
    const showHints = (): void => {
      const active = card.ownerDocument.activeElement;
      hints.setText(textarea && active === textarea ? fieldHints : askField && active === askField ? askHints : keyHints);
    };
    showHints();
    for (const field of [textarea, askField]) {
      field?.addEventListener('focus', showHints);
      field?.addEventListener('blur', showHints);
    }

    card.addEventListener('keydown', event => this.onCardKey(event, item, choiceButtons, textarea));
  }

  private choose(item: InboxItem, index: number, buttons: readonly HTMLButtonElement[]): void {
    const option = item.options?.[index];
    if (!option) return;
    this.draftOf(item.id).optionId = option.id;
    this.errors.delete(item.id);
    buttons.forEach((button, at) => {
      const chosen = at === index;
      button.setAttribute('aria-checked', String(chosen));
      button.setAttribute('tabindex', chosen ? '0' : '-1');
      button.toggleClass('is-selected', chosen);
    });
    buttons[index]?.focus();
  }

  private onCardKey(
    event: KeyboardEvent,
    item: InboxItem,
    choices: readonly HTMLButtonElement[],
    textarea: HTMLTextAreaElement | null,
  ): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      this.collapse(item.id);
      return;
    }
    const target = event.target as HTMLElement | null;
    if (textarea && target === textarea) {
      // The field keeps Enter and digits as text; Mod+Enter sends from it.
      if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        void this.send(item);
      }
      return;
    }
    const at = choices.findIndex(choice => choice === target);
    if (/^[1-6]$/.test(event.key) && choices.length > 0) {
      const index = Number(event.key) - 1;
      if (index < choices.length) {
        event.preventDefault();
        this.choose(item, index, choices);
      }
      return;
    }
    if ((event.key === 'ArrowDown' || event.key === 'ArrowUp') && at >= 0) {
      event.preventDefault();
      const step = event.key === 'ArrowDown' ? 1 : -1;
      this.choose(item, (at + step + choices.length) % choices.length, choices);
      return;
    }
    // Enter on a choice sends it; on the other buttons it is their own press.
    if (event.key === 'Enter' && (at >= 0 || target?.classList.contains('grimoire-inbox-card'))) {
      event.preventDefault();
      if (at >= 0) this.choose(item, at, choices);
      void this.send(item);
    }
  }

  /**
   * The open row after this one, in the order drawn: where focus goes after
   * answering. Only rows below count; after the last one focus goes to the
   * heading rather than jumping back to the top.
   */
  private nextOpenId(id: string): string | null {
    const ids = [...this.deps.rootEl.querySelectorAll<HTMLElement>('.grimoire-inbox-row')]
      .filter(row => row.querySelector('button.grimoire-inbox-row-header'))
      .map(row => row.getAttribute('data-item-id'));
    const at = ids.indexOf(id);
    if (at < 0) return null;
    return ids.slice(at + 1).find((candidate): candidate is string => !!candidate && candidate !== id) ?? null;
  }

  /** Where focus is inside the body, in terms that survive a redraw. */
  private captureFocus(): FocusSpot | null {
    // Compared by tag, not `instanceof`: a popout window has its own HTMLElement.
    const active = this.deps.rootEl.ownerDocument.activeElement as HTMLElement | null;
    if (!active || !this.bodyEl.contains(active)) return null;
    const row = active.closest<HTMLElement>('.grimoire-inbox-row');
    const itemId = row?.getAttribute('data-item-id') ?? null;
    const isField = active.tagName === 'TEXTAREA';
    let control: FocusControl = 'other';
    let key: string | null = null;
    if (isField) control = active.classList.contains('grimoire-inbox-ask-field') ? 'askField' : 'field';
    else if (active.matches('button.grimoire-inbox-opt')) {
      control = 'option';
      key = active.getAttribute('data-option-id');
    } else if (active.matches('button.grimoire-inbox-link')) {
      control = 'link';
      key = active.textContent;
    } else if (active.matches('button.grimoire-inbox-row-header')) control = 'header';
    else if (active.matches('button.grimoire-primary-action')) control = 'send';
    else if (active.matches('button.grimoire-inbox-dismiss')) control = 'dismiss';
    else if (active.matches('button.grimoire-inbox-retry')) control = 'retry';
    else if (active.matches('button.grimoire-inbox-send-now')) control = 'sendNow';
    else if (active.matches('button.grimoire-inbox-send-held')) {
      control = 'sendHeld';
      key = active.closest('.grimoire-inbox-held')?.getAttribute('data-conversation-id') ?? null;
    }
    else if (active.matches('button.grimoire-inbox-ask-back')) control = 'askBack';
    else if (active.matches('button.grimoire-inbox-ask-send')) control = 'askSend';
    else if (active.matches('button.grimoire-inbox-ask-cancel')) control = 'askCancel';
    else if (active.matches('button.grimoire-inbox-toggle')) control = 'toggle';
    else if (active.matches('button.grimoire-inbox-problems-dismiss')) control = 'problems';
    else if (active.matches('button.grimoire-inbox-connection-reconnect')) control = 'reconnect';
    else if (active.matches('button.grimoire-inbox-connection-switch-local')) control = 'switchLocal';
    else if (active.matches('button.grimoire-inbox-switched-dismiss')) control = 'switchedDismiss';
    const field = active as HTMLTextAreaElement;
    return {
      itemId,
      control,
      key,
      selection: isField
        ? { start: field.selectionStart, end: field.selectionEnd, direction: field.selectionDirection }
        : null,
    };
  }

  /**
   * Puts focus back where it was before a redraw (§5.4: never left on <body>).
   * When that control is gone, the heading takes it.
   */
  private restoreFocus(spot: FocusSpot): void {
    const target = this.findFocusTarget(spot) ?? this.headingEl;
    target.focus();
    if (spot.selection && target.tagName === 'TEXTAREA') {
      (target as HTMLTextAreaElement)
        .setSelectionRange(spot.selection.start, spot.selection.end, spot.selection.direction);
    }
  }

  private findFocusTarget(spot: FocusSpot): HTMLElement | null {
    const scope: HTMLElement | null = spot.itemId ? this.rowEl(spot.itemId) : this.bodyEl;
    if (!scope) return null;
    let found: HTMLElement | null = null;
    switch (spot.control) {
      case 'field': found = scope.querySelector(ANSWER_FIELD); break;
      case 'askField': found = scope.querySelector('textarea.grimoire-inbox-ask-field'); break;
      case 'askBack': found = scope.querySelector('button.grimoire-inbox-ask-back'); break;
      case 'askSend': found = scope.querySelector('button.grimoire-inbox-ask-send'); break;
      case 'askCancel': found = scope.querySelector('button.grimoire-inbox-ask-cancel'); break;
      case 'option':
        found = [...scope.querySelectorAll<HTMLElement>('button.grimoire-inbox-opt')]
          .find(button => button.getAttribute('data-option-id') === spot.key) ?? null;
        break;
      case 'link':
        found = [...scope.querySelectorAll<HTMLElement>('button.grimoire-inbox-link')]
          .find(button => button.textContent === spot.key) ?? null;
        break;
      case 'header': found = scope.querySelector('button.grimoire-inbox-row-header'); break;
      case 'send': found = scope.querySelector('button.grimoire-primary-action'); break;
      case 'dismiss': found = scope.querySelector('button.grimoire-inbox-dismiss'); break;
      case 'retry': found = scope.querySelector('button.grimoire-inbox-retry'); break;
      case 'sendNow': found = scope.querySelector('button.grimoire-inbox-send-now'); break;
      case 'sendHeld':
        found = [...scope.querySelectorAll<HTMLElement>('.grimoire-inbox-held')]
          .find(line => line.getAttribute('data-conversation-id') === spot.key)
          ?.querySelector<HTMLElement>('button.grimoire-inbox-send-held') ?? null;
        break;
      case 'toggle': found = scope.querySelector('button.grimoire-inbox-toggle'); break;
      case 'problems': found = scope.querySelector('button.grimoire-inbox-problems-dismiss'); break;
      case 'reconnect': found = scope.querySelector('button.grimoire-inbox-connection-reconnect'); break;
      case 'switchLocal': found = scope.querySelector('button.grimoire-inbox-connection-switch-local'); break;
      case 'switchedDismiss': found = scope.querySelector('button.grimoire-inbox-switched-dismiss'); break;
      case 'other': found = null; break;
    }
    if (found && !(found as HTMLButtonElement).disabled) return found;
    // The row is still here but the control is not (a link, a card now closed): its header.
    return spot.itemId ? scope.querySelector<HTMLElement>('button.grimoire-inbox-row-header') : null;
  }

  /**
   * The talk about the item so far (§6.7): the person's questions in plain
   * text, the thread's explanations as markdown, as `detail` is.
   */
  private renderClarifications(card: HTMLElement, item: InboxItem): void {
    const said = item.clarifications ?? [];
    if (said.length === 0) return;
    const list = card.createDiv({ cls: 'grimoire-inbox-clarifications' });
    for (const entry of said) {
      const line = list.createDiv({ cls: 'grimoire-inbox-clarification', attr: { 'data-by': entry.by } });
      line.createDiv({
        cls: 'grimoire-inbox-clarification-who',
        text: entry.by === 'thread'
          ? t('chat.ui.inbox.clarificationThread', { thread: item.origin.threadTitle })
          : t('chat.ui.inbox.clarificationPerson'),
      });
      const words = line.createDiv({ cls: 'grimoire-inbox-clarification-text' });
      if (entry.by === 'thread') this.deps.renderMarkdown(entry.text, words);
      else words.setText(entry.text);
    }
  }

  /** The question-back field: a label, the field, Send question and Cancel, both plain (§6.7). */
  private renderAsk(card: HTMLElement, item: InboxItem, draft: Draft): void {
    const form = card.createDiv({ cls: 'grimoire-inbox-ask' });
    const fieldId = `${this.idPrefix}-ask-${item.id}`;
    form.createEl('label', {
      cls: 'grimoire-inbox-field-label',
      text: t('chat.ui.inbox.askLabel', { thread: item.origin.threadTitle }),
      attr: { for: fieldId },
    });
    const field = form.createEl('textarea', {
      cls: 'grimoire-inbox-field grimoire-inbox-ask-field',
      attr: { id: fieldId, rows: '2' },
    });
    field.value = draft.askText ?? '';
    field.addEventListener('input', () => { draft.askText = field.value; });
    // The field keeps its keys: digits, Enter and Escape are not the card's.
    field.addEventListener('keydown', event => {
      event.stopPropagation();
      if (event.key === 'Escape') {
        event.preventDefault();
        this.toggleAsk(item, false);
      } else if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
        event.preventDefault();
        void this.ask(item);
      }
    });
    const error = this.askErrors.get(item.id);
    if (error) form.createDiv({ cls: 'grimoire-inbox-error', text: error, attr: { role: 'alert' } });
    const buttons = form.createDiv({ cls: 'grimoire-inbox-actions' });
    const asking = this.askingId === item.id;
    const send = buttons.createEl('button', {
      cls: 'grimoire-inbox-ask-send',
      text: t('chat.ui.inbox.askSend'),
      attr: { type: 'button' },
    });
    send.disabled = asking;
    send.addEventListener('click', () => void this.ask(item));
    const cancel = buttons.createEl('button', {
      cls: 'grimoire-inbox-ask-cancel',
      text: t('chat.ui.inbox.askCancel'),
      attr: { type: 'button' },
    });
    cancel.disabled = asking;
    cancel.addEventListener('click', () => this.toggleAsk(item, false));
  }

  private toggleAsk(item: InboxItem, open: boolean): void {
    const draft = this.draftOf(item.id);
    draft.asking = open;
    this.askErrors.delete(item.id);
    this.update();
    const row = this.rowEl(item.id);
    const target = open
      ? row?.querySelector<HTMLElement>('textarea.grimoire-inbox-ask-field')
      : row?.querySelector<HTMLElement>('button.grimoire-inbox-ask-back');
    target?.focus();
  }

  /** Sends the question; the item stays open and the card with it. */
  private async ask(item: InboxItem): Promise<void> {
    if (this.askingId) return;
    const draft = this.draftOf(item.id);
    const question = (draft.askText ?? '').trim();
    if (!question) {
      this.askErrors.set(item.id, t('chat.ui.inbox.askFailed', { reason: t('chat.ui.inbox.askError.invalid') }));
      this.update();
      this.rowEl(item.id)?.querySelector<HTMLElement>('textarea.grimoire-inbox-ask-field')?.focus();
      return;
    }
    this.askingId = item.id;
    this.askErrors.delete(item.id);
    this.update();
    let result: InboxActionResult;
    try {
      result = await this.deps.askBack(item.id, question);
    } catch (error) {
      result = { ok: false, message: error instanceof Error ? error.message : String(error) };
    }
    this.askingId = null;
    if (!result.ok) {
      this.askErrors.set(item.id, t('chat.ui.inbox.askFailed', { reason: result.message }));
      this.update();
      this.rowEl(item.id)?.querySelector<HTMLElement>('textarea.grimoire-inbox-ask-field')?.focus();
      return;
    }
    draft.askText = '';
    this.toggleAsk(item, false);
  }

  private async send(item: InboxItem): Promise<void> {
    if (this.sendingId) return;
    const draft = this.draftOf(item.id);
    const text = draft.text.trim();
    const answer = {
      ...(draft.optionId ? { optionId: draft.optionId } : {}),
      ...(text ? { text } : {}),
    };
    if (item.kind === 'decision' && !answer.optionId && !answer.text) {
      this.errors.set(item.id, t('chat.ui.inbox.needAnswer'));
      this.update();
      this.focusFirstControl(item.id);
      return;
    }
    await this.settle(item, () => this.deps.answer(item.id, answer));
  }

  private async dismiss(item: InboxItem): Promise<void> {
    if (this.sendingId) return;
    await this.settle(item, () => this.deps.dismiss(item.id));
  }

  private async settle(item: InboxItem, act: () => Promise<InboxActionResult>): Promise<void> {
    const next = this.nextOpenId(item.id);
    this.sendingId = item.id;
    this.errors.delete(item.id);
    this.update();
    let result: InboxActionResult;
    try {
      result = await act();
    } catch (error) {
      result = { ok: false, message: error instanceof Error ? error.message : String(error) };
    }
    this.sendingId = null;
    if (!result.ok) {
      this.errors.set(item.id, t('chat.ui.inbox.saveFailed', { message: result.message }));
      this.update();
      this.focusFirstControl(item.id);
      return;
    }
    this.drafts.delete(item.id);
    if (this.expandedId === item.id) this.expandedId = null;
    this.update();
    const target = next ? this.rowHeader(next) : null;
    (target ?? this.headingEl).focus();
  }
}
