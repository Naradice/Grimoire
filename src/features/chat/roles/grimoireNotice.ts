/** What every notice from Grimoire begins with, so a person's own message is told from one. */
export const GRIMOIRE_NOTICE_PREFIX = '[Grimoire] ';

export function isGrimoireNotice(content: string): boolean {
  return content.startsWith(GRIMOIRE_NOTICE_PREFIX);
}
