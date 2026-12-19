/**
 * What one thread is there to do: a note that describes the role, a few words
 * of its own, or both.
 *
 * It belongs to the thread rather than to an instruction file, because a thread
 * working below another would read that file too.
 */
export interface ThreadRole {
  /** Vault-relative path of the note describing the role. */
  notePath?: string;
  /** Written for this thread, after the note. */
  instructions?: string;
  /** The revision the agent has answered a turn with; absent until it has one. */
  delivered?: string;
  /**
   * The conversation that started this thread, where one did. Kept with the
   * role because it is persisted, copied and cleared exactly as the role is,
   * and a thread's place under another is part of what it is for.
   */
  parent?: { conversationId: string };
}

/** The role as one turn carries it: in full, or only as a reminder. */
export interface ThreadRoleTurnContext {
  name: string;
  notePath?: string;
  revision: string;
  /** Absent once the agent has been given this revision. */
  body?: string;
  /**
   * The local date and time as the turn goes out. An agent has the date and no
   * clock, so it guesses the hour, and a turn that runs for a long time makes the
   * guess worse; it is given with every turn, and the role has already been given.
   */
  now?: string;
}

function trimmed(value: unknown): string {
  return typeof value === 'string' ? value.trim() : '';
}

/** `undefined` for anything that gives a thread nothing to do. */
export function normalizeThreadRole(value: unknown): ThreadRole | undefined {
  if (typeof value !== 'object' || value === null) return undefined;
  const input = value as Record<string, unknown>;
  const notePath = trimmed(input.notePath).replace(/\\/g, '/').replace(/^\/+/, '');
  const instructions = trimmed(input.instructions);
  const delivered = trimmed(input.delivered);
  const parentValue = typeof input.parent === 'object' && input.parent !== null
    ? trimmed((input.parent as Record<string, unknown>).conversationId)
    : '';
  if (!notePath && !instructions) return undefined;
  return {
    ...(parentValue ? { parent: { conversationId: parentValue } } : {}),
    ...(notePath ? { notePath } : {}),
    ...(instructions ? { instructions } : {}),
    ...(delivered ? { delivered } : {}),
  };
}

/** The note's name, where there is a note. */
export function getThreadRoleName(role: ThreadRole): string {
  return role.notePath?.split('/').pop()?.replace(/\.md$/i, '') ?? '';
}

export function stripRoleFrontmatter(note: string): string {
  return note.replace(/^\uFEFF?---\r?\n[\s\S]*?\r?\n---[ \t]*(\r?\n|$)/, '');
}

/** FNV-1a: enough to notice that a role has been edited. */
function revisionOf(text: string): string {
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index += 1) {
    hash = Math.imul(hash ^ text.charCodeAt(index), 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, '0');
}

/**
 * The whole role goes with a turn until the agent has answered one that carried
 * it, and again after any edit. Later turns only name it, so a long role is not
 * paid for again on every message.
 */
export function buildThreadRoleContext(
  role: ThreadRole,
  note: string | null,
  hasAnswer: boolean,
): ThreadRoleTurnContext {
  const body = [note === null ? '' : stripRoleFrontmatter(note).trim(), role.instructions ?? '']
    .filter(Boolean)
    .join('\n\n');
  const revision = revisionOf(`${role.notePath ?? ''}\n${body}`);
  const given = hasAnswer && role.delivered === revision;
  return {
    name: getThreadRoleName(role),
    ...(role.notePath ? { notePath: role.notePath } : {}),
    revision,
    ...(given ? {} : { body }),
  };
}
