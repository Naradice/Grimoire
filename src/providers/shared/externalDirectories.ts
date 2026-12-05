/** The folders outside the vault a turn names, once each. */
export function externalDirectories(paths: readonly string[] | undefined): string[] {
  return [...new Set((paths ?? []).filter(value => value.trim().length > 0))];
}
