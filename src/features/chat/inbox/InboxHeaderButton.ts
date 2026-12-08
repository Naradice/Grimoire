import { setIcon } from 'obsidian';

import { t } from '../../../i18n/i18n';
import { asActivatable, markDecorative } from '../../../shared/components/activatable';

/**
 * The way into the inbox from the chat: a count of unanswered items on a
 * header button, hidden at zero (`docs/inbox-design.md` §5.2). Obsidian has no
 * badge for a sidebar tab, so this and the view's own headings are where the
 * count shows.
 */
export class InboxHeaderButton {
  readonly el: HTMLElement;
  private readonly countEl: HTMLElement;

  constructor(parent: HTMLElement, onOpen: () => void, before?: Element | null) {
    this.el = parent.createDiv({ cls: 'grimoire-header-btn grimoire-inbox-btn' });
    if (before) parent.insertBefore(this.el, before);
    const icon = this.el.createSpan({ cls: 'grimoire-inbox-btn-icon' });
    setIcon(icon, 'inbox');
    markDecorative(icon);
    this.countEl = this.el.createSpan({ cls: 'grimoire-inbox-btn-count' });
    asActivatable(this.el, { label: t('chat.ui.inbox.headerButton', { count: 0 }), onActivate: onOpen });
    this.update(0, true);
  }

  /**
   * Hidden while nothing waits, and while the inbox is turned off. Answers the
   * person has not sent yet are counted too, so they are not forgotten (§6.6).
   */
  update(count: number, enabled: boolean, held = 0): void {
    const total = count + held;
    this.el.hidden = !enabled || total === 0;
    this.countEl.textContent = String(total);
    this.el.setAttribute('aria-label', held > 0
      ? t('chat.ui.inbox.headerButtonHeld', { count, held })
      : t('chat.ui.inbox.headerButton', { count }));
  }
}
