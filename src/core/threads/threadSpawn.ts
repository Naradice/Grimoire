import { parse as parseYaml } from 'yaml';

/**
 * What a thread may start below itself, as its role note says it.
 *
 * A role note carries the rule in its own frontmatter, so the person who writes
 * the role also writes its reach, and a role with no `spawn` list starts
 * nothing:
 *
 *     spawn:
 *       - role: Development/Process/Role Developer.md
 *         max: 2
 *
 * `max` is how many threads of that role may be working at once, which is a
 * limit the agent cannot be trusted to count for itself. A note may also say
 * `spawn_budget: 10`: how many threads may be started in all since a person
 * last wrote to the thread, so a loop of starts ends without anyone watching.
 * And `spawn_max_usage: 90`: no thread is started on a provider that has used
 * that percentage of a plan window.
 */
export interface ThreadSpawnRule {
  /** Vault-relative path of the role note a child may be given. */
  readonly role: string;
  /** How many children with this role may be working at once. */
  readonly max: number;
}

export interface ThreadSpawnPolicy {
  readonly rules: readonly ThreadSpawnRule[];
  /** Starts allowed since a person last wrote to the thread; absent is no limit. */
  readonly budget?: number;
  /** Percent of a plan window, 1-100, from which no thread is started; absent is no cap. */
  readonly maxUsage?: number;
}

/** What a thread asks for when it starts a child. */
export interface ThreadSpawnArgs {
  /** Role note path for the child. */
  readonly role: string;
  /** The child's first message. A child knows nothing of the conversation above it. */
  readonly message: string;
  readonly title?: string;
  /**
   * Vault-relative folder of an open project to start the thread in. Left out,
   * the thread is filed where the one that started it is.
   */
  readonly folder?: string;
  /** Id of the provider to run the thread on. Left out, the caller's. */
  readonly provider?: string;
  /** Model of that provider. Left out, the one a new chat of it starts with. */
  readonly model?: string;
  /** Reasoning level of that model. Left out, the CLI's own default. */
  readonly reasoning?: string;
}

export type ThreadSpawnRefusal = 'not-allowed' | 'limit' | 'budget' | 'role-missing' | 'usage' | 'unavailable';

export type ThreadSpawnOutcome =
  | { readonly ok: true; readonly threadId: string; readonly title: string; readonly warning?: string }
  | { readonly ok: false; readonly reason: ThreadSpawnRefusal; readonly message: string };

/** Asks the host to start a child below the thread that is calling. */
export interface ThreadSpawner {
  (args: ThreadSpawnArgs): Promise<ThreadSpawnOutcome>;
  /**
   * The providers, models and reasoning levels a start may name, as text for
   * the agent. `list_thread_models` is offered where this is present.
   */
  readonly listModels?: () => string | Promise<string>;
}

/**
 * The name of an external A2A agent, where a `spawn` rule or `handoff_to` names one instead of a role note:
 * `a2a:<name>`, as the person registered it in Settings. Managed tasks only.
 */
export function externalAgentName(role: string): string | null {
  return /^a2a:([A-Za-z0-9._-]{1,64})$/.exec(role.trim())?.[1] ?? null;
}

export function normalizeRolePath(path: string): string {
  if (externalAgentName(path) !== null) return path.trim();
  const flat = path.trim().replace(/\\/g, '/').replace(/^\/+/, '');
  return /\.md$/i.test(flat) ? flat : `${flat}.md`;
}

/** The frontmatter block of a note, or null where there is none. */
function frontmatterOf(note: string): string | null {
  const match = /^\uFEFF?---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(note);
  return match ? match[1] : null;
}

/** Null where the note allows nothing, including where its frontmatter cannot be read. */
export function parseThreadSpawnPolicy(note: string): ThreadSpawnPolicy | null {
  const block = frontmatterOf(note);
  if (block === null) return null;
  let data: unknown;
  try {
    data = parseYaml(block);
  } catch {
    return null;
  }
  const list = typeof data === 'object' && data !== null
    ? (data as Record<string, unknown>).spawn
    : undefined;
  if (!Array.isArray(list)) return null;
  const rules: ThreadSpawnRule[] = [];
  for (const entry of list) {
    if (typeof entry !== 'object' || entry === null) continue;
    const { role, max } = entry as Record<string, unknown>;
    if (typeof role !== 'string' || !role.trim()) continue;
    const limit = typeof max === 'number' && Number.isFinite(max) ? Math.floor(max) : 1;
    if (limit < 1) continue;
    rules.push({ role: normalizeRolePath(role), max: limit });
  }
  if (rules.length === 0) return null;
  const rawBudget = (data as Record<string, unknown>).spawn_budget;
  const budget = typeof rawBudget === 'number' && Number.isFinite(rawBudget) && rawBudget >= 1
    ? Math.floor(rawBudget)
    : undefined;
  const rawUsage = (data as Record<string, unknown>).spawn_max_usage;
  const maxUsage = typeof rawUsage === 'number' && rawUsage >= 1 && rawUsage <= 100 ? rawUsage : undefined;
  return {
    rules,
    ...(budget === undefined ? {} : { budget }),
    ...(maxUsage === undefined ? {} : { maxUsage }),
  };
}

/**
 * How a role works with others under managed tasks, from the same frontmatter:
 *
 *     handoff_to: Development/Process/Role QA.md   # a finished task goes on to this role
 *     handoff_brief: Test what was built.
 *     group_sync: any                              # all (default), any or manual
 *     wake_debounce_ms: 5000                       # completions this close together wake once
 */
export interface RoleCollaboration {
  readonly handoffTo?: string;
  readonly handoffBrief?: string;
  readonly groupSync?: 'all' | 'any' | 'manual';
  readonly wakeDebounceMs?: number;
}

export function parseRoleCollaboration(note: string): RoleCollaboration {
  const block = frontmatterOf(note);
  if (block === null) return {};
  let data: unknown;
  try {
    data = parseYaml(block);
  } catch {
    return {};
  }
  if (typeof data !== 'object' || data === null) return {};
  const { handoff_to: to, handoff_brief: brief, group_sync: sync, wake_debounce_ms: wait } =
    data as Record<string, unknown>;
  return {
    ...(typeof to === 'string' && to.trim() ? { handoffTo: normalizeRolePath(to) } : {}),
    ...(typeof brief === 'string' && brief.trim() ? { handoffBrief: brief.trim() } : {}),
    ...(sync === 'all' || sync === 'any' || sync === 'manual' ? { groupSync: sync } : {}),
    ...(typeof wait === 'number' && Number.isFinite(wait) && wait >= 0 && wait <= 60_000
      ? { wakeDebounceMs: Math.floor(wait) }
      : {}),
  };
}

/** Whether the thread has started as many as it may since a person last wrote to it. */
export function checkThreadSpawnBudget(
  policy: ThreadSpawnPolicy | null,
  startedSinceHuman: number,
): { readonly ok: true } | { readonly ok: false; readonly message: string } {
  if (!policy?.budget || startedSinceHuman < policy.budget) return { ok: true };
  return {
    ok: false,
    message: `${startedSinceHuman} thread(s) have been started since the person last wrote to this thread (at most ${policy.budget}). `
      + 'Stop starting threads and tell the person where things stand.',
  };
}

export type ThreadSpawnCheck =
  | { readonly ok: true; readonly rule: ThreadSpawnRule }
  | { readonly ok: false; readonly reason: 'not-allowed' | 'limit'; readonly message: string };

/**
 * Whether one more child of this role may start.
 *
 * `working` is how many children of each role are working now, keyed by
 * normalized role path.
 */
export function checkThreadSpawn(
  policy: ThreadSpawnPolicy | null,
  role: string,
  working: ReadonlyMap<string, number>,
): ThreadSpawnCheck {
  const wanted = normalizeRolePath(role);
  const rule = policy?.rules.find(candidate => candidate.role === wanted);
  if (!policy || !rule) {
    const allowed = policy?.rules.map(candidate => candidate.role).join(', ');
    return {
      ok: false,
      reason: 'not-allowed',
      message: allowed
        ? `This thread may only start threads with these roles: ${allowed}.`
        : 'This thread\'s role does not allow starting other threads.',
    };
  }
  const running = working.get(wanted) ?? 0;
  if (running >= rule.max) {
    return {
      ok: false,
      reason: 'limit',
      message: `${running} thread(s) with this role are already working (at most ${rule.max}). Start it after one finishes.`,
    };
  }
  return { ok: true, rule };
}
