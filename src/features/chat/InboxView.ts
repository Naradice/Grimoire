import { ItemView, MarkdownRenderer, type WorkspaceLeaf } from 'obsidian';

import { getProjectLabel } from '../../core/context/projectScope';
import { providerCatalog } from '../../core/providers/ProviderCatalog';
import { VIEW_TYPE_GRIMOIRE_INBOX } from '../../core/types';
import { t } from '../../i18n/i18n';
import type GrimoirePlugin from '../../main';
import { type InboxActionResult, InboxPanel, type InboxPanelDeps } from './inbox/InboxPanel';
import { localDateString } from './inbox/registerInboxItem';

/**
 * The person's TODO list: what threads asked them, in the sidebar
 * (`docs/inbox-design.md` §5.1).
 *
 * Its source is the inbox store, not the tabs: an item outlives the tab that
 * asked it, so the view needs no chat open to draw a row.
 */
export class InboxView extends ItemView {
  private panel: InboxPanel | null = null;

  constructor(leaf: WorkspaceLeaf, private readonly plugin: GrimoirePlugin) {
    super(leaf);
  }

  getViewType(): string {
    return VIEW_TYPE_GRIMOIRE_INBOX;
  }

  getDisplayText(): string {
    return t('chat.ui.inbox.heading');
  }

  getIcon(): string {
    return 'inbox';
  }

  onOpen(): Promise<void> {
    const root = this.contentEl;
    root.empty();
    root.addClass('grimoire-inbox-view');
    const plugin = this.plugin;
    this.panel = new InboxPanel({
      rootEl: root.createDiv(),
      getEntries: () => plugin.inbox?.entries() ?? [],
      getProblems: () => plugin.inboxProblems,
      dismissProblems: () => plugin.dismissInboxProblems(),
      isReady: () => plugin.inbox?.isReady() ?? false,
      isEnabled: () => plugin.settings.humanInboxEnabled !== false,
      today: () => localDateString(),
      projectLabel: id => {
        const project = plugin.settings.contextEngine?.projectWorkspaces?.find(candidate => candidate.id === id);
        return project ? getProjectLabel(project) : undefined;
      },
      vaultLabel: () => t('chat.ui.projects.vault'),
      // Saved first, held: the answer is safe on the item before the thread is
      // looked for (§6.3). It goes when the thread has nothing open left, or
      // when the person sends it (§6.6).
      answer: async (id, answer) => thenSendIfAllAnswered(plugin, id, await settle(plugin.inbox?.answer(id, answer))),
      dismiss: async id => thenSendIfAllAnswered(plugin, id, await settle(plugin.inbox?.dismiss(id))),
      retry: id => {
        void plugin.deliverInboxItem(id);
        return Promise.resolve({ ok: true as const });
      },
      ...inboxSendActions(plugin),
      waitsInPausedQueue: id => plugin.inboxDelivery?.waitsInPausedQueue(id) ?? false,
      providerName: providerId => providerCatalog().displayNameOrId(providerId),
      openLink: link => void this.app.workspace.openLinkText(link, '', 'tab'),
      linkExists: link => this.app.metadataCache.getFirstLinkpathDest(link.split('#')[0] ?? link, '') !== null,
      renderMarkdown: (markdown, el) => {
        void MarkdownRenderer.render(this.app, markdown, el, '', this);
      },
      seen: plugin.inboxSeen,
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
}

async function settle(
  pending: Promise<{ readonly ok: boolean; readonly message?: string }> | undefined,
): Promise<InboxActionResult> {
  if (!pending) return { ok: false, message: t('chat.ui.inbox.notReady') };
  const result = await pending;
  return result.ok ? { ok: true } : { ok: false, message: result.message ?? '' };
}

/**
 * After an answer is saved: when it was the thread's last open item, what is
 * held for the thread goes now, without holding the card open for it (§6.6).
 */
function thenSendIfAllAnswered(plugin: GrimoirePlugin, id: string, saved: InboxActionResult): InboxActionResult {
  const conversationId = plugin.inbox?.get(id)?.origin.conversationId;
  if (saved.ok && conversationId) void plugin.sendHeldInboxAnswersIfAllAnswered(conversationId);
  return saved;
}

/**
 * Send now and Send N (§6.6). Each resolves when its delivery does, so the
 * panel keeps the button disabled while the answer is on its way, and a
 * second click cannot start a second send.
 */
export function inboxSendActions(
  plugin: Pick<GrimoirePlugin, 'deliverInboxItem' | 'sendHeldInboxAnswers'>,
): Pick<InboxPanelDeps, 'sendNow' | 'sendHeld'> {
  return {
    sendNow: id => plugin.deliverInboxItem(id).then(() => ({ ok: true as const })),
    sendHeld: conversationId => plugin.sendHeldInboxAnswers(conversationId).then(() => ({ ok: true as const })),
  };
}

export function isInboxView(view: unknown): view is InboxView {
  return view instanceof InboxView;
}
