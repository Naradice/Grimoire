import { getOpenProjects } from '../../../core/context/projectScope';
import { getThreadRoleName } from '../../../core/context/threadRole';
import { normalizeWorkingFolder } from '../../../core/context/workingFolder';
import {
  checkThreadSpawn,
  checkThreadSpawnBudget,
  normalizeRolePath,
  parseThreadSpawnPolicy,
  type ThreadSpawnArgs,
  type ThreadSpawnOutcome,
} from '../../../core/threads/threadSpawn';
import { describeUsageWindow, findExhaustedWindow } from '../../../core/threads/threadUsage';
import type GrimoirePlugin from '../../../main';
import { resolveBlankTabModel } from '../tabs/tabSettings';
import type { TabData } from '../tabs/types';
import { describeProviderUsage, readProviderUsage } from './childUsage';
import { resolveChildModel } from './resolveChildModel';

/**
 * Starts a thread below the one that asked, as its role allows.
 *
 * The child is a tab opened in the background: the person keeps reading the
 * thread they were in, and the child is reachable from the tab bar like any
 * other chat. It records which conversation started it, which is what a list of
 * a thread's children is built from.
 */

/**
 * Children being started, per parent conversation and role. A second request
 * that arrives before the first child's tab is streaming must still count the
 * first, or two calls together walk past a limit of one.
 */
const starting = new Map<string, number>();

/**
 * Threads started per parent conversation since a person last wrote to it. In
 * memory only: a restart gives a thread a fresh allowance, which is the same as
 * the person having just spoken to it.
 */
const startedSinceHuman = new Map<string, number>();

/** A person wrote to this conversation, so what it has started so far no longer counts. */
export function resetSpawnBudget(conversationId: string | null | undefined): void {
  if (conversationId) startedSinceHuman.delete(conversationId);
}

function startingKey(parentConversationId: string, role: string): string {
  return `${parentConversationId}\u0000${role}`;
}

/** Waits for the child's conversation to exist, which its first message creates. */
async function waitForConversation(child: TabData, timeoutMs: number): Promise<string | null> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const id = child.state.currentConversationId ?? child.conversationId;
    if (id) return id;
    if (Date.now() >= deadline) return null;
    await new Promise(resolve => window.setTimeout(resolve, 50));
  }
}

export async function spawnChildThread(
  plugin: GrimoirePlugin,
  parent: TabData,
  args: ThreadSpawnArgs,
): Promise<ThreadSpawnOutcome> {
  const parentConversationId = parent.state.currentConversationId ?? parent.conversationId;
  const parentRole = parent.role;
  if (!parentConversationId || !parentRole?.notePath) {
    return {
      ok: false,
      reason: 'not-allowed',
      message: 'This thread has no role note, so it cannot start other threads.',
    };
  }
  const message = args.message.trim();
  if (!message) {
    return { ok: false, reason: 'unavailable', message: 'The first message for the new thread is empty.' };
  }

  const rolePath = normalizeRolePath(args.role);
  const admitted = await admitChildTurn(plugin, parentConversationId, parentRole.notePath, rolePath);
  if (!admitted.ok) return admitted;
  try {
    return await openChildThread(plugin, parent, args, parentConversationId, rolePath, message, admitted);
  } finally {
    admitted.release();
  }
}

type ChildTurnAdmission =
  | {
    readonly ok: true;
    readonly spend: () => void;
    readonly release: () => void;
    readonly maxUsage?: number;
  }
  | { readonly ok: false; readonly reason: 'not-allowed' | 'limit' | 'budget'; readonly message: string };

/**
 * Whether the parent may set one more child of this role working, holding its
 * place until `release`. `spend` counts it against `spawn_budget`, once the
 * child has actually been given something to do.
 */
export async function admitChildTurn(
  plugin: GrimoirePlugin,
  parentConversationId: string,
  parentNotePath: string,
  childNotePath: string,
): Promise<ChildTurnAdmission> {
  const { vault } = plugin.app;
  const parentNote = vault.getFileByPath(parentNotePath);
  const policy = parentNote ? parseThreadSpawnPolicy(await vault.cachedRead(parentNote)) : null;

  const rolePath = normalizeRolePath(childNotePath);
  const working = new Map<string, number>();
  for (const view of plugin.getAllViews()) {
    for (const tab of view.getTabManager()?.getAllTabs() ?? []) {
      const childOf = tab.role?.parent?.conversationId;
      if (childOf !== parentConversationId || !tab.role?.notePath || !tab.state.isStreaming) continue;
      const path = normalizeRolePath(tab.role.notePath);
      working.set(path, (working.get(path) ?? 0) + 1);
    }
  }
  const key = startingKey(parentConversationId, rolePath);
  working.set(rolePath, (working.get(rolePath) ?? 0) + (starting.get(key) ?? 0));

  const check = checkThreadSpawn(policy, rolePath, working);
  if (!check.ok) return { ok: false, reason: check.reason, message: check.message };
  const budget = checkThreadSpawnBudget(policy, startedSinceHuman.get(parentConversationId) ?? 0);
  if (!budget.ok) return { ok: false, reason: 'budget', message: budget.message };

  starting.set(key, (starting.get(key) ?? 0) + 1);
  return {
    ok: true,
    ...(policy?.maxUsage === undefined ? {} : { maxUsage: policy.maxUsage }),
    spend: () => {
      startedSinceHuman.set(parentConversationId, (startedSinceHuman.get(parentConversationId) ?? 0) + 1);
    },
    release: () => {
      const left = (starting.get(key) ?? 1) - 1;
      if (left > 0) starting.set(key, left);
      else starting.delete(key);
    },
  };
}

async function openChildThread(
  plugin: GrimoirePlugin,
  parent: TabData,
  args: ThreadSpawnArgs,
  parentConversationId: string,
  rolePath: string,
  message: string,
  { spend, maxUsage }: { readonly spend: () => void; readonly maxUsage?: number },
): Promise<ThreadSpawnOutcome> {
  const { vault } = plugin.app;
  if (!vault.getFileByPath(rolePath)) {
    return { ok: false, reason: 'role-missing', message: `The role note ${rolePath} does not exist.` };
  }

  let projectId = parent.projectId ?? null;
  if (args.folder?.trim()) {
    const folder = normalizeWorkingFolder(args.folder);
    const open = getOpenProjects(plugin.settings.contextEngine);
    const project = folder ? open.find(candidate => candidate.workingFolder === folder) : undefined;
    if (!project) {
      const known = open.map(candidate => candidate.workingFolder).join(', ');
      return {
        ok: false,
        reason: 'unavailable',
        message: `No project tab is open for the folder "${args.folder.trim()}". `
          + (known ? `Open project folders: ${known}.` : 'No project tab is open.'),
      };
    }
    projectId = project.id;
  }

  // Asked for neither, the thread is opened as it always was.
  const choice = args.provider?.trim() || args.model?.trim() || args.reasoning?.trim()
    ? resolveChildModel(plugin, {
      parentProviderId: parent.providerId,
      projectId,
      ...(args.provider ? { provider: args.provider } : {}),
      ...(args.model ? { model: args.model } : {}),
      ...(args.reasoning ? { reasoning: args.reasoning } : {}),
    })
    : null;
  if (choice && !choice.ok) return { ok: false, reason: 'unavailable', message: choice.message };
  const providerId = choice?.providerId ?? parent.providerId;

  if (maxUsage !== undefined) {
    const full = findExhaustedWindow(
      await readProviderUsage(plugin, providerId),
      maxUsage,
      choice?.draftModel ?? resolveBlankTabModel(plugin, providerId),
      Date.now(),
    );
    if (full) {
      return {
        ok: false,
        reason: 'usage',
        message: `No thread was started: the plan of provider "${providerId}" is at ${describeUsageWindow(full)}, `
          + `and this role starts none at ${maxUsage}% or more. Name another provider or wait for the reset.\n`
          + await describeProviderUsage(plugin),
      };
    }
  }

  const manager = plugin.getAllViews()
    .map(view => view.getTabManager())
    .filter((candidate): candidate is NonNullable<typeof candidate> => !!candidate)
    .find(candidate => candidate.getAllTabs().some(tab => tab.id === parent.id));
  if (!manager) {
    return { ok: false, reason: 'unavailable', message: 'The chat that asked is no longer open.' };
  }

  const child = await manager.createTab(null, undefined, {
    activate: false,
    // A thread that was asked for is not refused for lack of room, which
    // would leave the parent with a limit only the person can see.
    bypassTabLimit: true,
    projectId,
    providerId,
    ...(choice
      ? { draftModel: choice.draftModel, draftSettings: choice.draftSettings, keepSavedSettings: true,
        ...(choice.reasoning ? { reasoning: choice.reasoning } : {}),
      }
      : {}),
    role: { notePath: rolePath, parent: { conversationId: parentConversationId } },
    ...(args.title?.trim() ? { titleOverride: args.title.trim() } : {}),
  });
  if (!child) {
    return { ok: false, reason: 'unavailable', message: 'The new thread could not be opened.' };
  }
  spend();
  void child.controllers.inputController?.sendMessage({ content: message }).catch(() => undefined);
  const threadId = await waitForConversation(child, 3000) ?? child.id;
  return {
    ok: true,
    threadId,
    title: args.title?.trim() || getThreadRoleName({ notePath: rolePath }),
  };
}
