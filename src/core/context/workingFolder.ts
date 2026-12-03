/** A vault-relative folder, or `''` for anything that is not one. */
export function normalizeWorkingFolder(value: unknown): string {
  if (typeof value !== 'string') return '';
  const segments = value.trim().replace(/\\/g, '/').split('/').filter(Boolean);
  const leavesVault = segments.some(segment => segment === '.' || segment === '..')
    || /^[a-z]:/i.test(segments[0] ?? '');
  return leavesVault ? '' : segments.join('/');
}
