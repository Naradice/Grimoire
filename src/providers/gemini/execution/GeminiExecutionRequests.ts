import { createHash } from 'node:crypto';

import type { ManagedAcpLaunchInvocation } from '@/app/execution/acp/NodeManagedAcpProcessLauncher';
import type { ManagedMcpServer } from '@/core/types';
import { toAcpMcpServers } from '@/providers/acp/mcp/toAcpMcpServers';
import type { AcpContentBlock } from '@/providers/acp/types';
import { ProjectLaunchRefusedError } from '@/providers/shared/projectFolder';

import type { GeminiAcpDynamicConfig } from './GeminiAcpDynamicConfig';
import type { GeminiExecutionInvocation } from './GeminiExecutionBackend';
import type { GeminiPlacement, GeminiPlacementRequest } from './geminiProjectLaunch';

/** What one Gemini turn decides, before it becomes an opaque reference. */
export interface GeminiExecutionRequest {
  readonly prompt: readonly AcpContentBlock[];
  /** The mode and model this turn runs under, applied to the session. */
  readonly dynamic?: GeminiAcpDynamicConfig;
  readonly messageId?: string;
  /** Folders outside the vault this turn may work in. */
  readonly externalDirectories?: readonly string[];
  /** Where the turn may run, decided at dispatch. */
  readonly placement?: GeminiPlacementRequest;
  /** Told the vault-relative folder the turn was placed in; absent at the root. */
  readonly onPlaced?: (placement: GeminiPlacement | undefined) => void;
  /** Told why a turn was not started, in words meant for the person. */
  readonly onRefused?: (message: string) => void;
}

/**
 * Everything ambient a launched `gemini --acp` runs under, read at dispatch.
 *
 * Shorter than every other provider's, and the launch key says why: the
 * runtime this replaces restarted on a change to the command and the
 * environment text, and on nothing else. There are no launch artifacts — no managed home,
 * no config file, no system prompt written to disk — so what a turn runs under
 * is decided by a command line rather than by a directory. The `--acp` is a
 * flag, not a subcommand, which is the wave-7 difference.
 */
export interface GeminiInvocationEnvironment {
  readonly executable: string;
  readonly cwd: string;
  readonly environment: Readonly<Record<string, string>>;
  /** Everything the launch is keyed by; a change restarts the process. */
  readonly launchKey: string;
  readonly mcpServers: readonly ManagedMcpServer[];
  /** Set where the turn runs in a project's folder rather than the vault root. */
  readonly project?: GeminiPlacement;
}

const DEFAULT_LIMIT = 64;

/**
 * The store behind Gemini's request, startup and dynamic references.
 *
 * Three reference spaces, one object, because they are three halves of one
 * dispatch: the kernel carries `requestRef` and hands it back when the turn is
 * dispatched, the process launcher carries `startupRef` and hands it back when
 * it actually spawns, and the dynamic applier carries `dynamicRef` and hands it
 * back when the session's mode and model are set. None of them may be a copy —
 * a reference minted against one store resolves to nothing in another.
 *
 * In memory and bounded, for the reason every provider before this one is: a
 * reference that outlived a restart would promise a re-dispatch nothing can
 * make, and an unbounded map of prompts is a leak made of the most sensitive
 * thing this provider handles.
 */
export class GeminiExecutionRequests {
  private readonly pending = new Map<string, GeminiExecutionRequest>();
  private readonly startups = new Map<string, ManagedAcpLaunchInvocation>();
  private readonly dynamics = new Map<string, GeminiAcpDynamicConfig>();

  constructor(
    private readonly nextReference: () => string,
    private readonly environment: (
      placement?: GeminiPlacementRequest,
    ) => Promise<GeminiInvocationEnvironment>,
    private readonly limit: number = DEFAULT_LIMIT,
  ) {}

  /** Holds a turn and returns the reference the kernel will carry. */
  reference(request: GeminiExecutionRequest): string {
    evict(this.pending, this.limit);
    const reference = this.nextReference();
    this.pending.set(reference, request);
    return reference;
  }

  async resolve(requestRef: string): Promise<GeminiExecutionInvocation> {
    const request = this.take(requestRef);
    let environment: GeminiInvocationEnvironment;
    try {
      environment = await this.environment(request.placement);
    } catch (error) {
      if (error instanceof ProjectLaunchRefusedError) {
        request.onRefused?.(error.message);
      }
      throw error;
    }
    const project = environment.project;
    request.onPlaced?.(project);
    evict(this.startups, this.limit);
    const startupRef = this.nextReference();
    // The CLI splits a value at commas, so such a folder cannot be named to it.
    const external = (request.externalDirectories ?? []).filter(folder => !folder.includes(','));
    const included = [...new Set([...project?.includedFolders ?? [], ...external])];
    this.startups.set(startupRef, {
      executable: environment.executable,
      // A flag rather than a subcommand, which is what separates this wave from
      // the four before it.
      arguments: ['--acp', ...included.flatMap(folder => ['--include-directories', folder])],
      cwd: environment.cwd,
      environment: { ...environment.environment },
    });
    let dynamicRef: string | undefined;
    if (request.dynamic) {
      evict(this.dynamics, this.limit);
      dynamicRef = this.nextReference();
      this.dynamics.set(dynamicRef, request.dynamic);
    }
    return {
      startupRef,
      // The folders are on the command line, so only a new process learns them.
      restartFingerprint: fingerprint(included.length
        ? JSON.stringify([environment.launchKey, included, ...(project ? [project.folder] : [])])
        : project ? JSON.stringify([environment.launchKey, project.folder]) : environment.launchKey),
      cwd: environment.cwd,
      // Context paths in a prompt are relative to the vault, which is no longer
      // where the CLI is. After the prompt, whose first block may be a `/command`.
      prompt: project
        ? [...request.prompt, { type: 'text', text: projectNote(project) }]
        : [...request.prompt],
      mcpServers: toAcpMcpServers([...environment.mcpServers]),
      ...(request.messageId ? { messageId: request.messageId } : {}),
      ...(dynamicRef ? { dynamicRef } : {}),
    };
  }

  /**
   * Holds a launch that belongs to no turn, and returns its startup reference.
   *
   * The metadata session is the caller: it opens an isolated Gemini process to
   * ask what models exist, which is a launch with no prompt behind it and
   * therefore no request reference to resolve into one.
   */
  referenceLaunch(launch: ManagedAcpLaunchInvocation): string {
    evict(this.startups, this.limit);
    const startupRef = this.nextReference();
    this.startups.set(startupRef, launch);
    return startupRef;
  }

  /** What the launcher spawns, by the reference the startup carries. */
  async resolveLaunch(startupRef: string): Promise<ManagedAcpLaunchInvocation> {
    const launch = this.startups.get(startupRef);
    if (!launch) {
      throw new Error('Unknown Gemini startup reference.');
    }
    return launch;
  }

  /**
   * What the session is configured with, by the reference the turn carries.
   *
   * Shaped as the applier's resolver so the provider's own ordering — model,
   * then mode — stays where it already is.
   */
  async resolveDynamic(dynamicRef: string): Promise<GeminiAcpDynamicConfig> {
    const dynamic = this.dynamics.get(dynamicRef);
    if (!dynamic) {
      throw new Error('Unknown Gemini dynamic configuration reference.');
    }
    return dynamic;
  }

  /** Drops everything held for turns that will never dispatch. */
  dispose(): void {
    this.pending.clear();
    this.startups.clear();
    this.dynamics.clear();
  }

  private take(requestRef: string): GeminiExecutionRequest {
    const request = this.pending.get(requestRef);
    if (!request) {
      throw new Error('Unknown Gemini request reference.');
    }
    // Removed on resolve: holding a prompt after its run dispatched is
    // retention nobody asked for.
    this.pending.delete(requestRef);
    return request;
  }
}

/**
 * What makes the backend restart the process rather than reuse the one it has.
 *
 * The legacy runtime's launch key, hashed: the resolved command and the
 * environment text, and nothing else — there are no artifacts to key on,
 * because this provider writes none. The composition adds the vault's MCP
 * servers, which that runtime handled by shutting the process down instead.
 */
function fingerprint(launchKey: string): string {
  return createHash('sha256').update(launchKey).digest('hex');
}

function evict(store: Map<string, unknown>, limit: number): void {
  while (store.size >= limit) {
    const oldest = store.keys().next();
    if (oldest.done) {
      return;
    }
    store.delete(oldest.value);
  }
}

function projectNote(project: GeminiPlacement): string {
  return `[The current working directory is the project folder \`${project.folder}\` `
    + `inside the user's vault, whose root is \`${project.vaultPath}\`. Paths given for notes and `
    + 'context files are relative to the vault root.]';
}
