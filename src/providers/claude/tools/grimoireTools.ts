import type { McpSdkServerConfigWithInstance } from '@anthropic-ai/claude-agent-sdk';
import { createSdkMcpServer } from '@anthropic-ai/claude-agent-sdk';

import type { ChildInboxReader, HumanAsker } from '../../../core/inbox/askHuman';
import type { ThreadCloser } from '../../../core/threads/threadClose';
import type { ThreadSender } from '../../../core/threads/threadSend';
import type { ThreadSpawner } from '../../../core/threads/threadSpawn';
import {
  ASK_HUMAN_TOOL,
  askHumanTool,
  CLARIFY_HUMAN_REQUEST_TOOL,
  clarifyHumanRequestTool,
  INBOX_STATUS_TOOL,
  inboxStatusTool,
  WITHDRAW_HUMAN_REQUEST_TOOL,
  withdrawHumanRequestTool,
} from './inboxTools';
import {
  CLOSE_THREAD_TOOL,
  closeThreadTool,
  LIST_THREAD_MODELS_TOOL,
  listThreadModelsTool,
  SEND_TO_THREAD_TOOL,
  sendToThreadTool,
  START_THREAD_TOOL,
  startThreadTool,
  THREAD_TOOL_SERVER_NAME,
} from './threadTools';

/** What the thread may do on the plugin's in-process server, one capability per port. */
export interface GrimoireToolCapabilities {
  readonly threadSpawner?: ThreadSpawner;
  readonly threadCloser?: ThreadCloser;
  readonly threadSender?: ThreadSender;
  readonly humanAsker?: HumanAsker;
  readonly childInboxReader?: ChildInboxReader;
}

/**
 * The `grimoire` server with the tools whose capability is present, or null
 * when there are none. Each tool is there because its port is: a thread with no
 * role gets `ask_human` and no `start_thread` (`docs/inbox-design.md` §4.1).
 */
export function createGrimoireToolServer(
  capabilities: GrimoireToolCapabilities,
): McpSdkServerConfigWithInstance | null {
  const tools = [
    ...(capabilities.threadSpawner ? [startThreadTool(capabilities.threadSpawner)] : []),
    ...(capabilities.threadSpawner?.listModels
      ? [listThreadModelsTool(capabilities.threadSpawner.listModels)]
      : []),
    ...(capabilities.threadSender ? [sendToThreadTool(capabilities.threadSender)] : []),
    ...(capabilities.threadCloser ? [closeThreadTool(capabilities.threadCloser)] : []),
    ...(capabilities.humanAsker
      ? [
        askHumanTool(capabilities.humanAsker),
        withdrawHumanRequestTool(capabilities.humanAsker),
        clarifyHumanRequestTool(capabilities.humanAsker),
      ]
      : []),
    ...(capabilities.childInboxReader ? [inboxStatusTool(capabilities.childInboxReader)] : []),
  ];
  if (tools.length === 0) return null;
  return createSdkMcpServer({ name: THREAD_TOOL_SERVER_NAME, tools });
}

/**
 * The names to allow outright. None of these acts outside Grimoire: starting a
 * thread is limited by its role, closing one keeps its conversation and only
 * takes a finished child of this thread, and registering or reading an inbox item only
 * writes `.grimoire/inbox/` — a permission prompt on either would put a person
 * back in the loop the tool exists to take them out of.
 */
export function grimoireAllowedTools(capabilities: GrimoireToolCapabilities): string[] {
  return [
    ...(capabilities.threadSpawner ? [START_THREAD_TOOL] : []),
    ...(capabilities.threadSpawner?.listModels ? [LIST_THREAD_MODELS_TOOL] : []),
    ...(capabilities.threadSender ? [SEND_TO_THREAD_TOOL] : []),
    ...(capabilities.threadCloser ? [CLOSE_THREAD_TOOL] : []),
    ...(capabilities.humanAsker ? [ASK_HUMAN_TOOL, WITHDRAW_HUMAN_REQUEST_TOOL, CLARIFY_HUMAN_REQUEST_TOOL] : []),
    ...(capabilities.childInboxReader ? [INBOX_STATUS_TOOL] : []),
  ];
}
