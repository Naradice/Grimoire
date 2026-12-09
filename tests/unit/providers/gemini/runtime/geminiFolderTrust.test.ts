import { readGeminiFolderTrust } from '@/providers/gemini/runtime/geminiFolderTrust';

/**
 * Gemini CLI starts no stdio MCP server in a folder it does not trust (T-127).
 * These are the CLI's rules as read from its 0.73.0 source; where Grimoire's
 * reading could differ from the CLI's, the answer is `unknown` (T-129).
 */
describe('readGeminiFolderTrust', () => {
  const home = 'C:\\Users\\person';
  const userDir = 'C:\\Users\\person\\.gemini';
  const rulesFile = `${userDir}\\trustedFolders.json`;
  const systemDir = 'C:\\ProgramData\\gemini-cli';

  function sources(files: Record<string, string>, env: Record<string, string> = {}) {
    return {
      env,
      homeDir: home,
      platform: 'win32' as const,
      readFile: (filePath: string) => files[filePath.replace(/\//g, '\\')],
      realPath: (filePath: string) => filePath,
    };
  }

  const trustOff = '{ "security": { "folderTrust": { "enabled": false } } }';
  const trustOn = '{ "security": { "folderTrust": { "enabled": true } } }';

  it('does not trust a folder no rule names, which is where the vault was', () => {
    const files = { [rulesFile]: '{ "c:/users/person/other-work": "TRUST_FOLDER" }' };
    expect(readGeminiFolderTrust('C:\\Users\\person\\Dropbox\\notebooks', sources(files))).toBe('untrusted');
  });

  it('does not trust anything when there is no trusted folders file', () => {
    expect(readGeminiFolderTrust('C:\\vault', sources({}))).toBe('untrusted');
  });

  it('trusts a folder under a trusted one, ignoring case and slashes', () => {
    const files = { [rulesFile]: '{ "c:/users/person/dropbox/notebooks": "TRUST_FOLDER" }' };
    expect(readGeminiFolderTrust('C:\\Users\\person\\Dropbox\\notebooks', sources(files))).toBe('trusted');
    expect(readGeminiFolderTrust('C:\\Users\\person\\Dropbox\\notebooks\\Development\\x', sources(files))).toBe('trusted');
    expect(readGeminiFolderTrust('C:\\Users\\person\\Dropbox\\notebooks2', sources(files))).toBe('untrusted');
  });

  it('lets TRUST_PARENT cover the parent and the longest rule win', () => {
    const files = {
      [rulesFile]: JSON.stringify({
        'C:\\work\\repo': 'TRUST_PARENT',
        'C:\\work\\secret': 'DO_NOT_TRUST',
      }),
    };
    expect(readGeminiFolderTrust('C:\\work\\other', sources(files))).toBe('trusted');
    expect(readGeminiFolderTrust('C:\\work\\secret\\inner', sources(files))).toBe('untrusted');
  });

  it('compares rules by their length after the CLI normalises them', () => {
    // Raw, the first key is the longer; normalised ("c:/work/a"), the second is.
    const files = {
      [rulesFile]: JSON.stringify({
        'C:\\work\\a\\b\\..\\.\\': 'TRUST_FOLDER',
        'C:\\work\\a\\c\\..': 'DO_NOT_TRUST',
        'C:\\work': 'TRUST_FOLDER',
      }),
    };
    // Both normalise to c:/work/a; the later one replaces the earlier, as in the CLI.
    expect(readGeminiFolderTrust('C:\\work\\a', sources(files))).toBe('untrusted');
    const lengths = {
      [rulesFile]: JSON.stringify({
        'C:\\work\\x\\..\\..\\work': 'DO_NOT_TRUST',
        'C:\\work\\a': 'TRUST_FOLDER',
      }),
    };
    // Raw, the DO_NOT_TRUST key ("C:\work\x\..\..\work") is longer; normalised it is "c:/work".
    expect(readGeminiFolderTrust('C:\\work\\a', sources(lengths))).toBe('trusted');
  });

  describe('security.folderTrust.enabled, merged as the CLI merges it', () => {
    it('trusts every folder when the user turns it off', () => {
      const off = { [`${userDir}\\settings.json`]: `{ // comment\n ${trustOff.slice(1)}` };
      expect(readGeminiFolderTrust('C:\\vault', sources(off))).toBe('trusted');
    });

    it('reads the system file above the user file, and does not guess when it changes the answer', () => {
      const files = {
        [`${userDir}\\settings.json`]: trustOff,
        [`${systemDir}\\settings.json`]: trustOn,
      };
      expect(readGeminiFolderTrust('C:\\vault', sources(files))).toBe('unknown');
    });

    it('reads system-defaults.json beside the system settings, below the user file', () => {
      // Found, and it changes the answer, which the CLI may skip it from (T-131).
      const defaultsOff = { [`${systemDir}\\system-defaults.json`]: trustOff };
      expect(readGeminiFolderTrust('C:\\vault', sources(defaultsOff))).toBe('unknown');
      const userOn = { ...defaultsOff, [`${userDir}\\settings.json`]: trustOn };
      expect(readGeminiFolderTrust('C:\\vault', sources(userOn))).toBe('untrusted');
    });

    it('finds system-defaults.json where the environment says', () => {
      const files = { 'D:\\admin\\defaults.json': trustOff };
      expect(readGeminiFolderTrust('C:\\vault', sources(files, {
        GEMINI_CLI_SYSTEM_DEFAULTS_PATH: 'D:\\admin\\defaults.json',
      }))).toBe('unknown');
      // Without its own variable, beside a moved system settings file.
      expect(readGeminiFolderTrust('C:\\vault', sources({ 'D:\\admin\\system-defaults.json': trustOff }, {
        GEMINI_CLI_SYSTEM_SETTINGS_PATH: 'D:\\admin\\settings.json',
      }))).toBe('unknown');
    });

    it('uses the other systems\' folders', () => {
      const linux = {
        env: {},
        homeDir: '/home/person',
        platform: 'linux' as const,
        readFile: (filePath: string) => (filePath === '/etc/gemini-cli/system-defaults.json' ? trustOff : undefined),
        realPath: (filePath: string) => filePath,
      };
      expect(readGeminiFolderTrust('/vault', linux)).toBe('unknown');
      const mac = {
        ...linux,
        homeDir: '/Users/person',
        platform: 'darwin' as const,
        readFile: (filePath: string) => (
          filePath === '/Library/Application Support/GeminiCli/system-defaults.json' ? trustOff : undefined
        ),
      };
      expect(readGeminiFolderTrust('/vault', mac)).toBe('unknown');
    });

    it('does not guess at a setting that is not a boolean or a file that does not parse', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${userDir}\\settings.json`]: '{ "security": { "folderTrust": { "enabled": "$TRUST" } } }',
      }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${systemDir}\\system-defaults.json`]: '{ "security": ',
      }))).toBe('unknown');
    });
  });

  describe('a system file the CLI may skip as unsafe (T-131)', () => {
    // The CLI reads the system and system-defaults files only when their owner
    // and write access are safe, which Windows' default C:\ProgramData never is.
    // Grimoire does not check, so a system file that changes the answer is unknown.
    const trusted = { [rulesFile]: '{ "C:\\\\vault": "TRUST_FOLDER" }' };

    it('is unknown when only system-defaults turns folder trust off', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${systemDir}\\system-defaults.json`]: trustOff,
      }))).toBe('unknown');
    });

    it('is unknown when the system file turns on what the user file turned off', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${userDir}\\settings.json`]: trustOff,
        [`${systemDir}\\settings.json`]: trustOn,
      }))).toBe('unknown');
    });

    it('reads as before when the system files do not change the answer', () => {
      // The same as the schema default: the rules decide.
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${systemDir}\\settings.json`]: trustOn,
        [`${systemDir}\\system-defaults.json`]: trustOn,
      }))).toBe('untrusted');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, [`${systemDir}\\settings.json`]: trustOn,
      }))).toBe('trusted');
      // The user file decides either way.
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${systemDir}\\system-defaults.json`]: trustOff,
        [`${userDir}\\settings.json`]: trustOn,
      }))).toBe('untrusted');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        [`${systemDir}\\settings.json`]: trustOff,
        [`${userDir}\\settings.json`]: trustOff,
      }))).toBe('trusted');
      // A system file that says nothing about folder trust.
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, [`${systemDir}\\settings.json`]: '{ "ui": { "theme": "Default" } }',
      }))).toBe('trusted');
    });
  });

  describe('a trusted folders file the CLI would stop on', () => {
    it('is unknown when it does not parse or is not an object', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources({ [rulesFile]: '{ "C:\\\\vault": ' }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources({ [rulesFile]: '[]' }))).toBe('unknown');
    });

    it('is unknown with a trust level the CLI does not know, even beside a rule that would decide', () => {
      const files = { [rulesFile]: JSON.stringify({ 'C:\\': 'TRUST_FOLDER', 'D:\\x': 'TRUST' }) };
      expect(readGeminiFolderTrust('C:\\vault', sources(files))).toBe('unknown');
    });

    it('is unknown when it is there and cannot be read', () => {
      const unreadable = {
        ...sources({}),
        readFile: (filePath: string) => {
          if (filePath === rulesFile) throw Object.assign(new Error('denied'), { code: 'EACCES' });
          return undefined;
        },
      };
      expect(readGeminiFolderTrust('C:\\vault', unreadable)).toBe('unknown');
    });
  });

  describe('where the trusted folders file is (Storage.getTrustedFoldersPath)', () => {
    const mac = (files: Record<string, string>, env: Record<string, string>) => ({
      env,
      homeDir: '/Users/person',
      platform: 'darwin' as const,
      readFile: (filePath: string) => files[filePath],
      realPath: (filePath: string) => filePath,
    });

    it('reads ~/.cache/.gemini under SANDBOX=sandbox-exec, ~/.gemini otherwise', () => {
      const files = {
        '/Users/person/.gemini/trustedFolders.json': '{ "/vault": "DO_NOT_TRUST" }',
        '/Users/person/.cache/.gemini/trustedFolders.json': '{ "/vault": "TRUST_FOLDER" }',
      };
      expect(readGeminiFolderTrust('/vault', mac(files, { SANDBOX: 'sandbox-exec' }))).toBe('trusted');
      expect(readGeminiFolderTrust('/vault', mac(files, {}))).toBe('untrusted');
      // A container sandbox keeps the usual folder.
      expect(readGeminiFolderTrust('/vault', mac(files, { SANDBOX: 'gemini-sandbox' }))).toBe('untrusted');
    });

    it('takes the home folder from the environment the CLI is given', () => {
      const files = { '/elsewhere/.cache/.gemini/trustedFolders.json': '{ "/vault": "TRUST_FOLDER" }' };
      expect(readGeminiFolderTrust('/vault', mac(files, { SANDBOX: 'sandbox-exec', HOME: '/elsewhere' }))).toBe('trusted');
      expect(readGeminiFolderTrust('/vault', mac(files, {
        SANDBOX: 'sandbox-exec', GEMINI_CLI_HOME: '/elsewhere', HOME: '/Users/person',
      }))).toBe('trusted');
    });

    it('keeps GEMINI_CLI_TRUSTED_FOLDERS_PATH as an explicit override, sandbox or not', () => {
      const files = { '/admin/trusted.json': '{ "/vault": "TRUST_FOLDER" }' };
      const env = { GEMINI_CLI_TRUSTED_FOLDERS_PATH: '/admin/trusted.json' };
      expect(readGeminiFolderTrust('/vault', mac(files, env))).toBe('trusted');
      expect(readGeminiFolderTrust('/vault', mac(files, { ...env, SANDBOX: 'sandbox-exec' }))).toBe('trusted');
    });
  });

  describe('a sandbox the CLI would start and relaunch itself in', () => {
    const trusted = { [rulesFile]: '{ "C:\\\\vault": "TRUST_FOLDER" }' };

    it('is unknown when the environment or a settings file turns one on', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources(trusted, { GEMINI_SANDBOX: 'true' }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources(trusted, { GEMINI_SANDBOX: 'docker' }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, [`${userDir}\\settings.json`]: '{ "tools": { "sandbox": true } }',
      }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, [`${systemDir}\\settings.json`]: '{ "tools": { "sandbox": { "enabled": true } } }',
      }))).toBe('unknown');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, 'C:\\vault\\.gemini\\settings.json': '{ "tools": { "sandbox": "docker" } }',
      }))).toBe('unknown');
    });

    it('reads as usual when the sandbox is off, or the CLI is already in one', () => {
      expect(readGeminiFolderTrust('C:\\vault', sources(trusted, { GEMINI_SANDBOX: 'false' }))).toBe('trusted');
      expect(readGeminiFolderTrust('C:\\vault', sources({
        ...trusted, [`${userDir}\\settings.json`]: '{ "tools": { "sandbox": { "enabled": false } } }',
      }))).toBe('trusted');
      expect(readGeminiFolderTrust('C:\\vault', sources(trusted, {
        GEMINI_SANDBOX: 'true', SANDBOX: 'gemini-sandbox',
      }))).toBe('trusted');
    });
  });

  it('follows the environment the CLI is launched with', () => {
    const trusted = { [rulesFile]: '{ "C:\\\\vault": "TRUST_FOLDER" }' };
    expect(readGeminiFolderTrust('C:\\vault', sources({}, { GEMINI_CLI_TRUST_WORKSPACE: 'true' }))).toBe('trusted');
    expect(readGeminiFolderTrust('C:\\vault', sources(trusted))).toBe('trusted');
    expect(readGeminiFolderTrust('C:\\vault', sources(trusted, { GEMINI_RESTRICTED_MODE: 'true' }))).toBe('untrusted');
    expect(readGeminiFolderTrust('C:\\vault', sources({
      'D:\\elsewhere\\trusted.json': '{ "C:\\\\vault": "TRUST_FOLDER" }',
    }, { GEMINI_CLI_TRUSTED_FOLDERS_PATH: 'D:\\elsewhere\\trusted.json' }))).toBe('trusted');
    // USERPROFILE is where the CLI's os.homedir() looks on Windows.
    expect(readGeminiFolderTrust('C:\\vault', sources({
      'E:\\profile\\.gemini\\trustedFolders.json': '{ "C:\\\\vault": "TRUST_FOLDER" }',
    }, { USERPROFILE: 'E:\\profile' }))).toBe('trusted');
  });
});
