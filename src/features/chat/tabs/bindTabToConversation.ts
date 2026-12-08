/** The part of a chat tab binding needs. `TabData` fits it. */
export interface BindableTab {
  readonly state: { readonly currentConversationId: string | null };
  readonly controllers: {
    readonly conversationController: { switchTo(id: string): Promise<void> } | null;
  };
}

export type BindOutcome = { readonly ok: true } | { readonly ok: false; readonly error?: unknown };

/**
 * Loads the conversation into a tab that holds its id but has not read it,
 * without showing the tab or taking the focus.
 *
 * A tab opened without the focus — resumed by an inbox delivery, or restored
 * at start and never shown — has not loaded its conversation, and a message
 * sent from it would not continue the provider's session: it goes out with no
 * session and is recorded under a new conversation. Showing the tab is what
 * loads it; this does the loading without showing it. Anything that sends into
 * a tab the person has not opened binds it first (`docs/inbox-design.md` §6.2).
 */
export async function bindTabToConversation(tab: BindableTab, conversationId: string): Promise<BindOutcome> {
  if (tab.state.currentConversationId === conversationId) return { ok: true };
  try {
    await tab.controllers.conversationController?.switchTo(conversationId);
  } catch (error) {
    return { ok: false, error };
  }
  return tab.state.currentConversationId === conversationId ? { ok: true } : { ok: false };
}
