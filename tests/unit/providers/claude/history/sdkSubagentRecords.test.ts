import * as fs from 'fs/promises';
import * as os from 'os';
import * as path from 'path';

import { ClaudeConversationHistoryService } from '@/providers/claude/history/ClaudeConversationHistoryService';
import { encodeVaultPathForSDK } from '@/providers/claude/history/sdkSessionPaths';
import { ClaudeSubagentRecordReader } from '@/providers/claude/history/sdkSubagentRecords';

const SESSION = '11111111-2222-3333-4444-555555555555';

describe('Claude sub agent records', () => {
  let configDir: string;
  const vaultPath = path.join(os.tmpdir(), 'grimoire-vault');

  beforeEach(async () => {
    configDir = await fs.mkdtemp(path.join(os.tmpdir(), 'grimoire-agents-'));
  });

  afterEach(async () => {
    await fs.rm(configDir, { recursive: true, force: true });
  });

  const context = () => ({ environment: { CLAUDE_CONFIG_DIR: configDir }, vaultPath });

  /** Under the vault's own project directory unless a folder is named. */
  async function session(folder = encodeVaultPathForSDK(vaultPath)): Promise<string> {
    const project = path.join(configDir, 'projects', folder);
    const agents = path.join(project, SESSION, 'subagents');
    await fs.mkdir(agents, { recursive: true });
    await fs.writeFile(path.join(project, `${SESSION}.jsonl`), '');
    return agents;
  }

  const line = (second: number, content: unknown[]) => JSON.stringify({
    type: 'assistant',
    timestamp: `2026-12-05T13:00:0${second}.000Z`,
    message: { role: 'assistant', content },
  });

  it('reports what an agent was asked to be and the last thing it did', async () => {
    const agents = await session();
    await fs.writeFile(path.join(agents, 'agent-a1.meta.json'), JSON.stringify({
      agentType: 'general-purpose', description: 'QA T-002', finished: true,
    }));
    await fs.writeFile(path.join(agents, 'agent-a1.jsonl'), [
      line(1, [{ type: 'tool_use', id: 't1', name: 'Bash', input: { command: 'git status' } }]),
      line(2, [{ type: 'text', text: 'Passed.' }]),
      '{"type":"assistant","mess',
    ].join('\n'));

    await expect(new ClaudeSubagentRecordReader().list(vaultPath, [SESSION], context()))
      .resolves.toEqual({
        unreadable: 0,
        records: [{
          id: 'a1',
          description: 'QA T-002',
          agentType: 'general-purpose',
          finished: true,
          startedAt: Date.parse('2026-12-05T13:00:01.000Z'),
          lastActivityAt: Date.parse('2026-12-05T13:00:02.000Z'),
          toolCount: 1,
          recentTools: [{ name: 'Bash', input: { command: 'git status' } }],
          lastText: 'Passed.',
          lastTextAt: Date.parse('2026-12-05T13:00:02.000Z'),
        }],
      });
  });

  it('reads on as the agent writes, and finds a session kept under a project folder', async () => {
    const agents = await session('C--somewhere-else');
    const file = path.join(agents, 'agent-a1.jsonl');
    await fs.writeFile(file, line(1, [{ type: 'text', text: 'Starting.' }]));
    const reader = new ClaudeSubagentRecordReader();

    const first = await reader.list(vaultPath, [SESSION], context());
    await fs.appendFile(file, `\n${line(2, [{ type: 'text', text: 'Done.' }])}`);
    const second = await reader.list(vaultPath, [SESSION], context());

    expect(first.records[0]).toMatchObject({ lastText: 'Starting.', finished: false, description: null });
    expect(second.records[0]).toMatchObject({ lastText: 'Done.' });
  });

  it('lists an agent that has only been described, and counts what it cannot read', async () => {
    const agents = await session();
    await fs.writeFile(path.join(agents, 'agent-new.meta.json'), JSON.stringify({ description: 'Developer' }));
    await fs.writeFile(path.join(agents, 'agent-odd.jsonl'), 'a format nobody knows\n');

    const listing = await new ClaudeSubagentRecordReader().list(vaultPath, [SESSION], context());

    expect(listing.records.map(record => record.description)).toEqual(['Developer']);
    expect(listing.unreadable).toBe(1);
  });

  it('answers an empty list for a session with no agents, and for no vault', async () => {
    const history = new ClaudeConversationHistoryService(() => configDir);
    const conversation = { id: 'c1', providerId: 'claude', sessionId: SESSION } as any;

    await expect(history.listSubagents(conversation, vaultPath))
      .resolves.toEqual({ records: [], unreadable: 0 });
    await expect(history.listSubagents(conversation, null))
      .resolves.toEqual({ records: [], unreadable: 0 });
  });
});
