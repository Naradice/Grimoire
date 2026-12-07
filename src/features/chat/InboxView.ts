import { ItemView, MarkdownRenderer, type WorkspaceLeaf } from 'obsidian';

import { getProjectLabel } from '../../core/context/projectScope';
import { VIEW_TYPE_GRIMOIRE_INBOX } from '../../core/types';
import { t } from '../../i18n/i18n';
import type GrimoirePlugin from '../../main';
import { type InboxActionResult, InboxPanel } from './inbox/InboxPanel';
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
      answer: (id, answer) => settle(plugin.inbox?.answer(id, answer)),
      dismiss: id => settle(plugin.inbox?.dismiss(id)),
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

export function isInboxView(view: unknown): view is InboxView {
  return view instanceof InboxView;
}
