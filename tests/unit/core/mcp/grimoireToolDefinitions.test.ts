import {
  ASK_HUMAN_TOOL_NAME,
  CLARIFY_HUMAN_REQUEST_TOOL_NAME,
  CLOSE_THREAD_TOOL_NAME,
  executeGrimoireTool,
  getGrimoireToolDefinitions,
  INBOX_STATUS_TOOL_NAME,
  START_THREAD_TOOL_NAME,
  WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
} from '@/core/mcp/grimoireToolDefinitions';

describe('grimoireToolDefinitions', () => {
  describe('getGrimoireToolDefinitions', () => {
    it('returns empty array when capabilities are empty', () => {
      expect(getGrimoireToolDefinitions({})).toEqual([]);
    });

    it('returns start_thread when threadSpawner is present', () => {
      const tools = getGrimoireToolDefinitions({
        threadSpawner: jest.fn(),
      });
      expect(tools.map(t => t.name)).toEqual([START_THREAD_TOOL_NAME]);
    });

    it('returns close_thread when threadCloser is present', () => {
      const tools = getGrimoireToolDefinitions({
        threadCloser: jest.fn(),
      });
      expect(tools.map(t => t.name)).toEqual([CLOSE_THREAD_TOOL_NAME]);
    });

    it('returns ask_human, withdraw_human_request and clarify_human_request when humanAsker is present', () => {
      const tools = getGrimoireToolDefinitions({
        humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
      });
      expect(tools.map(t => t.name)).toEqual([
        ASK_HUMAN_TOOL_NAME,
        WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
        CLARIFY_HUMAN_REQUEST_TOOL_NAME,
      ]);
    });

    it('returns inbox_status when childInboxReader is present', () => {
      const tools = getGrimoireToolDefinitions({
        childInboxReader: jest.fn(),
      });
      expect(tools.map(t => t.name)).toEqual([INBOX_STATUS_TOOL_NAME]);
    });

    it('returns all tools when all capabilities are present', () => {
      const tools = getGrimoireToolDefinitions({
        threadSpawner: jest.fn(),
        threadCloser: jest.fn(),
        humanAsker: { ask: jest.fn(), withdraw: jest.fn(), clarify: jest.fn() },
        childInboxReader: jest.fn(),
      });
      expect(tools.map(t => t.name)).toEqual([
        START_THREAD_TOOL_NAME,
        CLOSE_THREAD_TOOL_NAME,
        ASK_HUMAN_TOOL_NAME,
        WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
        CLARIFY_HUMAN_REQUEST_TOOL_NAME,
        INBOX_STATUS_TOOL_NAME,
      ]);
    });
  });

  describe('executeGrimoireTool', () => {
    it('executes start_thread successfully', async () => {
      const spawner = jest.fn().mockResolvedValue({
        ok: true,
        threadId: 'thread-123',
        title: 'Child Worker',
      });
      const result = await executeGrimoireTool(
        { threadSpawner: spawner },
        START_THREAD_TOOL_NAME,
        { role: 'Roles/Dev.md', message: 'Do work' },
      );

      expect(spawner).toHaveBeenCalledWith({
        role: 'Roles/Dev.md',
        message: 'Do work',
      });
      expect(result).toEqual({
        content: [{
          type: 'text',
          text: 'Started "Child Worker" as thread thread-123. It is working in its own tab.',
        }],
      });
    });

    it('passes the provider and model of start_thread on', async () => {
      const spawner = jest.fn().mockResolvedValue({ ok: true, threadId: 't', title: 'T' });

      await executeGrimoireTool(
        { threadSpawner: spawner },
        START_THREAD_TOOL_NAME,
        { role: 'Roles/Dev.md', message: 'Do work', provider: 'codex', model: 'gpt-x', reasoning: 'high' },
      );

      expect(spawner).toHaveBeenCalledWith({
        role: 'Roles/Dev.md', message: 'Do work', provider: 'codex', model: 'gpt-x', reasoning: 'high',
      });
    });

    it('returns error when start_thread refuses', async () => {
      const spawner = jest.fn().mockResolvedValue({
        ok: false,
        reason: 'budget',
        message: 'Thread spawn budget exceeded.',
      });
      const result = await executeGrimoireTool(
        { threadSpawner: spawner },
        START_THREAD_TOOL_NAME,
        { role: 'Roles/Dev.md', message: 'Do work' },
      );

      expect(result).toEqual({
        content: [{ type: 'text', text: 'Thread spawn budget exceeded.' }],
        isError: true,
      });
    });

    it('executes close_thread successfully', async () => {
      const closer = jest.fn().mockResolvedValue({
        ok: true,
        title: 'Child Task',
        openInboxItems: 0,
      });
      const result = await executeGrimoireTool(
        { threadCloser: closer },
        CLOSE_THREAD_TOOL_NAME,
        { thread: 'thread-123' },
      );

      expect(closer).toHaveBeenCalledWith({ thread: 'thread-123' });
      expect(result).toEqual({
        content: [{ type: 'text', text: 'Closed "Child Task".' }],
      });
    });

    it('executes close_thread with open inbox items notice', async () => {
      const closer = jest.fn().mockResolvedValue({
        ok: true,
        title: 'Child Task',
        openInboxItems: 2,
      });
      const result = await executeGrimoireTool(
        { threadCloser: closer },
        CLOSE_THREAD_TOOL_NAME,
        { thread: 'thread-123' },
      );

      expect(result).toEqual({
        content: [{
          type: 'text',
          text: 'Closed "Child Task". It has 2 open inbox item(s); an answer reopens it.',
        }],
      });
    });

    it('returns error when close_thread fails', async () => {
      const closer = jest.fn().mockResolvedValue({
        ok: false,
        reason: 'working',
        message: 'Thread is still working.',
      });
      const result = await executeGrimoireTool(
        { threadCloser: closer },
        CLOSE_THREAD_TOOL_NAME,
        { thread: 'thread-123' },
      );

      expect(result).toEqual({
        content: [{ type: 'text', text: 'Thread is still working.' }],
        isError: true,
      });
    });

    it('executes ask_human successfully', async () => {
      const asker = {
        ask: jest.fn().mockResolvedValue({
          ok: true,
          id: 'item-1',
          title: 'Pick a color',
          duplicate: false,
          options: [{ id: '1', label: 'Red' }, { id: '2', label: 'Blue' }],
        }),
        withdraw: jest.fn(),
        clarify: jest.fn(),
      };
      const result = await executeGrimoireTool(
        { humanAsker: asker },
        ASK_HUMAN_TOOL_NAME,
        { kind: 'decision', question: 'Pick a color' },
      );

      expect(asker.ask).toHaveBeenCalledWith(expect.objectContaining({
        kind: 'decision',
        question: 'Pick a color',
      }));
      expect(result.content[0]?.text).toContain('Registered inbox item item-1');
      expect(result.content[0]?.text).toContain('Options: 1 = Red, 2 = Blue.');
      expect(result.isError).toBeUndefined();
    });

    it('handles ask_human duplicate notice', async () => {
      const asker = {
        ask: jest.fn().mockResolvedValue({
          ok: true,
          id: 'item-1',
          title: 'Pick a color',
          duplicate: true,
          options: [],
        }),
        withdraw: jest.fn(),
        clarify: jest.fn(),
      };
      const result = await executeGrimoireTool(
        { humanAsker: asker },
        ASK_HUMAN_TOOL_NAME,
        { kind: 'decision', question: 'Pick a color' },
      );

      expect(result.content[0]?.text).toContain('already registered as inbox item item-1');
      expect(result.isError).toBeUndefined();
    });

    it('executes withdraw_human_request successfully', async () => {
      const asker = {
        ask: jest.fn(),
        withdraw: jest.fn().mockResolvedValue({ ok: true, id: 'item-1' }),
        clarify: jest.fn(),
      };
      const result = await executeGrimoireTool(
        { humanAsker: asker },
        WITHDRAW_HUMAN_REQUEST_TOOL_NAME,
        { id: 'item-1' },
      );

      expect(asker.withdraw).toHaveBeenCalledWith('item-1');
      expect(result).toEqual({
        content: [{
          type: 'text',
          text: 'Withdrew inbox item item-1. The person will no longer see it as open.',
        }],
      });
    });

    it('executes clarify_human_request successfully', async () => {
      const asker = {
        ask: jest.fn(),
        withdraw: jest.fn(),
        clarify: jest.fn().mockResolvedValue({ ok: true, id: 'item-1' }),
      };
      const result = await executeGrimoireTool(
        { humanAsker: asker },
        CLARIFY_HUMAN_REQUEST_TOOL_NAME,
        { id: 'item-1', detail: 'More context' },
      );

      expect(asker.clarify).toHaveBeenCalledWith('item-1', 'More context');
      expect(result).toEqual({
        content: [{
          type: 'text',
          text: 'Added to inbox item item-1. It is still open; the answer will arrive as before.',
        }],
      });
    });

    it('executes inbox_status successfully', async () => {
      const reader = jest.fn().mockResolvedValue({
        text: '1 item waiting',
        cursor: 42,
      });
      const result = await executeGrimoireTool(
        { childInboxReader: reader },
        INBOX_STATUS_TOOL_NAME,
        { since: 10 },
      );

      expect(reader).toHaveBeenCalledWith(10);
      expect(result).toEqual({
        content: [{ type: 'text', text: '1 item waiting\ncursor: 42' }],
      });
    });

    it('returns error for unknown tool', async () => {
      const result = await executeGrimoireTool({}, 'non_existent_tool', {});
      expect(result).toEqual({
        content: [{ type: 'text', text: 'Unknown tool: non_existent_tool' }],
        isError: true,
      });
    });
  });
});

describe('send_to_thread', () => {
  it('is offered with a sender and passes the thread and message on', async () => {
    const threadSender = jest.fn().mockResolvedValue({ ok: true, title: 'T-001' });

    expect(getGrimoireToolDefinitions({ threadSender }).map(tool => tool.name)).toEqual(['send_to_thread']);
    const result = await executeGrimoireTool({ threadSender }, 'send_to_thread', { thread: 'c1', message: 'fix' });

    expect(threadSender).toHaveBeenCalledWith({ thread: 'c1', message: 'fix' });
    expect(result.content[0]).toMatchObject({ text: 'Sent to "T-001". It is working in its own tab.' });
  });
});

describe('list_thread_models', () => {
  it('is offered with a spawner that can list, and returns the list', async () => {
    const threadSpawner = Object.assign(jest.fn(), { listModels: () => 'the models' });

    expect(getGrimoireToolDefinitions({ threadSpawner }).map(tool => tool.name))
      .toEqual([START_THREAD_TOOL_NAME, 'list_thread_models']);
    await expect(executeGrimoireTool({ threadSpawner }, 'list_thread_models'))
      .resolves.toMatchObject({ content: [{ type: 'text', text: 'the models' }] });
    expect(threadSpawner).not.toHaveBeenCalled();
  });
});
