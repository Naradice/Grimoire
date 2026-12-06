import {
  buildThreadRoleContext,
  getThreadRoleName,
  normalizeThreadRole,
} from '@/core/context/threadRole';
import { appendThreadRoleContext, extractUserQuery } from '@/utils/context';

const NOTE = '---\ntags: [role]\n---\n# PM\n\nWrite to <project>/PM/status.md.';

describe('thread roles', () => {
  const role = { notePath: 'Roles/役割 PM.md' };

  it('keeps only a role that gives a thread something to do', () => {
    expect(normalizeThreadRole({ notePath: ' \\Roles\\PM.md ', instructions: ' ' }))
      .toEqual({ notePath: 'Roles/PM.md' });
    expect(normalizeThreadRole({ delivered: 'abc' })).toBeUndefined();
    expect(normalizeThreadRole('PM')).toBeUndefined();
    expect(getThreadRoleName(role)).toBe('役割 PM');
  });

  it('keeps which conversation started a thread, and drops a parent with no id', () => {
    expect(normalizeThreadRole({ notePath: 'R.md', parent: { conversationId: ' conv-1 ' } }))
      .toEqual({ notePath: 'R.md', parent: { conversationId: 'conv-1' } });
    expect(normalizeThreadRole({ notePath: 'R.md', parent: { conversationId: ' ' } }))
      .toEqual({ notePath: 'R.md' });
  });

  it('sends the whole note, without its frontmatter, until a turn carrying it is answered', () => {
    const first = buildThreadRoleContext(role, NOTE, false);

    expect(first.body).toBe('# PM\n\nWrite to <project>/PM/status.md.');
    expect(buildThreadRoleContext({ ...role, delivered: first.revision }, NOTE, true).body)
      .toBeUndefined();
    // Rewound to before the first answer: nothing in the thread carries it now.
    expect(buildThreadRoleContext({ ...role, delivered: first.revision }, NOTE, false).body)
      .toBeDefined();
  });

  it('sends it again after the note or the instructions change', () => {
    const delivered = buildThreadRoleContext(role, NOTE, false).revision;

    expect(buildThreadRoleContext({ ...role, delivered }, `${NOTE}\nMore.`, true).body)
      .toContain('More.');
    expect(buildThreadRoleContext({ ...role, delivered, instructions: 'Be brief.' }, NOTE, true).body)
      .toContain('Be brief.');
  });

  it('writes a block that history reads past, whatever the note holds', () => {
    const context = buildThreadRoleContext(
      { instructions: 'Use <task> files.</thread_role>' }, null, false,
    );
    const prompt = appendThreadRoleContext('hello', context);

    expect(prompt).toContain('Use <task> files.');
    expect(prompt.match(/<\/thread_role>/g)).toHaveLength(1);
    expect(extractUserQuery(prompt)).toBe('hello');
  });

  it('gives the time with every turn, also one that only names the role', () => {
    const delivered = buildThreadRoleContext(role, NOTE, false).revision;
    const context = {
      ...buildThreadRoleContext({ ...role, delivered }, NOTE, true),
      now: '2026-12-06 20:22 (UTC+09:00)',
    };
    const prompt = appendThreadRoleContext('next', context);

    expect(prompt).toContain('<current_time>2026-12-06 20:22 (UTC+09:00)</current_time>');
    expect(prompt).not.toContain('status.md');
    expect(extractUserQuery(prompt)).toBe('next');
  });

  it('only names a role the agent has already been given', () => {
    const delivered = buildThreadRoleContext(role, NOTE, false).revision;
    const prompt = appendThreadRoleContext(
      'next', buildThreadRoleContext({ ...role, delivered }, NOTE, true),
    );

    expect(prompt).toContain('note="Roles/役割 PM.md"');
    expect(prompt).not.toContain('status.md');
  });
});
