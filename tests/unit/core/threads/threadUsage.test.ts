import { describeUsage, findExhaustedWindow } from '@/core/threads/threadUsage';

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

  it('says what is used, and says so when it is not known', () => {
    expect(describeUsage({ plan: 'P', windows: [five, weekly] }, NOW))
      .toBe('5-hr 92% used, resets 3:20p; Weekly 40% used, resets Mon');
    expect(describeUsage({ plan: 'P', windows: [{ ...five, resetAt: NOW }] }, NOW)).toBe('unknown');
    expect(describeUsage({ plan: 'P', spend: '$1' }, NOW)).toBe('unknown');
    expect(describeUsage(null, NOW)).toBe('unknown');
  });
});
