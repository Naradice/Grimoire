import { tool } from '@anthropic-ai/claude-agent-sdk';
import { z } from 'zod';

import type { ThreadCloser } from '../../../core/threads/threadClose';
import type { ThreadSender } from '../../../core/threads/threadSend';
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
export const LIST_THREAD_MODELS_TOOL = `mcp__${THREAD_TOOL_SERVER_NAME}__list_thread_models`;
export const SEND_TO_THREAD_TOOL = `mcp__${THREAD_TOOL_SERVER_NAME}__send_to_thread`;
export const CLOSE_THREAD_TOOL = `mcp__${THREAD_TOOL_SERVER_NAME}__close_thread`;

/** The `start_thread` definition; `createGrimoireToolServer` puts it on the server. */
export function startThreadTool(spawn: ThreadSpawner) {
  return tool(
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
      provider: z.string().optional().describe(
        'Id of the provider to run the thread on, for example "codex". Leave out to use this '
        + 'thread\'s. Set it only when the person or your instructions name one.',
      ),
      model: z.string().optional().describe(
        'Model id of that provider. Leave out for the model a new chat starts with. An unknown '
        + 'provider or model is refused with the list of those available; list_thread_models shows it beforehand.',
      ),
      reasoning: z.string().optional().describe(
        'Reasoning level of the model, for example "high" or "xhigh". Claude and Codex only. '
        + 'Leave out for the default.',
      ),
    },
    async (args) => {
      const outcome = await spawn({
        role: args.role,
        message: args.message,
        ...(args.title ? { title: args.title } : {}),
        ...(args.folder ? { folder: args.folder } : {}),
        ...(args.provider ? { provider: args.provider } : {}),
        ...(args.model ? { model: args.model } : {}),
        ...(args.reasoning ? { reasoning: args.reasoning } : {}),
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
  );
}

/** The `list_thread_models` definition, offered where `start_thread` is. */
export function listThreadModelsTool(listModels: () => string | Promise<string>) {
  return tool(
    'list_thread_models',
    'List the providers, models and reasoning levels start_thread accepts, with each plan\'s usage. '
    + 'Read it before naming one.',
    {},
    async () => ({ content: [{ type: 'text' as const, text: await listModels() }] }),
  );
}

/**
 * The `close_thread` definition, offered where `start_thread` is. Its text is
 * short: it is paid for on every turn of every thread that may start others.
 */
export function closeThreadTool(close: ThreadCloser) {
  return tool(
    'close_thread',
    'Close the tab of a thread you started that has finished. Its conversation is kept. '
    + 'A thread that is still working is not closed.',
    {
      thread: z.string().describe('The id start_thread returned, or the thread title.'),
    },
    async (args) => {
      const outcome = await close({ thread: args.thread });
      if (!outcome.ok) {
        return { content: [{ type: 'text' as const, text: outcome.message }], isError: true };
      }
      const inbox = outcome.openInboxItems > 0
        ? ` It has ${outcome.openInboxItems} open inbox item(s); an answer reopens it.`
        : '';
      return { content: [{ type: 'text' as const, text: `Closed "${outcome.title}".${inbox}` }] };
    },
  );
}

/** The `send_to_thread` definition, offered where `start_thread` is. */
export function sendToThreadTool(send: ThreadSender) {
  return tool(
    'send_to_thread',
    'Send a follow-up to a thread you started that has finished its turn, for example what a '
    + 'review found. It keeps its conversation. The call returns at once; you are told when it '
    + 'finishes. A thread that is working or closed is not written to.',
    {
      thread: z.string().describe('The id start_thread returned, or the thread title.'),
      message: z.string().describe('What to tell the thread.'),
    },
    async (args) => {
      const outcome = await send({ thread: args.thread, message: args.message });
      return outcome.ok
        ? { content: [{ type: 'text' as const, text: `Sent to "${outcome.title}". It is working in its own tab.` }] }
        : { content: [{ type: 'text' as const, text: outcome.message }], isError: true };
    },
  );
}
