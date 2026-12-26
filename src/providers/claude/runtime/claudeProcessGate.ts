/**
 * Keeps replacing the Claude CLI and launching it apart, in both directions:
 * no update starts while a process this plugin launched is alive, and nothing
 * is launched while an update runs. Processes started by anything else (a
 * terminal, another window, Grimoire Core) are not seen here.
 */
let liveProcesses = 0;
let updating = false;

export function isClaudeCliUpdating(): boolean {
  return updating;
}

/** Returns the release function, or null when an update may not start now. */
export function beginClaudeCliUpdate(): (() => void) | null {
  if (updating || liveProcesses > 0) return null;
  updating = true;
  return () => {
    updating = false;
  };
}

/** For a run of the CLI outside the SDK. Null while an update runs. */
export function holdClaudeCli(): (() => void) | null {
  if (updating) return null;
  liveProcesses += 1;
  return () => {
    liveProcesses -= 1;
  };
}

export function assertClaudeCliNotUpdating(): void {
  if (updating) {
    throw new Error('Claude Code CLI is being updated. Try again when it finishes.');
  }
}

/** Counts a launched process until it closes; `close` also follows a failed spawn. */
export function trackClaudeProcess(child: { once?: (event: 'close', listener: () => void) => unknown }): void {
  if (!child.once) return;
  liveProcesses += 1;
  child.once('close', () => {
    liveProcesses -= 1;
  });
}
