/**
 * The opt-in that lets Auto-approve answer the permission prompts a provider
 * still raises.
 *
 * Provider-neutral because two providers ask it — Claude Code's `canUseTool`
 * and Gemini CLI's ACP `session/request_permission` — and the answer must be
 * the same question in both: the mode is Auto-approve *and* the person turned
 * the setting on. Safe and Plan never qualify, whatever the setting says.
 *
 * Only permissions. A question for the person is not a permission, and every
 * caller routes questions away before it asks this.
 */
export function autoApprovesPermissions(
  settings: { readonly autoApprovePermissions?: unknown },
  permissionMode: string | undefined,
): boolean {
  return permissionMode === 'full_access' && settings.autoApprovePermissions === true;
}

/** How much of what was allowed the chat line keeps. */
const MAX_DETAIL_LENGTH = 120;

/**
 * The line a conversation keeps for a permission nobody was shown.
 *
 * Markdown, because a notice is appended to the assistant's text: the tool and
 * what it was given go in code spans so a command full of `*` or `_` reads as
 * itself rather than as formatting, and the detail is cut short so a long
 * script does not become the answer.
 */
export function describeAutoApproval(toolName: string, detail?: string): string {
  const tool = codeSpan(toolName.trim() || 'tool');
  const summary = detail ? shorten(detail) : '';
  return summary
    ? `Auto-approved ${tool}: ${codeSpan(summary)}`
    : `Auto-approved ${tool}`;
}

function shorten(text: string): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  return flat.length > MAX_DETAIL_LENGTH
    ? `${flat.slice(0, MAX_DETAIL_LENGTH - 1)}…`
    : flat;
}

function codeSpan(text: string): string {
  const runs = text.match(/`+/g) ?? [];
  const longest = runs.reduce((max, run) => Math.max(max, run.length), 0);
  const fence = '`'.repeat(longest + 1);
  const padded = longest > 0 ? ` ${text} ` : text;
  return `${fence}${padded}${fence}`;
}
