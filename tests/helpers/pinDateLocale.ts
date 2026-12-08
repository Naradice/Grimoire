/**
 * Makes `Date.prototype.toLocaleDateString` format in a fixed locale and time
 * zone for the rest of the current test file.
 *
 * Product code calls `toLocaleDateString(undefined, …)` on purpose, so labels
 * follow the user's own locale. A test that asserts the text of such a label
 * then depends on the machine running it: under `ja-JP` / `Asia/Tokyo`,
 * `2026-07-20T17:37Z` reads `7月21日`, not `Jul 20`. Pinning keeps the
 * assertion exact while leaving the product's locale choice untouched.
 *
 * Call it at the top of a `describe` block; the spy is restored after each
 * test by `afterEach`, and reinstalled by `beforeEach`.
 */
export function pinDateLocale(locale = 'en-US', timeZone = 'UTC'): void {
  const original = Date.prototype.toLocaleDateString;
  let spy: jest.SpyInstance | null = null;

  beforeEach(() => {
    spy = jest.spyOn(Date.prototype, 'toLocaleDateString').mockImplementation(
      function (this: Date, _locales?: Intl.LocalesArgument, options?: Intl.DateTimeFormatOptions) {
        return original.call(this, locale, { ...options, timeZone });
      },
    );
  });

  afterEach(() => {
    spy?.mockRestore();
    spy = null;
  });
}
