import { isGeminiFolderTrusted } from '@/providers/gemini/runtime/geminiFolderTrust';

/**
 * Gemini CLI starts no stdio MCP server in a folder it does not trust (T-127).
 * These are the CLI's rules as read from its 0.73.0 source.
 */
describe('isGeminiFolderTrusted', () => {
  const home = 'C:\\Users\\person';
  const userDir = 'C:\\Users\\person\\.gemini';

  function sources(files: Record<string, string>, env: Record<string, string> = {}) {
    return {
      env,
      homeDir: home,
      platform: 'win32' as const,
      readFile: (filePath: string) => files[filePath.replace(/\//g, '\\')],
      realPath: (filePath: string) => filePath,
    };
  }

  it('does not trust a folder no rule names, which is where the vault was', () => {
    const files = { [`${userDir}\\trustedFolders.json`]: '{ "c:/users/person/other-work": "TRUST_FOLDER" }' };
    expect(isGeminiFolderTrusted('C:\\Users\\person\\Dropbox\\notebooks', sources(files))).toBe(false);
  });

  it('does not trust anything when there is no trusted folders file', () => {
    expect(isGeminiFolderTrusted('C:\\vault', sources({}))).toBe(false);
  });

  it('trusts a folder under a trusted one, ignoring case and slashes', () => {
    const files = { [`${userDir}\\trustedFolders.json`]: '{ "c:/users/person/dropbox/notebooks": "TRUST_FOLDER" }' };
    expect(isGeminiFolderTrusted('C:\\Users\\person\\Dropbox\\notebooks', sources(files))).toBe(true);
    expect(isGeminiFolderTrusted('C:\\Users\\person\\Dropbox\\notebooks\\Development\\x', sources(files))).toBe(true);
    expect(isGeminiFolderTrusted('C:\\Users\\person\\Dropbox\\notebooks2', sources(files))).toBe(false);
  });

  it('lets TRUST_PARENT cover the parent and the longest rule win', () => {
    const files = {
      [`${userDir}\\trustedFolders.json`]: JSON.stringify({
        'C:\\work\\repo': 'TRUST_PARENT',
        'C:\\work\\secret': 'DO_NOT_TRUST',
      }),
    };
    expect(isGeminiFolderTrusted('C:\\work\\other', sources(files))).toBe(true);
    expect(isGeminiFolderTrusted('C:\\work\\secret\\inner', sources(files))).toBe(false);
  });

  it('trusts every folder when folder trust is turned off, the system file over the user file', () => {
    const off = { [`${userDir}\\settings.json`]: '{ // comment\n "security": { "folderTrust": { "enabled": false } } }' };
    expect(isGeminiFolderTrusted('C:\\vault', sources(off))).toBe(true);
    const systemOn = {
      ...off,
      'C:\\ProgramData\\gemini-cli\\settings.json': '{ "security": { "folderTrust": { "enabled": true } } }',
    };
    expect(isGeminiFolderTrusted('C:\\vault', sources(systemOn))).toBe(false);
  });

  it('follows the environment the CLI is launched with', () => {
    const trusted = { [`${userDir}\\trustedFolders.json`]: '{ "C:\\\\vault": "TRUST_FOLDER" }' };
    expect(isGeminiFolderTrusted('C:\\vault', sources({}, { GEMINI_CLI_TRUST_WORKSPACE: 'true' }))).toBe(true);
    expect(isGeminiFolderTrusted('C:\\vault', sources(trusted))).toBe(true);
    expect(isGeminiFolderTrusted('C:\\vault', sources(trusted, { GEMINI_RESTRICTED_MODE: 'true' }))).toBe(false);
    expect(isGeminiFolderTrusted('C:\\vault', sources({
      'D:\\elsewhere\\trusted.json': '{ "C:\\\\vault": "TRUST_FOLDER" }',
    }, { GEMINI_CLI_TRUSTED_FOLDERS_PATH: 'D:\\elsewhere\\trusted.json' }))).toBe(true);
  });
});
