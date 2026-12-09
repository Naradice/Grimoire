import { AcpApprovalPresenter } from '@/providers/acp/execution/AcpApprovalPresenter';
import type { AcpContentPayload } from '@/providers/acp/execution/AcpContentPayload';
import {
  AcpPermissionBridge,
} from '@/providers/acp/execution/AcpPermissionBridge';
import type {
  ManagedAcpInteractionBridge,
  ManagedAcpPreparedInteraction,
  ManagedAcpResolvedPermission,
} from '@/providers/acp/execution/ManagedAcpExecutionBackend';
import type { AcpRequestPermissionRequest } from '@/providers/acp/types';
import { buildGeminiPermissionPresentation } from '@/providers/gemini/execution/GeminiPermissionPresentation';


/**
 * Gemini's permission requests, as interactions the kernel can carry.
 *
 * The bridge is shared with every managed-ACP provider; what is Gemini's is the
 * sentence a person reads, which names whatever tool the title carries rather
 * than switching on a vocabulary of ids this provider has never been observed
 * to send.
 */
export class GeminiInteractionBridge extends AcpPermissionBridge {
  constructor(nextPresentationRef?: () => string) {
    super(
      (request, input) => buildGeminiPermissionPresentation(
        request.toolCall.title,
        request.toolCall.kind,
        input,
        request.toolCall.locations,
      ),
      ...(nextPresentationRef ? [nextPresentationRef] as const : [] as const),
    );
  }
}

/** How an opened Gemini approval reaches the surface. */
export class GeminiInteractionPresenter extends AcpApprovalPresenter {}


/**
 * The opt-in that lets Auto-approve allow Gemini's permission requests without
 * showing them, in front of the bridge that shows them.
 *
 * In front rather than inside: the bridge's `prepare` answers with an
 * interaction to open, which every other managed-ACP provider relies on, and
 * the backend accepts a resolved answer from whatever bridge it was given.
 *
 * **Allowed once, never always.** The `allow_once` option is what is chosen, so
 * no rule is written into Gemini's settings and turning the setting off is the
 * whole of undoing it. A request that offers no `allow_once` is shown.
 *
 * **Never a question.** Gemini CLI sends its `ask_user` and `exit_plan_mode`
 * tools through the same `session/request_permission` as a shell command — kind
 * `other`, and only Allow and Reject offered, where every tool that acts offers
 * an "always" as well. A request shaped like that is the person's to answer and
 * is shown, as is a mode switch. The cost is that an MCP tool in a Gemini set
 * up to never offer "always" is shown too, which is the safe way to be wrong.
 */
export class GeminiAutoApprovingBridge implements ManagedAcpInteractionBridge {
  constructor(
    private readonly inner: ManagedAcpInteractionBridge,
    /** Whether this session's requests may be allowed without being shown. */
    private readonly allows: (sessionId: string) => boolean,
  ) {}

  async prepare(
    request: AcpRequestPermissionRequest,
  ): Promise<ManagedAcpPreparedInteraction | ManagedAcpResolvedPermission> {
    const allowOnce = this.allows(request.sessionId) && !isPersonsDecision(request)
      ? request.options.find(option => option.kind === 'allow_once')
      : undefined;
    if (!allowOnce) {
      return this.inner.prepare(request);
    }
    const title = request.toolCall.title?.trim();
    const content: AcpContentPayload = {
      kind: 'permission-auto-approved',
      toolName: request.toolCall.kind?.trim() || 'tool',
      ...(title ? { detail: title } : {}),
    };
    return {
      kind: 'resolved',
      response: { outcome: { outcome: 'selected', optionId: allowOnce.optionId } },
      content,
    };
  }
}

/** A request that asks the person something rather than for leave to act. */
function isPersonsDecision(request: AcpRequestPermissionRequest): boolean {
  const kind = request.toolCall.kind?.trim() || 'other';
  if (kind === 'switch_mode') {
    return true;
  }
  const rawInput = request.toolCall.rawInput;
  if (rawInput && typeof rawInput === 'object'
    && Array.isArray((rawInput as { questions?: unknown }).questions)) {
    return true;
  }
  const offersAlways = request.options.some(option => option.kind === 'allow_always');
  return !offersAlways && (kind === 'other' || kind === 'think');
}
