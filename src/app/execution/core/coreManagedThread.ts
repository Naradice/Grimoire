import { createHash } from 'node:crypto';

import type { Vault } from 'obsidian';

import { stripRoleFrontmatter } from '@/core/context/threadRole';
import type { CoreHttpClient } from '@/core/next/CoreHttpClient';
import { parseThreadSpawnPolicy } from '@/core/threads/threadSpawn';

/** What registering a role thread needs of Core. */
export type CoreManagedClient = Pick<CoreHttpClient,
  'getA2aSettings' | 'createThread' | 'createProject' | 'createRole' | 'createAgent' | 'updateAgent'
  | 'publishRolePolicy' | 'publishRoleInstructions' | 'bindThreadAgent' | 'getThreadManaged'>;

export interface ManagedRoleThread {
  readonly threadId: string;
  readonly conversationId: string;
  readonly projectId: string | null | undefined;
  readonly rolePath: string;
}

const registered = new Set<string>();

function idOf(prefix: string, ...parts: string[]): string {
  return `${prefix}-${createHash('sha256').update(parts.join('\n')).digest('hex').slice(0, 32)}`;
}

function nameOf(path: string): string {
  return path.split('/').pop()?.replace(/\.md$/i, '') || path;
}

/** Whether this conversation's thread was made an agent's in this run of the plugin. */
export function isRegisteredManagedThread(conversationId: string): boolean {
  return registered.has(conversationId);
}

/** It is there already, which is as good. Anything else shows when the thread is bound. */
async function ensure(make: () => Promise<unknown>): Promise<void> {
  await make().catch(() => undefined);
}

/**
 * Tells Core who a role thread is, when managed tasks are on: its role, what that role may delegate,
 * the agents it may delegate to, and the role notes' words for sessions that have not read them.
 * Core stays the only record of tasks and execution; this publishes what only the vault knows.
 *
 * Returns what to tell the thread about delegating, or `null` when there is nothing to tell.
 */
export async function registerManagedThread(
  client: CoreManagedClient,
  vault: Vault,
  thread: ManagedRoleThread,
): Promise<string | null> {
  if (!(await client.getA2aSettings()).enabled) return null;
  const read = async (path: string): Promise<string | null> => {
    const file = vault.getFileByPath(path);
    return file ? vault.cachedRead(file) : null;
  };
  const note = await read(thread.rolePath);
  if (note === null) return null;

  const projectId = idOf('project', thread.projectId ?? '');
  await ensure(() => client.createProject({ id: projectId, name: thread.projectId ?? 'Vault' }));

  const publishRole = async (path: string, text: string): Promise<string> => {
    const roleId = idOf('role', path);
    await ensure(() => client.createRole({ id: roleId, name: nameOf(path), knowledgeRefPath: path }));
    await client.publishRoleInstructions(roleId, stripRoleFrontmatter(text).trim());
    return roleId;
  };
  const roleId = await publishRole(thread.rolePath, note);

  const rules = parseThreadSpawnPolicy(note)?.rules ?? [];
  const delegates: string[] = [];
  const allowed: { role: string; max: number }[] = [];
  for (const rule of rules) {
    const childNote = await read(rule.role);
    if (childNote === null) continue;
    const childRoleId = await publishRole(rule.role, childNote);
    const agentId = idOf('agent', projectId, rule.role);
    await ensure(() => client.createAgent({ id: agentId, name: nameOf(rule.role), projectId, roleId: childRoleId }));
    allowed.push({ role: childRoleId, max: rule.max });
    delegates.push(`${agentId} (${nameOf(rule.role)})`);
  }
  await client.publishRolePolicy(roleId, {
    document: { delegation: { allowed_roles: allowed } },
    sourceHash: idOf('note', note),
    sourcePath: thread.rolePath,
  });

  const agentId = idOf('agent', thread.conversationId);
  await ensure(() => client.createAgent({ id: agentId, name: nameOf(thread.rolePath), projectId, roleId }));
  await ensure(() => client.updateAgent(agentId, { roleId }));
  await ensure(() => client.createThread({ threadId: thread.threadId }));
  await client.bindThreadAgent(thread.threadId, agentId);
  registered.add(thread.conversationId);
  return delegates.length
    ? `\n\nTo hand work to another role, use delegate_task with assigneeAgent: ${delegates.join(', ')}. `
      + 'You are woken when it needs you; do not wait or poll.'
    : null;
}
