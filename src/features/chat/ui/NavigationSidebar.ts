import { setIcon } from 'obsidian';

import type { ChatMessage } from '../../../core/types';
import { t } from '../../../i18n/i18n';
import {
  cancelScheduledAnimationFrame,
  scheduleAnimationFrame,
  type ScheduledAnimationFrame,
} from '../../../utils/animationFrame';

/** Prompts the outline lists at first, and how many more each load adds. */
const DIRECTORY_PAGE = 30;

type DirectoryEntry = {
  title: string;
  /** The message's element, where it is drawn. */
  element: HTMLElement | null;
  messageId?: string;
};

/**
 * The conversation behind the column. The column draws only the end of a long
 * one, so the outline reads the messages and has an older one drawn on demand.
 */
export interface NavigationTranscript {
  messages(): readonly ChatMessage[];
  reveal(messageId: string): HTMLElement | null;
  revealAll(): void;
}

function toDirectoryTitle(text: string): string {
  const title = text.replace(/\s+/g, ' ').trim();
  return title.length > 90 ? `${title.slice(0, 89)}…` : title;
}

/**
 * The transcript's own controls: to the first message, to the thread outline,
 * to the latest.
 *
 * They sit in the panel switch row rather than floating over the column, which
 * is where they used to be — a rail of five translucent circles hovering at 16%
 * opacity over the text a reader was reading. Prev and next went with the
 * float: the outline reaches any message in one press and names it, which is
 * what stepping was for.
 */
export class NavigationSidebar {
  private readonly container: HTMLElement;
  private readonly topBtn: HTMLElement;
  private readonly directoryBtn: HTMLElement;
  private readonly bottomBtn: HTMLElement;
  private directoryPopover: HTMLElement | null = null;
  private directoryShown = DIRECTORY_PAGE;
  /** Index of the first prompt the open outline lists. */
  private directoryFirst = 0;
  private pendingVisibilityFrame: ScheduledAnimationFrame | null = null;
  private isVisible: boolean | null = null;
  private readonly scrollHandler = () => this.updateVisibility();
  private readonly outsideClickHandler = (event: MouseEvent) => {
    const target = event.target as Node | null;
    if (!target) return;
    if (this.container.contains(target) || this.directoryPopover?.contains(target)) return;
    this.closeDirectory();
  };

  constructor(
    private readonly parentEl: HTMLElement,
    private readonly scrollEl: HTMLElement,
    private readonly messageListEl: HTMLElement = scrollEl,
    private readonly onScrollBottom?: () => void,
    private readonly transcript?: NavigationTranscript,
  ) {
    this.container = this.parentEl.createDiv({ cls: 'grimoire-nav-sidebar' });
    this.topBtn = this.createButton(
      'grimoire-nav-btn-top',
      'arrow-up-to-line',
      t('chat.ui.navigation.scrollTop'),
    );
    this.directoryBtn = this.createButton(
      'grimoire-nav-btn-directory',
      'list',
      t('chat.ui.navigation.directory'),
    );
    this.directoryBtn.setAttribute('aria-haspopup', 'dialog');
    this.directoryBtn.setAttribute('aria-expanded', 'false');
    this.bottomBtn = this.createButton(
      'grimoire-nav-btn-bottom',
      'arrow-down-to-line',
      t('chat.ui.navigation.scrollBottom'),
    );

    this.setupEventListeners();
    this.applyVisibility();
  }

  private createButton(cls: string, icon: string, label: string): HTMLElement {
    const button = this.container.createDiv({ cls: `grimoire-nav-btn ${cls}` });
    button.setAttribute('role', 'button');
    button.setAttribute('tabindex', '0');
    button.setAttribute('aria-label', label);
    setIcon(button, icon);
    button.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      button.click();
    });
    return button;
  }

  private setupEventListeners(): void {
    this.scrollEl.addEventListener('scroll', this.scrollHandler, { passive: true });
    this.topBtn.addEventListener('click', () => {
      this.transcript?.revealAll();
      this.scrollTo(0);
    });
    this.bottomBtn.addEventListener('click', () => {
      if (this.onScrollBottom) {
        this.onScrollBottom();
        this.updateDirectoryActiveState();
        return;
      }
      this.scrollTo(this.scrollEl.scrollHeight);
    });
    this.directoryBtn.addEventListener('click', (event) => {
      event.stopPropagation();
      this.toggleDirectory();
    });
    this.parentEl.ownerDocument.addEventListener?.('click', this.outsideClickHandler);
  }

  updateVisibility(): void {
    if (this.pendingVisibilityFrame !== null) return;
    this.pendingVisibilityFrame = scheduleAnimationFrame(() => {
      this.pendingVisibilityFrame = null;
      this.applyVisibility();
    }, this.scrollEl.ownerDocument.defaultView ?? null);
  }

  private applyVisibility(): void {
    const isScrollable = this.scrollEl.scrollHeight > this.scrollEl.clientHeight + 50;
    if (!isScrollable) this.closeDirectory();
    if (isScrollable) this.updateDirectoryActiveState();
    if (this.isVisible === isScrollable) return;
    this.isVisible = isScrollable;
    this.container.classList.toggle('visible', isScrollable);
  }

  private toggleDirectory(): void {
    if (this.directoryPopover) {
      this.closeDirectory();
      return;
    }
    this.openDirectory();
  }

  private openDirectory(): void {
    const popover = this.parentEl.createDiv({ cls: 'grimoire-nav-directory' });
    popover.setAttribute('role', 'dialog');
    popover.createDiv({
      cls: 'grimoire-nav-directory-title',
      text: t('chat.ui.navigation.directory'),
    });
    const list = popover.createDiv({ cls: 'grimoire-nav-directory-list' });
    this.directoryPopover = popover;
    this.directoryShown = DIRECTORY_PAGE;
    this.renderDirectory(list);
    this.directoryBtn.setAttribute('aria-expanded', 'true');
    list.querySelector<HTMLElement>('.grimoire-nav-directory-item.is-active')
      ?.scrollIntoView?.({ block: 'nearest' });
  }

  private renderDirectory(list: HTMLElement): void {
    list.empty();
    const entries = this.getDirectoryEntries();
    if (entries.length === 0) {
      list.createDiv({
        cls: 'grimoire-nav-directory-empty',
        text: t('chat.ui.navigation.empty'),
      });
      return;
    }

    const activeIndex = this.getActiveDirectoryIndex(entries);
    // The latest ones, reaching further back only as far as where the reader is.
    this.directoryFirst = Math.max(0, Math.min(entries.length - this.directoryShown, activeIndex));

    if (this.directoryFirst > 0) {
      const more = list.createEl('button', {
        cls: 'grimoire-nav-directory-more',
        text: t('chat.ui.navigation.showEarlier', { count: this.directoryFirst }),
        attr: { type: 'button' },
      });
      more.addEventListener('click', (event) => {
        // The button goes with the redraw, so the click must not reach the
        // outside-click handler as a click on nothing.
        event.stopPropagation();
        const fromBottom = list.scrollHeight - list.scrollTop;
        this.directoryShown = entries.length - this.directoryFirst + DIRECTORY_PAGE;
        this.renderDirectory(list);
        list.scrollTop = list.scrollHeight - fromBottom;
      });
    }

    entries.slice(this.directoryFirst).forEach((entry, offset) => {
      const index = this.directoryFirst + offset;
      const item = list.createDiv({
        cls: 'grimoire-nav-directory-item',
      });
      const isActive = index === activeIndex;
      if (isActive) item.addClass('is-active');
      if (isActive) item.setAttribute('aria-current', 'location');
      item.setAttribute('aria-label', `${index + 1}. ${entry.title}`);
      item.createSpan({
        cls: 'grimoire-nav-directory-number',
        text: String(index + 1).padStart(2, '0'),
      });
      const label = item.createSpan({
        cls: 'grimoire-nav-directory-label',
        text: entry.title,
      });
      label.setAttribute('title', entry.title);
      item.setAttribute('role', 'button');
      item.setAttribute('tabindex', '0');
      const activate = () => {
        const element = entry.element
          ?? (entry.messageId ? this.transcript?.reveal(entry.messageId) : null);
        if (element) this.scrollToElement(element);
        this.closeDirectory();
      };
      item.addEventListener('click', activate);
      item.addEventListener('keydown', (event) => {
        if (event.key !== 'Enter' && event.key !== ' ') return;
        event.preventDefault();
        activate();
      });
    });
  }

  private closeDirectory(): void {
    this.directoryPopover?.remove();
    this.directoryPopover = null;
    this.directoryBtn?.setAttribute('aria-expanded', 'false');
  }

  private getDirectoryEntries(): DirectoryEntry[] {
    const drawn = Array.from(
      this.messageListEl.querySelectorAll<HTMLElement>('.grimoire-message-user'),
    );
    if (!this.transcript) {
      return drawn.map((element) => {
        const content = element.querySelector<HTMLElement>('.grimoire-message-content');
        return { element, title: toDirectoryTitle(content?.textContent ?? element.textContent ?? '') };
      }).filter((entry) => entry.title.length > 0);
    }

    const elements = new Map(drawn.map(element => [element.getAttribute('data-message-id'), element]));
    return this.transcript.messages()
      .filter(message => message.role === 'user' && !message.isInterrupt && !message.isRebuiltContext)
      .map(message => ({
        messageId: message.id,
        element: elements.get(message.id) ?? null,
        title: toDirectoryTitle(message.displayContent ?? message.content),
      }))
      .filter((entry) => entry.title.length > 0);
  }

  private getActiveDirectoryIndex(entries: DirectoryEntry[]): number {
    const viewportAnchor = this.scrollEl.scrollTop + 30;
    let activeIndex = 0;
    entries.forEach((entry, index) => {
      // Prompts not drawn are all above the ones that are.
      if (!entry.element || entry.element.offsetTop <= viewportAnchor) activeIndex = index;
    });
    return activeIndex;
  }

  private updateDirectoryActiveState(): void {
    if (!this.directoryPopover) return;
    const entries = this.getDirectoryEntries();
    const activeIndex = this.getActiveDirectoryIndex(entries);
    const items = Array.from(
      this.directoryPopover.querySelectorAll<HTMLElement>('.grimoire-nav-directory-item'),
    );
    items.forEach((item, offset) => {
      const isActive = this.directoryFirst + offset === activeIndex;
      item.classList.toggle('is-active', isActive);
      if (isActive) {
        item.setAttribute('aria-current', 'location');
      } else {
        item.removeAttribute('aria-current');
      }
    });
  }

  private scrollToElement(element: HTMLElement): void {
    this.scrollTo(Math.max(0, element.offsetTop - 10));
  }

  private scrollTo(top: number): void {
    this.scrollEl.scrollTo({ top, behavior: 'smooth' });
    this.updateDirectoryActiveState();
  }

  destroy(): void {
    if (this.pendingVisibilityFrame !== null) {
      cancelScheduledAnimationFrame(this.pendingVisibilityFrame);
      this.pendingVisibilityFrame = null;
    }
    this.closeDirectory();
    this.parentEl.ownerDocument.removeEventListener?.('click', this.outsideClickHandler);
    this.scrollEl.removeEventListener('scroll', this.scrollHandler);
    this.container.remove();
  }
}
