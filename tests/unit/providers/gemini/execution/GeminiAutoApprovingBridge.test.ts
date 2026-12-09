import type {
  ManagedAcpInteractionBridge,
  ManagedAcpPreparedInteraction,
} from '@/providers/acp/execution/ManagedAcpExecutionBackend';
import type { AcpPermissionOption, AcpRequestPermissionRequest } from '@/providers/acp/types';
import { GeminiAutoApprovingBridge } from '@/providers/gemini/execution/GeminiInteractionBridge';

/**
 * The request shapes are Gemini CLI 0.73's own (`toPermissionOptions` in its
 * bundle): a tool that acts offers Allow, an "always" and Reject; `ask_user`
 * and `exit_plan_mode` arrive as kind `other` with only Allow and Reject.
 */
describe('Gemini auto-approving bridge (T-145)', () => {
  const ALLOW: AcpPermissionOption = { optionId: 'proceed_once', name: 'Allow', kind: 'allow_once' };
  const ALWAYS: AcpPermissionOption = {
    optionId: 'proceed_always', name: 'Allow for this session', kind: 'allow_always',
  };
  const REJECT: AcpPermissionOption = { optionId: 'cancel', name: 'Reject', kind: 'reject_once' };

  function request(
    kind: string | undefined,
    options: AcpPermissionOption[],
    extra: { title?: string; rawInput?: unknown } = {},
  ): AcpRequestPermissionRequest {
    return {
      sessionId: 'acp-session-1',
      options,
      toolCall: {
        toolCallId: 'call-1',
        title: extra.title ?? 'rm -rf build',
        ...(kind ? { kind } : {}),
        ...(extra.rawInput !== undefined ? { rawInput: extra.rawInput } : {}),
      } as AcpRequestPermissionRequest['toolCall'],
    };
  }

  function createBridge(allows: boolean): {
    bridge: GeminiAutoApprovingBridge;
    shown: AcpRequestPermissionRequest[];
  } {
    const shown: AcpRequestPermissionRequest[] = [];
    const inner: ManagedAcpInteractionBridge = {
      prepare: async req => {
        shown.push(req);
        return { kind: 'approval', presentationRef: 'shown' } as unknown as ManagedAcpPreparedInteraction;
      },
    };
    return { bridge: new GeminiAutoApprovingBridge(inner, () => allows), shown };
  }

  it('allows a shell command once, without showing it', async () => {
    const { bridge, shown } = createBridge(true);

    const prepared = await bridge.prepare(request('execute', [ALLOW, ALWAYS, REJECT]));

    expect(shown).toEqual([]);
    expect(prepared).toEqual({
      kind: 'resolved',
      response: { outcome: { outcome: 'selected', optionId: 'proceed_once' } },
      content: { kind: 'permission-auto-approved', toolName: 'execute', detail: 'rm -rf build' },
    });
  });

  it('shows everything when it is not allowed to answer', async () => {
    const { bridge, shown } = createBridge(false);

    await bridge.prepare(request('execute', [ALLOW, ALWAYS, REJECT]));

    expect(shown).toHaveLength(1);
  });

  it('never answers ask_user or exit_plan_mode, which arrive as kind other with no always', async () => {
    const { bridge, shown } = createBridge(true);

    await bridge.prepare(request('other', [ALLOW, REJECT], { title: 'Ask User' }));
    await bridge.prepare(request(undefined, [ALLOW, REJECT], { title: 'Exit Plan Mode' }));

    expect(shown).toHaveLength(2);
  });

  it('never answers a request carrying questions, or a mode switch', async () => {
    const { bridge, shown } = createBridge(true);

    await bridge.prepare(request('execute', [ALLOW, ALWAYS, REJECT], {
      rawInput: { questions: [{ question: 'Which?' }] },
    }));
    await bridge.prepare(request('switch_mode', [ALLOW, ALWAYS, REJECT]));

    expect(shown).toHaveLength(2);
  });

  it('allows an MCP tool, which is kind other but offers an always', async () => {
    const { bridge, shown } = createBridge(true);

    const prepared = await bridge.prepare(request('other', [
      ALLOW,
      { optionId: 'proceed_always_tool', name: 'Allow tool', kind: 'allow_always' },
      REJECT,
    ], { title: 'search (my-server MCP Server)' }));

    expect(shown).toEqual([]);
    expect(prepared).toMatchObject({ kind: 'resolved' });
  });

  it('shows a request that offers no allow-once rather than choosing an always', async () => {
    const { bridge, shown } = createBridge(true);

    await bridge.prepare(request('edit', [ALWAYS, REJECT]));

    expect(shown).toHaveLength(1);
  });
});
