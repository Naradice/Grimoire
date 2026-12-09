import type { InboxOrigin } from '@/core/inbox/types';
import { validateAskHumanArgs } from '@/core/inbox/validation';
import {
  validateWordstationBaseUrl,
  WordstationHttpClient,
} from '@/core/inbox/wordstationClient';
import {
  buildWordstationCreateItemPayload,
  deriveSourceKey,
  formatWordstationChildStatus,
  mapGrimoireErrorCodeToWordstation,
  mapVaultLinkToWordstation,
  mapWordstationErrorCodeToGrimoire,
  mapWordstationItemToInboxItem,
  redactWordstationSecret,
  type WordstationItem,
} from '@/core/inbox/wordstationProtocol';

const TODAY = '2026-12-09';

const ORIGIN: InboxOrigin = {
  conversationId: 'conv-dev-1',
  providerId: 'claude',
  projectId: 'proj-ws',
  threadTitle: 'Developer · T-005',
  roleNotePath: 'Development/roles/dev.md',
  parentConversationId: 'conv-pm-1',
};

describe('wordstationProtocol', () => {
  it('maps vault links with and without headings to obsidian://open URLs', () => {
    expect(mapVaultLinkToWordstation('Development/tools/wordstation/status.md', 'notebooks')).toEqual({
      kind: 'obsidian-note',
      label: 'status.md',
      href: 'obsidian://open?vault=notebooks&file=Development%2Ftools%2Fwordstation%2Fstatus.md',
      vault: 'notebooks',
      file: 'Development/tools/wordstation/status.md',
    });

    expect(mapVaultLinkToWordstation('Notes/Spec.md#Section 1', 'my vault')).toEqual({
      kind: 'obsidian-note',
      label: 'Spec.md#Section 1',
      href: 'obsidian://open?vault=my%20vault&file=Notes%2FSpec.md&heading=Section%201',
      vault: 'my vault',
      file: 'Notes/Spec.md',
      heading: 'Section 1',
    });
  });

  it('builds a strict wordstation POST /api/v1/items payload from ask_human args', () => {
    const validated = validateAskHumanArgs({
      kind: 'decision',
      title: 'Auth mode',
      question: 'Use tailscale serve HTTPS?',
      detail: 'Plain HTTP restricts Secure Cookie.',
      options: [
        { label: 'Use HTTPS', description: 'Recommended', recommended: true },
        { label: 'Local only' },
      ],
      allowFreeform: true,
      links: ['Development/spec.md#Auth'],
      due: '2026-12-10',
    }, TODAY);
    expect(validated.ok).toBe(true);
    if (!validated.ok) return;

    const sourceKey = deriveSourceKey(ORIGIN.conversationId, validated.value.question);
    const payload = buildWordstationCreateItemPayload(validated.value, ORIGIN, sourceKey, 'notebooks');

    expect(payload).toEqual({
      type: 'decision',
      title: 'Auth mode',
      question: 'Use tailscale serve HTTPS?',
      detail: 'Plain HTTP restricts Secure Cookie.',
      links: [{
        kind: 'obsidian-note',
        label: 'spec.md#Auth',
        href: 'obsidian://open?vault=notebooks&file=Development%2Fspec.md&heading=Auth',
        vault: 'notebooks',
        file: 'Development/spec.md',
        heading: 'Auth',
      }],
      options: [
        { id: 'a', label: 'Use HTTPS', description: 'Recommended', style: 'primary' },
        { id: 'b', label: 'Local only' },
      ],
      allowFreeform: true,
      source: {
        system: 'grimoire',
        key: sourceKey,
        parentRef: 'conv-pm-1',
        displayName: 'Developer · T-005',
        ref: {
          conversationId: 'conv-dev-1',
          providerId: 'claude',
          projectId: 'proj-ws',
          roleNotePath: 'Development/roles/dev.md',
          vaultName: 'notebooks',
        },
      },
      deliverTo: {
        mode: 'adapter',
        adapter: 'grimoire',
        target: {
          conversationId: 'conv-dev-1',
          providerId: 'claude',
          projectId: 'proj-ws',
          roleNotePath: 'Development/roles/dev.md',
          vaultName: 'notebooks',
        },
        idempotencyGuarantee: 'guaranteed',
      },
      dangerLevel: 'normal',
      dueAt: '2026-12-10',
    });
  });

  it('omits parentRef when origin has no parentConversationId', () => {
    const validated = validateAskHumanArgs({ kind: 'task', question: 'Check CI' }, TODAY);
    expect(validated.ok).toBe(true);
    if (!validated.ok) return;

    const noParentOrigin: InboxOrigin = {
      conversationId: 'conv-solo',
      providerId: 'claude',
      threadTitle: 'Solo',
    };
    const payload = buildWordstationCreateItemPayload(
      validated.value,
      noParentOrigin,
      deriveSourceKey(noParentOrigin.conversationId, validated.value.question),
    );
    expect('parentRef' in payload.source).toBe(false);
  });

  it('maps wordstation item, answer, and delivery back into Grimoire InboxItem', () => {
    const wsItem: WordstationItem = {
      id: 'itm_01JTEST',
      type: 'decision',
      title: 'Auth mode',
      question: 'Use HTTPS?',
      detail: 'Details',
      links: [{ kind: 'obsidian-note', label: 'spec.md', href: 'obsidian://open?file=spec.md', file: 'spec.md' }],
      options: [{ id: 'a', label: 'Yes', style: 'primary' }],
      allowFreeform: true,
      source: {
        system: 'grimoire',
        key: 'grimoire:conv-dev-1:abc',
        parentRef: 'conv-pm-1',
        displayName: 'Dev',
        ref: { conversationId: 'conv-dev-1', providerId: 'claude' },
      },
      deliverTo: {
        mode: 'adapter',
        adapter: 'grimoire',
        target: { conversationId: 'conv-dev-1', providerId: 'claude' },
        idempotencyGuarantee: 'guaranteed',
      },
      status: 'answered',
      statusReason: null,
      withdrawnBy: null,
      revision: 2,
      seq: 10,
      dueAt: '2026-12-10',
      createdAt: '2026-12-09T00:00:00.000Z',
      updatedAt: '2026-12-09T01:00:00.000Z',
    };

    const mapped = mapWordstationItemToInboxItem(
      wsItem,
      { id: 'ans_1', optionId: 'a', text: 'Go ahead', createdAt: '2026-12-09T00:30:00.000Z' },
      {
        id: 'dlv_1',
        state: 'failed',
        attemptCount: 2,
        lastErrorCode: 'provider_disabled',
        updatedAt: '2026-12-09T01:00:00.000Z',
      },
    );

    expect(mapped.id).toBe('itm_01JTEST');
    expect(mapped.options?.[0]?.recommended).toBe(true);
    expect(mapped.links).toEqual(['spec.md']);
    expect(mapped.origin).toEqual({
      conversationId: 'conv-dev-1',
      providerId: 'claude',
      threadTitle: 'Dev',
      parentConversationId: 'conv-pm-1',
    });
    expect(mapped.answer).toEqual({
      optionId: 'a',
      text: 'Go ahead',
      answeredAt: Date.parse('2026-12-09T00:30:00.000Z'),
    });
    expect(mapped.delivery).toEqual({
      state: 'failed',
      attempts: 2,
      lastAttemptAt: Date.parse('2026-12-09T01:00:00.000Z'),
      lastError: 'provider-off',
      deliveredAt: 0,
    });
  });

  it('maps error codes symmetrically and redacts tokens from errors', () => {
    expect(mapGrimoireErrorCodeToWordstation('provider-off')).toBe('provider_disabled');
    expect(mapWordstationErrorCodeToGrimoire('provider_disabled')).toBe('provider-off');
    expect(mapGrimoireErrorCodeToWordstation('unreadable')).toBe('unreadable');

    const secret = 'ws_adp_super_secret_token_12345';
    expect(redactWordstationSecret(`Failed with Bearer ${secret} and raw ${secret}`, secret))
      .toBe('Failed with Bearer [REDACTED] and raw [REDACTED]');
  });

  it('formats child-status responses with seq cursor', () => {
    const empty = formatWordstationChildStatus({ items: [], nextSeq: 7 }, 7);
    expect(empty).toEqual({ text: 'No change since 7.', cursor: '7' });

    const populated = formatWordstationChildStatus({
      items: [{
        id: 'itm_1',
        sourceKey: 'k1',
        title: 'Choose DB',
        status: 'answered',
        withdrawnBy: null,
        revision: 2,
        seq: 12,
        updatedAt: '2026-12-09T00:00:00.000Z',
        latestDeliveryState: 'delivered',
      }],
      nextSeq: 12,
    }, undefined);
    expect(populated).toEqual({
      text: 'itm_1 · Choose DB · answered · delivery delivered',
      cursor: '12',
    });
  });

  it('rejects non-loopback plaintext http URLs and permits loopback http or remote https', async () => {
    expect(validateWordstationBaseUrl('http://example.com')).toMatchObject({ ok: false, code: 'INSECURE_URL' });
    expect(validateWordstationBaseUrl('http://100.64.0.1:3840')).toMatchObject({ ok: false, code: 'INSECURE_URL' });

    expect(validateWordstationBaseUrl('http://127.0.0.1:3840')).toMatchObject({ ok: true });
    expect(validateWordstationBaseUrl('http://localhost:3840')).toMatchObject({ ok: true });
    expect(validateWordstationBaseUrl('http://[::1]:3840')).toMatchObject({ ok: true });
    expect(validateWordstationBaseUrl('https://wordstation.tailnet.ts.net')).toMatchObject({ ok: true });

    const client = new WordstationHttpClient({
      baseUrl: 'http://100.64.0.1:3840',
      token: 'ws_adp_secret',
    });
    const result = await client.request('GET', '/api/v1/items');
    expect(result).toMatchObject({
      ok: false,
      code: 'INSECURE_URL',
      retryable: false,
    });
  });
});
