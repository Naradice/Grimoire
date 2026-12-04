import {
  DEFAULT_RUN_ABSOLUTE_TIMEOUT_MINUTES,
  DEFAULT_RUN_INACTIVITY_TIMEOUT_MINUTES,
  DEFAULT_SESSION_IDLE_TIMEOUT_MINUTES,
  MAX_RUN_ABSOLUTE_TIMEOUT_MINUTES,
  MAX_RUN_INACTIVITY_TIMEOUT_MINUTES,
  MAX_SESSION_IDLE_TIMEOUT_MINUTES,
  normalizeRunAbsoluteTimeoutMinutes,
  normalizeRunInactivityTimeoutMinutes,
  normalizeSessionIdleTimeoutMinutes,
  resolveRunAbsoluteTimeoutMs,
  resolveRunInactivityTimeoutMs,
  resolveSessionIdleTimeoutMs,
} from '@/core/types/settings';

describe('run ceiling settings', () => {
  it('treats zero as a value and a non-number as an absence', () => {
    // Zero is how the ceiling is removed, for a turn expected to run for
    // hours. Anything that is not a number is a file nobody wrote this field
    // into, which is not the same request and must not disable the ceiling.
    expect(normalizeRunAbsoluteTimeoutMinutes(0)).toBe(0);
    expect(resolveRunAbsoluteTimeoutMs({ runAbsoluteTimeoutMinutes: 0 })).toBe(0);
    expect(normalizeRunAbsoluteTimeoutMinutes(undefined))
      .toBe(DEFAULT_RUN_ABSOLUTE_TIMEOUT_MINUTES);
    expect(normalizeRunAbsoluteTimeoutMinutes('45'))
      .toBe(DEFAULT_RUN_ABSOLUTE_TIMEOUT_MINUTES);
    expect(normalizeRunAbsoluteTimeoutMinutes(Number.NaN))
      .toBe(DEFAULT_RUN_ABSOLUTE_TIMEOUT_MINUTES);
  });

  it('bounds what a hand-edited settings file can ask for', () => {
    expect(normalizeRunAbsoluteTimeoutMinutes(-5)).toBe(0);
    expect(normalizeRunAbsoluteTimeoutMinutes(90.7)).toBe(90);
    expect(normalizeRunAbsoluteTimeoutMinutes(10_000))
      .toBe(MAX_RUN_ABSOLUTE_TIMEOUT_MINUTES);
  });

  it('answers in the milliseconds a backend arms', () => {
    expect(resolveRunAbsoluteTimeoutMs({ runAbsoluteTimeoutMinutes: 90 })).toBe(90 * 60_000);
  });
});

describe('silent run settings', () => {
  it('keeps the ten minutes a run had before the setting existed', () => {
    expect(DEFAULT_RUN_INACTIVITY_TIMEOUT_MINUTES).toBe(10);
    expect(resolveRunInactivityTimeoutMs({})).toBe(10 * 60_000);
  });

  it('reads zero as never and bounds a hand-edited value', () => {
    expect(resolveRunInactivityTimeoutMs({ runInactivityTimeoutMinutes: 0 })).toBe(0);
    expect(normalizeRunInactivityTimeoutMinutes(-5)).toBe(0);
    expect(normalizeRunInactivityTimeoutMinutes(25.9)).toBe(25);
    expect(normalizeRunInactivityTimeoutMinutes('25'))
      .toBe(DEFAULT_RUN_INACTIVITY_TIMEOUT_MINUTES);
    expect(normalizeRunInactivityTimeoutMinutes(10_000))
      .toBe(MAX_RUN_INACTIVITY_TIMEOUT_MINUTES);
  });
});

describe('idle session settings', () => {
  it('reads zero as keep-forever and an absence as the default', () => {
    expect(normalizeSessionIdleTimeoutMinutes(0)).toBe(0);
    expect(resolveSessionIdleTimeoutMs({ sessionIdleTimeoutMinutes: 0 })).toBe(0);
    expect(normalizeSessionIdleTimeoutMinutes(undefined))
      .toBe(DEFAULT_SESSION_IDLE_TIMEOUT_MINUTES);
    expect(resolveSessionIdleTimeoutMs({}))
      .toBe(DEFAULT_SESSION_IDLE_TIMEOUT_MINUTES * 60_000);
  });

  it('bounds what a hand-edited settings file can ask for', () => {
    expect(normalizeSessionIdleTimeoutMinutes(-1)).toBe(0);
    expect(normalizeSessionIdleTimeoutMinutes(15.9)).toBe(15);
    expect(normalizeSessionIdleTimeoutMinutes(10_000))
      .toBe(MAX_SESSION_IDLE_TIMEOUT_MINUTES);
  });
});
