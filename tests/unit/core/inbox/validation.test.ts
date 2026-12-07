import type { AskHumanArgs } from '@/core/inbox/askHuman';
import { INBOX_LIMITS, normalizeQuestion, validateAskHumanArgs } from '@/core/inbox/validation';

const TODAY = '2026-12-07';

function decision(overrides: Partial<AskHumanArgs> = {}): AskHumanArgs {
  return {
    kind: 'decision',
    question: 'Which retry policy?',
    options: [{ label: 'Retry 3x' }, { label: 'Never retry' }],
    ...overrides,
  };
}

function refusal(args: AskHumanArgs): string {
  const result = validateAskHumanArgs(args, TODAY);
  if (result.ok) throw new Error('expected a refusal');
  return result.message;
}

describe('validateAskHumanArgs', () => {
  it('accepts a decision with two options and gives the options ids a, b, …', () => {
    const result = validateAskHumanArgs(decision(), TODAY);

    expect(result).toMatchObject({
      ok: true,
      value: {
        kind: 'decision',
        question: 'Which retry policy?',
        allowFreeform: true,
        options: [{ id: 'a', label: 'Retry 3x' }, { id: 'b', label: 'Never retry' }],
      },
    });
  });

  it('defaults allowFreeform to true for a decision and false for a task', () => {
    const task = validateAskHumanArgs({ kind: 'task', question: 'Log in to the dashboard' }, TODAY);
    expect(task).toMatchObject({ ok: true, value: { kind: 'task', allowFreeform: false } });
    expect(validateAskHumanArgs(decision(), TODAY)).toMatchObject({ ok: true, value: { allowFreeform: true } });
  });

  it('refuses an unknown kind, naming the field', () => {
    expect(refusal(decision({ kind: 'approval' }))).toMatch(/kind/);
  });

  it('refuses an empty question and one over 300 characters', () => {
    expect(refusal(decision({ question: '   ' }))).toMatch(/question/);
    expect(refusal(decision({ question: 'x'.repeat(INBOX_LIMITS.question + 1) }))).toMatch(/question.*300/);
    expect(validateAskHumanArgs(decision({ question: 'x'.repeat(300) }), TODAY).ok).toBe(true);
  });

  it('refuses a detail over 2000 characters', () => {
    expect(refusal(decision({ detail: 'x'.repeat(2001) }))).toMatch(/detail.*2000/);
  });

  it('requires 2–6 options for a decision unless it is a pure freeform question', () => {
    expect(refusal(decision({ options: [{ label: 'Only one' }] }))).toMatch(/options/);
    expect(refusal(decision({ options: [] , allowFreeform: false }))).toMatch(/options/);
    expect(refusal(decision({
      options: Array.from({ length: 7 }, (_, index) => ({ label: `Option ${index}` })),
    }))).toMatch(/options.*6/);
    expect(validateAskHumanArgs(decision({ options: [], allowFreeform: true }), TODAY).ok).toBe(true);
    expect(validateAskHumanArgs(decision({ options: undefined, allowFreeform: undefined }), TODAY).ok).toBe(true);
  });

  it('does not allow options on a task', () => {
    expect(refusal({ kind: 'task', question: 'Do it', options: [{ label: 'a' }, { label: 'b' }] }))
      .toMatch(/options/);
  });

  it('allows at most one recommended option', () => {
    expect(refusal(decision({
      options: [{ label: 'A', recommended: true }, { label: 'B', recommended: true }],
    }))).toMatch(/recommended/);
  });

  it('limits option labels to 80 and descriptions to 300 characters', () => {
    expect(refusal(decision({ options: [{ label: 'x'.repeat(81) }, { label: 'b' }] }))).toMatch(/label.*80/);
    expect(refusal(decision({ options: [{ label: '' }, { label: 'b' }] }))).toMatch(/label/);
    expect(refusal(decision({
      options: [{ label: 'a', description: 'x'.repeat(301) }, { label: 'b' }],
    }))).toMatch(/description.*300/);
  });

  it('accepts at most 8 vault-relative links', () => {
    expect(validateAskHumanArgs(decision({ links: ['Development/foo/PM/status.md#判断のお願い'] }), TODAY))
      .toMatchObject({ ok: true, value: { links: ['Development/foo/PM/status.md#判断のお願い'] } });
    expect(refusal(decision({ links: Array.from({ length: 9 }, (_, index) => `n${index}.md`) }))).toMatch(/links.*8/);
    expect(refusal(decision({ links: ['C:/Users/x/secret.md'] }))).toMatch(/links/);
    expect(refusal(decision({ links: ['/etc/passwd'] }))).toMatch(/links/);
    expect(refusal(decision({ links: ['../outside.md'] }))).toMatch(/links/);
  });

  it('accepts a due date of today or later and refuses a past or malformed one', () => {
    expect(validateAskHumanArgs(decision({ due: TODAY }), TODAY)).toMatchObject({ ok: true, value: { dueAt: TODAY } });
    expect(validateAskHumanArgs(decision({ due: '2026-12-12' }), TODAY).ok).toBe(true);
    expect(refusal(decision({ due: '2026-12-06' }))).toMatch(/due.*past/);
    expect(refusal(decision({ due: '12/12/2026' }))).toMatch(/due.*YYYY-MM-DD/);
    expect(refusal(decision({ due: '2026-02-30' }))).toMatch(/due/);
  });

  it('defaults the title to the question, shortened', () => {
    const long = 'Should the nightly job keep retrying when the upstream service answers with a rate limit?';
    const result = validateAskHumanArgs(decision({ question: long }), TODAY);
    if (!result.ok) throw new Error('expected ok');
    expect(result.value.title.length).toBeLessThanOrEqual(INBOX_LIMITS.title);
    expect(long.startsWith(result.value.title.replace(/…$/, ''))).toBe(true);
    expect(validateAskHumanArgs(decision({ title: 'Retry policy' }), TODAY))
      .toMatchObject({ ok: true, value: { title: 'Retry policy' } });
  });
});

describe('normalizeQuestion', () => {
  it('treats case and runs of white space as the same question', () => {
    expect(normalizeQuestion('  Which  retry\npolicy? ')).toBe(normalizeQuestion('which retry policy?'));
  });
});
