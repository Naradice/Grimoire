import {
  checkThreadSpawn,
  checkThreadSpawnBudget,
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

  it('reads the budget a note sets, and ignores one that is not a count', () => {
    const withBudget = (value: string) => `---
spawn:
  - role: R.md
spawn_budget: ${value}
---
`;

    expect(parseThreadSpawnPolicy(withBudget('10'))?.budget).toBe(10);
    expect(parseThreadSpawnPolicy(withBudget('0'))?.budget).toBeUndefined();
    expect(parseThreadSpawnPolicy(withBudget('many'))?.budget).toBeUndefined();
  });

  it('reads the share of a plan above which no thread is started', () => {
    const withLimit = (value: string) => `---\nspawn:\n  - role: A\nspawn_max_usage: ${value}\n---\n`;
    expect(parseThreadSpawnPolicy(withLimit('90'))?.maxUsage).toBe(90);
    expect(parseThreadSpawnPolicy(withLimit('0'))?.maxUsage).toBeUndefined();
    expect(parseThreadSpawnPolicy(withLimit('101'))?.maxUsage).toBeUndefined();
    expect(parseThreadSpawnPolicy(NOTE)?.maxUsage).toBeUndefined();
  });

  it('stops starting once the budget is spent, and never where there is none', () => {
    const policy = { rules: [{ role: 'R.md', max: 1 }], budget: 2 };

    expect(checkThreadSpawnBudget(policy, 1)).toEqual({ ok: true });
    expect(checkThreadSpawnBudget(policy, 2)).toMatchObject({ ok: false });
    expect(checkThreadSpawnBudget({ rules: policy.rules }, 99)).toEqual({ ok: true });
    expect(checkThreadSpawnBudget(null, 99)).toEqual({ ok: true });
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
