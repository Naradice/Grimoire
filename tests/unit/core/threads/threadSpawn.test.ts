import {
  checkThreadSpawn,
  normalizeRolePath,
  parseThreadSpawnPolicy,
} from '@/core/threads/threadSpawn';

const NOTE = [
  '---',
  'tags: [role]',
  'spawn:',
  '  - role: Process/Role Developer',
  '    max: 2',
  '  - role: Process\\Role QA.md',
  '---',
  '# PM',
].join('\n');

describe('thread spawn policy', () => {
  it('reads the roles a note allows, and how many at once', () => {
    expect(parseThreadSpawnPolicy(NOTE)).toEqual({
      rules: [
        { role: 'Process/Role Developer.md', max: 2 },
        { role: 'Process/Role QA.md', max: 1 },
      ],
    });
  });

  it('allows nothing where the note says nothing, or cannot be read', () => {
    expect(parseThreadSpawnPolicy('# PM')).toBeNull();
    expect(parseThreadSpawnPolicy('---\ntags: [role]\n---\n# PM')).toBeNull();
    expect(parseThreadSpawnPolicy('---\nspawn: [\n---\n')).toBeNull();
    expect(parseThreadSpawnPolicy('---\nspawn:\n  - role: A\n    max: 0\n---\n')).toBeNull();
  });

  it('names a role the same way however it was written', () => {
    expect(normalizeRolePath(' \\Process\\Role QA ')).toBe('Process/Role QA.md');
  });

  describe('checking a start', () => {
    const policy = parseThreadSpawnPolicy(NOTE);

    it('lets one start while the role is under its limit', () => {
      expect(checkThreadSpawn(policy, 'Process/Role Developer', new Map([['Process/Role Developer.md', 1]])))
        .toMatchObject({ ok: true, rule: { max: 2 } });
    });

    it('refuses at the limit, saying why', () => {
      expect(checkThreadSpawn(policy, 'Process/Role QA.md', new Map([['Process/Role QA.md', 1]])))
        .toMatchObject({ ok: false, reason: 'limit' });
    });

    it('refuses a role the note does not list', () => {
      expect(checkThreadSpawn(policy, 'Process/Role PM.md', new Map()))
        .toMatchObject({ ok: false, reason: 'not-allowed', message: expect.stringContaining('Role QA.md') });
      expect(checkThreadSpawn(null, 'Process/Role QA.md', new Map()))
        .toMatchObject({ ok: false, reason: 'not-allowed' });
    });
  });
});
