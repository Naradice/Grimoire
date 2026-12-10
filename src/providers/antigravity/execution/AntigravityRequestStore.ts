import type { GrimoireToolCapabilities } from '../../../core/mcp/grimoireToolDefinitions';
import type { ImageAttachment } from '../../../core/types';

/**
 * What one Antigravity print request needs, held while the kernel carries a
 * reference to it.
 *
 * Only what the turn decided lives here — prompt and model. Everything ambient
 * at dispatch time (the resolved CLI path, the vault directory, the
 * environment, the permission mode) is read when the run is resolved, not
 * frozen when it was queued.
 */
export interface AntigravityRequest {
  readonly prompt: string;
  /** ACP carries history itself after the first native session is bound. */
  readonly acpPrompt?: string;
  readonly model: string | null;
  /** The project the conversation belongs to, if any. */
  readonly projectId?: string;
  /** Folders outside the vault this turn may work in. */
  readonly externalDirPaths?: readonly string[];
  /**
   * What the user attached, still in memory.
   *
   * Held rather than written here: the temp files these become are a dispatch
   * concern, like the CLI path and the environment, and a turn that is refused
   * before dispatch must not have left files behind for nobody to clean up.
   */
  readonly images?: readonly ImageAttachment[];
  /**
   * Which tab queued this turn.
   *
   * The attachments a turn writes are freed when *that tab* dispatches its
   * next turn, so the composition — which serves every tab — has to be told
   * whose they are. Without it a second tab's turn deletes the files a first
   * tab's `agy` is still reading, which no sequential test can see.
   */
  readonly owner: string;
  /** Grimoire tool capabilities (ask_human, start_thread, etc.) for this turn. */
  readonly capabilities?: GrimoireToolCapabilities;
  /** Stable identifier for the calling tab or conversation, preventing cross-tab tool crosstalk. */
  readonly scopeKey?: string;
  /**
   * Who registered the tools: the tab. Its close releases what it registered,
   * and nothing a later tab registered under the same key.
   */
  readonly scopeOwner?: string;
}

/** How many un-dispatched turns may accumulate before the oldest is dropped. */
const DEFAULT_LIMIT = 64;

/**
 * References the kernel can carry, and the requests behind them.
 *
 * `requestRef` is validated as a constrained identifier — 128 characters, no
 * whitespace — because core carries references, not provider payloads. So the
 * reference names the request and this store holds it; a prompt encoded into
 * the reference is refused by the registry before a run starts.
 *
 * In memory on purpose. A reference that outlived a restart would promise a
 * re-dispatch print mode cannot make, and D3 forbids relaunching an unknown
 * dispatch on its own. An unresolvable reference becomes
 * `pre-dispatch-rejected`, which is the honest answer.
 */
export class AntigravityRequestStore {
  private readonly pending = new Map<string, AntigravityRequest>();
  /** Why a turn was refused before dispatch, in words written for the person. */
  private readonly refusals = new Map<string, string>();

  constructor(
    private readonly nextReference: () => string,
    private readonly limit: number = DEFAULT_LIMIT,
  ) {}

  recordRefusal(reference: string, message: string): void {
    while (this.refusals.size >= this.limit) {
      const oldest = this.refusals.keys().next();
      if (oldest.done) {
        break;
      }
      this.refusals.delete(oldest.value);
    }
    this.refusals.set(reference, message);
  }

  /** Read once, by the terminal that follows the refusal. */
  refusalFor(reference: string | undefined): string | undefined {
    if (reference === undefined) return undefined;
    const message = this.refusals.get(reference);
    this.refusals.delete(reference);
    return message;
  }

  /** Holds a request and returns the reference the kernel will carry. */
  reference(request: AntigravityRequest): string {
    // Bounded because a turn rejected before dispatch never comes back for its
    // request, and an unbounded map of prompts is a memory leak made of the
    // most sensitive thing this provider handles.
    while (this.pending.size >= this.limit) {
      const oldest = this.pending.keys().next();
      if (oldest.done) {
        break;
      }
      this.pending.delete(oldest.value);
    }
    const reference = this.nextReference();
    this.pending.set(reference, request);
    return reference;
  }

  /**
   * Takes the request back, once.
   *
   * Removed on resolve rather than kept: a run dispatches once, and holding the
   * prompt after that is retention nobody asked for.
   */
  resolve(reference: string): AntigravityRequest {
    const request = this.pending.get(reference);
    if (!request) {
      throw new Error('Antigravity request reference is unknown.');
    }
    this.pending.delete(reference);
    return request;
  }

  /** Test and diagnostic view of how many requests are still waiting. */
  get pendingCount(): number {
    return this.pending.size;
  }
}
