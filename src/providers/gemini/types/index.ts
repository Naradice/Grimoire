/**
 * What a Gemini conversation carries beside its session id.
 *
 * This provider writes no session paths and no database. But a session the
 * agent no longer has is replaced during a dispatch, and the tab that has to
 * say so is usually a later one; without somewhere to keep that, a reload would
 * show a conversation quietly continuing in a session that does not remember
 * it.
 */
export interface GeminiProviderState {
  /**
   * Set when a saved session failed to load and a fresh one was opened in its
   * place. Read back when the conversation is next bound, so the
   * session-restart notice survives the tab that learned it.
   */
  sessionDropped?: boolean;
  /**
   * The vault-relative project folder the session was opened in. The CLI loads a
   * session only from there; absent for one opened at the vault root.
   */
  sessionFolder?: string;
}

export function getGeminiState(
  providerState?: Record<string, unknown>,
): GeminiProviderState {
  return providerState ?? {};
}
