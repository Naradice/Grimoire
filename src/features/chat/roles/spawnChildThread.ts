import { getOpenProjects } from '../../../core/context/projectScope';
import { getThreadRoleName } from '../../../core/context/threadRole';
import { normalizeWorkingFolder } from '../../../core/context/workingFolder';
import { coreThreadId } from '../../../core/next/CoreExecutionBackend';
import { ProviderSettingsCoordinator } from '../../../core/providers/ProviderSettingsCoordinator';
import type { ProviderId } from '../../../core/providers/types';
import {
  checkThreadSpawn,
  checkThreadSpawnBudget,
  normalizeRolePath,
  parseThreadSpawnPolicy,
  type ThreadSpawnArgs,
  type ThreadSpawnOutcome,
  type ThreadSpawnRefusal,
} from '../../../core/threads/threadSpawn';
import { describeUsageWindow, findExhaustedWindow } from '../../../core/threads/threadUsage';
import type GrimoirePlugin from '../../../main';
import { bindTabToConversation } from '../tabs/bindTabToConversation';
import { resolveBlankTabModel } from '../tabs/tabSettings';
import type { TabData } from '../tabs/types';
import { describeProviderUsage, readProviderUsage } from './childUsage';
import { resolveChildModel } from './resolveChildModel';
import { startCoreChildTurn } from './startCoreChild';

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

function coreThreadIdOf(conversationId: string): string {
  return coreThreadId({ kind: 'conversation', ownerId: conversationId });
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

/**
 * A thread the plugin runs takes its provider's permission mode. Where that mode asks nothing and
 * the person has not allowed it for threads, none is started or messaged. Managed tasks have their
 * own answer, which Core gives.
 */
export function threadWithoutApprovalsRefusal(
  plugin: GrimoirePlugin,
  providerId: ProviderId,
): { readonly ok: false; readonly reason: 'not-allowed'; readonly message: string } | null {
  if (plugin.settings.threadsAllowWithoutApprovals !== false) return null;
  const { permissionMode } = ProviderSettingsCoordinator.getProviderSettingsSnapshot(plugin.settings, providerId);
  return permissionMode === 'full_access'
    ? {
      ok: false,
      reason: 'not-allowed',
      message: 'Nothing was sent: threads may not be run without approvals here. Tell the person: they can '
        + "switch this chat to Safe, or allow it in Grimoire's settings (Advanced).",
    }
    : null;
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

  // Where Core runs managed tasks, it runs the child too; the tab only shows it.
  const core = await plugin.coreThreadMode?.(parent.providerId, providerId);
  const refused = core?.enabled ? null : threadWithoutApprovalsRefusal(plugin, providerId);
  if (refused) return refused;
  const title = args.title?.trim() || getThreadRoleName({ notePath: rolePath });
  const role = { notePath: rolePath, parent: { conversationId: parentConversationId } };
  // Where Core runs the child it judges the plan as it starts it; here nobody else would.
  const gate = core?.enabled ? null : await plugin.getApplicationRuntimeOrNull()?.corePlanGate(
    providerId, choice?.draftModel ?? resolveBlankTabModel(plugin, providerId),
  ) ?? null;
  if (gate?.action === 'refuse') return { ok: false, reason: 'usage', message: `No thread was started: ${gate.message}.` };
  let conversationId: string | null = null;
  if (core?.enabled) {
    const conversation = await plugin.createConversation({
      providerId,
      projectId,
      ...(choice?.draftModel ? { model: choice.draftModel } : {}),
      ...(choice?.reasoning ? { reasoning: choice.reasoning } : {}),
    });
    conversationId = conversation.id;
    await plugin.updateConversation(conversationId, { role, title });
  }

  const child = await manager.createTab(conversationId, undefined, {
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
    role,
    ...(args.title?.trim() ? { titleOverride: args.title.trim() } : {}),
  });
  if (!child) {
    if (conversationId) await plugin.deleteConversation(conversationId);
    return { ok: false, reason: 'unavailable', message: 'The new thread could not be opened.' };
  }
  if (conversationId) {
    const bound = await bindTabToConversation(child, conversationId);
    const started = bound.ok
      ? await startCoreChildTurn(plugin, child, {
        parentConversationId,
        conversationId,
        providerId,
        rolePath,
        title,
        message,
        model: choice?.draftModel ?? resolveBlankTabModel(plugin, providerId),
        reasoning: choice?.reasoning,
      }).catch(() => ({ ok: false as const, reason: 'unavailable', message: 'Core could not be reached.' }))
      : { ok: false as const, reason: 'unavailable', message: 'The new thread could not be loaded.' };
    if (!started.ok) {
      await manager.closeTab(child.id, true);
      await plugin.deleteConversation(conversationId);
      return { ok: false, reason: started.reason as ThreadSpawnRefusal, message: started.message };
    }
    return { ok: true, threadId: conversationId, title, ...(started.warning ? { warning: started.warning } : {}) };
  }
  // Core counts its own starts against the role's budget; this counts the plugin's.
  spend();
  void child.controllers.inputController?.sendMessage({ content: message, fromAgent: true }).catch(() => undefined);
  const threadId = await waitForConversation(child, 3000) ?? child.id;
  if (core?.shadow) {
    plugin.reportShadow?.(parent.providerId, {
      event: 'started',
      operationId: threadId,
      parentThreadId: coreThreadIdOf(parentConversationId),
      childThreadId: coreThreadIdOf(threadId),
    });
  }
  return { ok: true, threadId, title, ...(gate ? { warning: `Plan warning: ${gate.message}.` } : {}) };
}
