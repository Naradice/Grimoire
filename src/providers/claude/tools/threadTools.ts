import type { McpSdkServerConfigWithInstance } from '@anthropic-ai/claude-agent-sdk';
import { createSdkMcpServer, tool } from '@anthropic-ai/claude-agent-sdk';
import { z } from 'zod';

import type { ThreadSpawner } from '../../../core/threads/threadSpawn';

/**
 * The tool a thread starts another with, offered to Claude from inside the
 * plugin's own process.
 *
 * In process rather than a server of its own because what it needs — which
 * chat is asking, which tabs are open, how many are working — is all here, and
 * a separate process would have to be told it again. The server is named for the
 * plugin, so the tool the model sees is `mcp__grimoire__start_thread`.
 */
export const THREAD_TOOL_SERVER_NAME = 'grimoire';
export const START_THREAD_TOOL = `mcp__${THREAD_TOOL_SERVER_NAME}__start_thread`;

export function createThreadToolServer(spawn: ThreadSpawner): McpSdkServerConfigWithInstance {
  return createSdkMcpServer({
    name: THREAD_TOOL_SERVER_NAME,
    tools: [
      tool(
        'start_thread',
        'Start a new chat thread below this one, in the background. The new thread knows '
        + 'nothing of this conversation: put everything it needs in `message`, or in a file '
        + 'the message names. The call returns at once; it does not wait for the thread to finish.',
        {
          role: z.string().describe(
            'Vault-relative path of the role note the new thread is given, for example '
            + '"Development/Process/Role Developer.md". Only the roles this thread\'s own role allows.',
          ),
          message: z.string().describe('The new thread\'s first message.'),
          title: z.string().optional().describe('A short tab title for the new thread.'),
          folder: z.string().optional().describe(
            'Vault-relative folder of an open project tab to start the thread in, for example '
            + '"Development/finance". Without it, the new thread is in this thread\'s project.',
          ),
        },
        async (args) => {
          const outcome = await spawn({
            role: args.role,
            message: args.message,
            ...(args.title ? { title: args.title } : {}),
            ...(args.folder ? { folder: args.folder } : {}),
          });
          return outcome.ok
            ? {
              content: [{
                type: 'text' as const,
                text: `Started "${outcome.title}" as thread ${outcome.threadId}. It is working in its own tab.`,
              }],
            }
            : {
              content: [{ type: 'text' as const, text: outcome.message }],
              isError: true,
            };
        },
      ),
    ],
  });
}
