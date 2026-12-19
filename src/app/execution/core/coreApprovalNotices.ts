/** A run Core began that is waiting for a person to allow something. */
export interface CoreWaitingApproval {
  readonly threadId: string;
  readonly questionId: string;
}

export interface ApprovalNoticeSurface<T> {
  /** The conversation whose thread this is, with what to call it. */
  conversationFor(threadId: string): { id: string; title: string } | null;
  /** Whether that conversation is the one in front of the person, where its card needs no notice. */
  isInFront(conversationId: string): boolean;
  /** Gives the conversation a tab, without bringing it forward, so its card is drawn. */
  open(conversationId: string): Promise<void>;
  /** Says so; `reveal` takes the person to the card. */
  notify(title: string, reveal: () => void): T;
  dismiss(notice: T): void;
  reveal(conversationId: string): void;
}

/**
 * Tells the person once about each approval Core's own runs wait on, and takes the notice away when the
 * wait ends. The card itself is the chat's: this only leads there.
 */
export class CoreApprovalNotices<T> {
  private readonly told = new Map<string, T | null>();

  constructor(private readonly surface: ApprovalNoticeSurface<T>) {}

  async update(waiting: readonly CoreWaitingApproval[]): Promise<void> {
    const open = new Set(waiting.map(approval => approval.questionId));
    for (const [id, notice] of this.told) {
      if (open.has(id)) continue;
      if (notice !== null) this.surface.dismiss(notice);
      this.told.delete(id);
    }
    for (const approval of waiting) {
      if (this.told.has(approval.questionId)) continue;
      const conversation = this.surface.conversationFor(approval.threadId);
      if (!conversation) continue;
      this.told.set(approval.questionId, null);
      const inFront = this.surface.isInFront(conversation.id);
      await this.surface.open(conversation.id);
      if (!inFront) {
        this.told.set(approval.questionId, this.surface.notify(
          conversation.title, () => this.surface.reveal(conversation.id),
        ));
      }
    }
  }
}
