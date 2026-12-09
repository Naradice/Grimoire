import type { HumanAsker } from '@/core/inbox/askHuman';
import { createGrimoireToolServer } from '@/providers/claude/tools/grimoireTools';
import {
  ASK_HUMAN_TOOL,
  CLARIFY_HUMAN_REQUEST_TOOL,
  INBOX_STATUS_TOOL,
  WITHDRAW_HUMAN_REQUEST_TOOL,
} from '@/providers/claude/tools/inboxTools';

interface FakeTool {
  name: string;
  description: string;
  handler: (args: Record<string, unknown>) => Promise<{ content: { text: string }[]; isError?: boolean }>;
}

interface FakeServer {
  name: string;
  tools: FakeTool[];
}

function asker(overrides: Partial<HumanAsker> = {}): HumanAsker {
  return {
    ask: jest.fn(async () => ({
      ok: true as const, id: 'item-1', title: 'Retry policy', duplicate: false,
      options: [{ id: 'a', label: 'Retry' }, { id: 'b', label: 'Never' }],
    })),
    withdraw: jest.fn(async () => ({ ok: true as const, id: 'item-1' })),
    clarify: jest.fn(async () => ({ ok: true as const, id: 'item-1' })),
    ...overrides,
  };
}

function toolNamed(server: FakeServer, name: string): FakeTool {
  const found = server.tools.find(tool => tool.name === name);
  if (!found) throw new Error(`no tool ${name}`);
  return found;
}

describe('the inbox tools', () => {
  it('are named so the model sees them on the grimoire server', () => {
    expect(ASK_HUMAN_TOOL).toBe('mcp__grimoire__ask_human');
    expect(WITHDRAW_HUMAN_REQUEST_TOOL).toBe('mcp__grimoire__withdraw_human_request');
    expect(INBOX_STATUS_TOOL).toBe('mcp__grimoire__inbox_status');
    expect(CLARIFY_HUMAN_REQUEST_TOOL).toBe('mcp__grimoire__clarify_human_request');
  });

  it('builds a server with only the tools whose capability is present', () => {
    expect(createGrimoireToolServer({})).toBeNull();

    const onlyInbox = createGrimoireToolServer({ humanAsker: asker() }) as unknown as FakeServer;
    expect(onlyInbox.name).toBe('grimoire');
    expect(onlyInbox.tools.map(tool => tool.name).sort()).toEqual(['ask_human', 'clarify_human_request', 'withdraw_human_request']);

    const all = createGrimoireToolServer({
      threadSpawner: jest.fn(),
      humanAsker: asker(),
      childInboxReader: jest.fn(),
    }) as unknown as FakeServer;
    expect(all.tools.map(tool => tool.name).sort())
      .toEqual(['ask_human', 'clarify_human_request', 'inbox_status', 'start_thread', 'withdraw_human_request']);
  });

  it('says in the description what ask_human is for and that it does not wait', () => {
    const server = createGrimoireToolServer({ humanAsker: asker() }) as unknown as FakeServer;
    const description = toolNamed(server, 'ask_human').description;

    expect(description).toMatch(/decision/);
    expect(description).toMatch(/task/);
    expect(description).toMatch(/vault/);
    expect(description).toMatch(/recommended/);
    expect(description).toMatch(/stands? alone/);
  });

  it('registers an item and tells the thread how the answer will arrive', async () => {
    const human = asker();
    const server = createGrimoireToolServer({ humanAsker: human }) as unknown as FakeServer;

    const result = await toolNamed(server, 'ask_human').handler({
      kind: 'decision', question: 'Which retry policy?', options: [{ label: 'Retry' }, { label: 'Never' }],
    });

    expect(human.ask).toHaveBeenCalledWith({
      kind: 'decision', question: 'Which retry policy?', options: [{ label: 'Retry' }, { label: 'Never' }],
    });
    expect(result.isError).toBeUndefined();
    expect(result.content[0].text).toBe(
      'Registered inbox item item-1 ("Retry policy"). It is waiting for a person. The answer will arrive '
      + 'in this conversation as a message beginning "[Grimoire inbox item-1]". Do not wait for it: carry on '
      + 'with work that does not depend on it.\nOptions: a = Retry, b = Never.',
    );
  });

  it('answers a duplicate with the existing id rather than an error', async () => {
    const server = createGrimoireToolServer({
      humanAsker: asker({
        ask: async () => ({ ok: true as const, id: 'item-7', title: 'Log in', duplicate: true, options: [] }),
      }),
    }) as unknown as FakeServer;

    const result = await toolNamed(server, 'ask_human').handler({ kind: 'task', question: 'Log in' });

    expect(result.isError).toBeUndefined();
    expect(result.content[0].text).toMatch(/already registered as inbox item item-7/);
  });

  it.each([
    ['invalid', '`question` must be 1–300 characters.'],
    ['limit-thread', 'This conversation already has 10 open inbox items.'],
    ['limit-vault', 'The inbox is full.'],
    ['unavailable', 'The inbox is not ready.'],
  ] as const)('hands a %s refusal back as one plain error sentence', async (reason, message) => {
    const server = createGrimoireToolServer({
      humanAsker: asker({ ask: async () => ({ ok: false as const, reason, message }) }),
    }) as unknown as FakeServer;

    const result = await toolNamed(server, 'ask_human').handler({ kind: 'task', question: 'x' });

    expect(result).toEqual({ isError: true, content: [{ type: 'text', text: message }] });
  });

  it('turns a thrown store error into an unavailable refusal instead of breaking the turn', async () => {
    const server = createGrimoireToolServer({
      humanAsker: asker({ ask: async () => { throw new Error('disk on fire'); } }),
    }) as unknown as FakeServer;

    const result = await toolNamed(server, 'ask_human').handler({ kind: 'task', question: 'x' });

    expect(result.isError).toBe(true);
    expect(result.content[0].text).toMatch(/inbox is unavailable/i);
  });

  it('withdraws by id and reports a refusal without changing anything', async () => {
    const human = asker({
      withdraw: jest.fn(async (id: string) => id === 'item-1'
        ? { ok: true as const, id }
        : { ok: false as const, reason: 'not-open' as const, message: 'Item item-2 is no longer open; nothing changed.' }),
    });
    const server = createGrimoireToolServer({ humanAsker: human }) as unknown as FakeServer;
    const withdraw = toolNamed(server, 'withdraw_human_request');

    await expect(withdraw.handler({ id: 'item-1' })).resolves.toMatchObject({ content: [{ text: expect.stringMatching(/Withdrew inbox item item-1/) }] });
    await expect(withdraw.handler({ id: 'item-2' })).resolves.toMatchObject({ isError: true });
  });

  it('passes the cursor to inbox_status and returns its text and next cursor', async () => {
    const reader = jest.fn(async () => ({ text: 'No change since 5.', cursor: '5;item-0@2' }));
    const server = createGrimoireToolServer({ childInboxReader: reader }) as unknown as FakeServer;

    const result = await toolNamed(server, 'inbox_status').handler({ since: '5;item-0@2' });

    expect(reader).toHaveBeenCalledWith('5;item-0@2');
    expect(result.content[0].text).toBe('No change since 5.\ncursor: 5;item-0@2');
  });

  it('still passes an older build\'s numeric cursor to inbox_status (T-090)', async () => {
    const reader = jest.fn(async () => ({ text: 'No change since 5.', cursor: '5;' }));
    const server = createGrimoireToolServer({ childInboxReader: reader }) as unknown as FakeServer;

    await toolNamed(server, 'inbox_status').handler({ since: 5 });

    expect(reader).toHaveBeenCalledWith(5);
  });

  it('adds an explanation to an open item with clarify_human_request, in a short description (§6.7)', async () => {
    const human = asker({
      clarify: jest.fn(async (id: string) => id === 'item-1'
        ? { ok: true as const, id }
        : { ok: false as const, reason: 'not-open' as const, message: 'Inbox item item-2 is answered, no longer open; nothing changed.' }),
    });
    const server = createGrimoireToolServer({ humanAsker: human }) as unknown as FakeServer;
    const clarify = toolNamed(server, 'clarify_human_request');

    // Read on every turn of every thread: kept to a sentence or two.
    expect(clarify.description.length).toBeLessThan(240);
    const result = await clarify.handler({ id: 'item-1', detail: 'B skips the retry.' });
    expect(human.clarify).toHaveBeenCalledWith('item-1', 'B skips the retry.');
    expect(result.content[0].text).toMatch(/item-1.*still open/);
    await expect(clarify.handler({ id: 'item-2', detail: 'x' })).resolves.toMatchObject({ isError: true });
  });
});
