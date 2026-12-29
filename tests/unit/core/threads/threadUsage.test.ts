import {
  type CorePlanUsage, describeCorePlan, describeUsage, describeUsageLeft, findExhaustedWindow,
} from '@/core/threads/threadUsage';

const NOW = 1_000_000;
const five = { label: '5-hr', pct: 92, reset: '3:20p', resetAt: NOW + 1 };
const weekly = { label: 'Weekly', pct: 40, reset: 'Mon' };

describe('the usage a child thread would draw on', () => {
  it('finds the window that has reached the limit', () => {
    expect(findExhaustedWindow({ plan: 'P', windows: [weekly, five] }, 90, 'gpt-x', NOW)).toBe(five);
    expect(findExhaustedWindow({ plan: 'P', windows: [weekly, five] }, 95, 'gpt-x', NOW)).toBeNull();
  });

  it('treats an unread, reset or unknown window as room', () => {
    expect(findExhaustedWindow(null, 90, 'opus', NOW)).toBeNull();
    expect(findExhaustedWindow({ plan: 'P', windows: [{ ...five, resetAt: NOW }] }, 90, 'opus', NOW)).toBeNull();
    expect(findExhaustedWindow({ plan: 'P', windows: [{ ...five, pctKnown: false }] }, 90, 'opus', NOW)).toBeNull();
    expect(findExhaustedWindow({ plan: 'P', windows: [{ ...five, label: 'Overage' }] }, 90, 'opus', NOW)).toBeNull();
  });

  it('counts a model family window only against that family', () => {
    const usage = { plan: 'P', windows: [{ label: 'Weekly Opus', pct: 100, reset: 'Mon' }] };
    expect(findExhaustedWindow(usage, 90, 'sonnet', NOW)).toBeNull();
    expect(findExhaustedWindow(usage, 90, 'claude-opus-4', NOW)).not.toBeNull();
  });

  it('counts an Antigravity group only against the models that share it', () => {
    const window = (label: string) => ({ plan: 'P', windows: [{ label, pct: 100, reset: 'Mon' }] });
    expect(findExhaustedWindow(window('Gemini 5h'), 90, 'claude-sonnet-4-6', NOW)).toBeNull();
    expect(findExhaustedWindow(window('Gemini Weekly'), 90, 'gpt-oss-120b', NOW)).toBeNull();
    expect(findExhaustedWindow(window('Claude/GPT 5h'), 90, 'gemini-3-pro', NOW)).toBeNull();
    expect(findExhaustedWindow(window('Gemini 5h'), 90, 'gemini-3-pro', NOW)).not.toBeNull();
    expect(findExhaustedWindow(window('Claude/GPT 5h'), 90, 'Claude Opus 4.6', NOW)).not.toBeNull();
    // A model that names no group may draw on either.
    expect(findExhaustedWindow(window('Gemini 5h'), 90, 'default', NOW)).not.toBeNull();
  });

  it('says what is used, and says so when it is not known', () => {
    expect(describeUsage({ plan: 'P', windows: [five, weekly] }, NOW))
      .toBe('5-hr 92% used, resets 3:20p; Weekly 40% used, resets Mon');
    expect(describeUsage({ plan: 'P', windows: [{ ...five, resetAt: NOW }] }, NOW)).toBe('unknown');
    expect(describeUsage({ plan: 'P', spend: '$1' }, NOW)).toBe('unknown');
    expect(describeUsage(null, NOW)).toBe('unknown');
  });
});

describe('what is left of a plan, as list_thread_models says it', () => {
  const at = (month: number, day: number, hour: number, minute: number) =>
    new Date(2026, month - 1, day, hour, minute).getTime();
  const now = at(12, 29, 1, 31);
  const plan = (windows: CorePlanUsage['windows'], failure?: string): CorePlanUsage =>
    ({ windows, ...(failure ? { failure } : {}) });
  const five = {
    window: '5h', remaining: 9, floor: 30, resetsAt: at(12, 29, 2, 31), observedAt: at(12, 29, 1, 30),
  };

  it('marks a window at or below its floor, and no other', () => {
    const at = (remaining: number) => describeCorePlan({
      windows: [{ window: '5h', remaining, floor: 30, resetsAt: null, observedAt: 0 }],
    }, 1);

    expect(at(30)).toContain('5h 30% left (BELOW FLOOR) (floor 30%');
    expect(at(29)).toContain('(BELOW FLOOR)');
    expect(at(31)).not.toContain('BELOW FLOOR');
  });

  it('gives the share left, the floor, the reset and when that was read, per window', () => {
    expect(describeCorePlan(plan([
      five,
      { group: 'Gemini', window: 'weekly', remaining: 83, floor: null, resetsAt: null, observedAt: at(12, 28, 23, 5) },
    ]), now)).toBe(
      '5h 9% left (BELOW FLOOR) (floor 30%, resets 2026-12-29 02:31, as of 2026-12-29 01:30); '
      + 'Gemini weekly 83% left (no floor, reset time unknown, as of 2026-12-28 23:05)',
    );
  });

  it('does not pass off a value from before a reset, or a missing one, as what is left', () => {
    expect(describeCorePlan(plan([{ ...five, resetsAt: now }]), now))
      .toBe('5h left unknown (floor 30%, reset 2026-12-29 01:31 has passed, as of 2026-12-29 01:30)');
    expect(describeCorePlan(plan([{ ...five, remaining: null }]), now)).toContain('5h left unknown (floor 30%');
    expect(describeCorePlan(plan([]), now)).toBe('left unknown');
    expect(describeCorePlan(plan([], 'it did not answer in time'), now))
      .toBe('left unknown; last read failed: it did not answer in time');
  });

  it('says the same of a provider Core does not read', () => {
    expect(describeUsageLeft({ plan: 'P', windows: [{ label: '5-hr', pct: 92, reset: '3:20p' }], updatedAt: five.observedAt }, now))
      .toBe('5-hr 8% left (no floor, resets 3:20p, as of 2026-12-29 01:30)');
    expect(describeUsageLeft({ plan: 'P', windows: [{ label: 'Weekly', pct: 0, pctKnown: false, reset: 'unknown' }] }, now))
      .toBe('Weekly left unknown (no floor, reset time unknown, read at an unknown time)');
    expect(describeUsageLeft({ plan: 'P', spend: '$1' }, now)).toBe('left unknown');
    expect(describeUsageLeft(null, now)).toBe('left unknown');
  });
});
