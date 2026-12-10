export interface AntigravityPrintArgsSpec {
  /** The vault root, when the CLI advertises the flag that admits it. */
  readonly addDirPath?: string | null;
  /** Folders outside the vault, admitted by the same flag. */
  readonly externalDirPaths?: readonly string[];
  readonly capabilities?: {
    readonly addDir: boolean;
    readonly printTimeout: boolean;
    readonly streamJson: boolean;
  };
  readonly logFilePath?: string;
  readonly model: string | null;
  readonly permissionMode: string;
  readonly prompt: string;
  /** Absolute run ceiling in ms (`0` = no limit); omitted keeps the default 29m. */
  readonly absoluteTimeoutMs?: number;
}

/**
 * How long `agy` is told to give itself, just under Grimoire's own ceiling.
 *
 * The CLI self-terminating with a structured result is a better ending than
 * being killed from outside, and it can only do that if it is told to stop
 * first. Paired with the backend's absolute ceiling — thirty minutes — and
 * only sent when `--print-timeout` is advertised (#70).
 */
export const ANTIGRAVITY_PRINT_TIMEOUT_FLAG_VALUE = '29m';

/**
 * Formats the `--print-timeout` argument from the configured absolute ceiling.
 *
 * `0` (or negative) passes `0s` so `agy` waits without a CLI-side ceiling.
 * Positive ceilings leave a small margin under Grimoire's own timer so `agy`
 * can self-terminate with a structured result frame first (#70).
 */
export function formatAntigravityPrintTimeout(absoluteTimeoutMs?: number): string {
  if (absoluteTimeoutMs === undefined) {
    return ANTIGRAVITY_PRINT_TIMEOUT_FLAG_VALUE;
  }
  if (!Number.isFinite(absoluteTimeoutMs) || absoluteTimeoutMs <= 0) {
    return '0s';
  }
  const totalSeconds = Math.floor(absoluteTimeoutMs / 1_000);
  if (totalSeconds >= 120 && totalSeconds % 60 === 0) {
    return `${totalSeconds / 60 - 1}m`;
  }
  if (totalSeconds > 60) {
    return `${totalSeconds - 60}s`;
  }
  if (totalSeconds > 5) {
    return `${totalSeconds - 5}s`;
  }
  return '1s';
}

/**
 * Whether this launch speaks NDJSON on both pipes.
 *
 * `agy` rejects `--print` together with `--input-format stream-json`, so the
 * two shapes are exclusive: either the prompt is an argument and stdout is
 * accumulated, or the prompt is a line on stdin and stdout is parsed frame by
 * frame. Only the second survives a conversation long enough to exceed the
 * Windows command-line limit (#69).
 */
export function usesAntigravityStreamJson(spec: AntigravityPrintArgsSpec): boolean {
  return spec.capabilities?.streamJson === true;
}

export function buildAntigravityPrintArgs(spec: AntigravityPrintArgsSpec): string[] {
  const args: string[] = [];
  if (spec.permissionMode === 'full_access') {
    args.push('--dangerously-skip-permissions');
  } else {
    args.push('--sandbox');
  }
  // Before `--print`, and only when the CLI says it knows the flag: an older
  // build treats an unknown flag as an argument and the run fails on it. The
  // vault has to be added explicitly because `agy` scopes its workspace to what
  // it was told about, not to the directory it was started in (#67).
  if (spec.capabilities?.addDir) {
    for (const dirPath of [spec.addDirPath, ...(spec.externalDirPaths ?? [])]) {
      if (dirPath) args.push('--add-dir', dirPath);
    }
  }
  if (spec.logFilePath) {
    args.push('--log-file', spec.logFilePath);
  }
  if (spec.model) {
    args.push('--model', spec.model);
  }
  // Told to stop just under Grimoire's own ceiling, so the CLI ends itself with
  // a structured result frame rather than being killed from outside (#70).
  if (spec.capabilities?.printTimeout) {
    args.push('--print-timeout', formatAntigravityPrintTimeout(spec.absoluteTimeoutMs));
  }
  if (usesAntigravityStreamJson(spec)) {
    // No `--print`: the prompt is a line on stdin, and passing both is what
    // `agy` refuses. The transcript never touches argv, which is the point —
    // Windows `CreateProcess` rejects a command line past ~32767 characters,
    // and a growing conversation used to reach it as `spawn ENAMETOOLONG`.
    args.push('--input-format', 'stream-json', '--output-format', 'stream-json');
    return args;
  }
  args.push('--print', spec.prompt);
  return args;
}
