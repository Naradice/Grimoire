import { rmSync } from 'node:fs';

/** The codes Windows answers while something still holds a handle in the tree. */
const HELD_CODES = new Set(['EBUSY', 'ENOTEMPTY', 'EPERM', 'EACCES']);

/**
 * Removes a test's temporary directory, waiting for Windows to let go of it.
 *
 * On Windows a child process that has just exited — or an antivirus scanner
 * still reading a file the test wrote — can keep the directory locked for a
 * moment after the test is done with it. Under a loaded parallel run that
 * window was long enough for cleanup to fail with EPERM after every assertion
 * had passed.
 *
 * `rmSync`'s own `maxRetries` is not used because it did not retry here: on
 * Node 24 the EPERM came back within a millisecond. The wait is bounded, and a
 * directory still held at the end fails with a message that says what was
 * waited for, so a process that really outlives its owner still shows up.
 */
export async function removeTemporaryDirectory(
  path: string,
  { timeoutMs = 15_000, pollMs = 100 }: { timeoutMs?: number; pollMs?: number } = {},
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    try {
      rmSync(path, { recursive: true, force: true });
      return;
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (!code || !HELD_CODES.has(code)) throw error;
      if (Date.now() >= deadline) {
        throw new Error(
          `Temporary directory "${path}" was still held (${code}) ${timeoutMs}ms after the test `
          + 'released it: a process or file scanner kept a handle open past cleanup.',
          { cause: error },
        );
      }
      await new Promise(resolve => setTimeout(resolve, pollMs));
    }
  }
}
