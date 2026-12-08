import { type Dirent, existsSync } from 'fs';
import * as fs from 'fs/promises';
import * as path from 'path';

import type { ClaudeConfigDirContext } from '../config/ClaudeConfigDir';
import { resolveClaudeConfigDir } from '../config/ClaudeConfigDir';
import type { SDKNativeMessage, SDKSessionReadResult } from './sdkHistoryTypes';

export type SDKSessionAvailability = 'available' | 'relocated' | 'missing' | 'unknown';

export interface SDKSessionLocation {
  availability: SDKSessionAvailability;
  sessionPath?: string;
}

/**
 * Encodes a vault path for the SDK project directory name.
 * The SDK replaces ALL non-alphanumeric characters with `-`.
 * This handles Unicode characters and special chars.
 */
export function encodeVaultPathForSDK(vaultPath: string): string {
  const absolutePath = path.resolve(vaultPath);
  return absolutePath.replace(/[^a-zA-Z0-9]/g, '-');
}

export function getSDKProjectsPath(context?: ClaudeConfigDirContext): string {
  return path.join(resolveClaudeConfigDir(context), 'projects');
}

/** Validates an identifier for safe use in filesystem paths (no traversal, bounded length). */
export function isPathSafeId(value: string): boolean {
  if (!value || value.length === 0 || value.length > 128) {
    return false;
  }
  if (value.includes('..') || value.includes('/') || value.includes('\\')) {
    return false;
  }
  return /^[a-zA-Z0-9_-]+$/.test(value);
}

export function isValidSessionId(sessionId: string): boolean {
  return isPathSafeId(sessionId);
}

export function getSDKSessionPath(
  vaultPath: string,
  sessionId: string,
  context?: ClaudeConfigDirContext,
): string {
  if (!isValidSessionId(sessionId)) {
    throw new Error(`Invalid session ID: ${sessionId}`);
  }

  const projectsPath = getSDKProjectsPath(context);
  const encodedVault = encodeVaultPathForSDK(vaultPath);
  return path.join(projectsPath, encodedVault, `${sessionId}.jsonl`);
}

function hasFileSystemErrorCode(error: unknown, code: string): boolean {
  return !!error
    && typeof error === 'object'
    && 'code' in error
    && error.code === code;
}

interface SessionFileIndex {
  /** `<session id>.jsonl` to the first place a breadth-first walk met it. */
  files: Map<string, string>;
  rootExists: boolean;
  complete: boolean;
}

/**
 * A chat that ran in a project folder keeps its transcript under that folder's
 * name, so finding it once meant walking every project, for every tab, at every
 * start. Where a session was found is remembered, and one walk records every
 * transcript for the sessions asked about next. Both are kept for this run only,
 * per projects directory, and every answer is checked on disk before use: a
 * transcript that moved or was deleted is looked for again.
 */
const rememberedPaths = new Map<string, Map<string, string>>();
const fileIndexes = new Map<string, Promise<SessionFileIndex>>();

const MAX_VISITED_DIRECTORIES = 4096;

async function walkProjects(projectsPath: string): Promise<SessionFileIndex> {
  const files = new Map<string, string>();
  const pendingDirectories = [projectsPath];
  let rootExists = true;
  let complete = true;
  let visitedDirectoryCount = 0;

  while (pendingDirectories.length > 0) {
    const directory = pendingDirectories.shift()!;
    visitedDirectoryCount += 1;
    if (visitedDirectoryCount > MAX_VISITED_DIRECTORIES) {
      complete = false;
      break;
    }

    let entries: Dirent[];
    try {
      entries = await fs.readdir(directory, { withFileTypes: true });
    } catch (error) {
      if (directory === projectsPath && hasFileSystemErrorCode(error, 'ENOENT')) {
        rootExists = false;
      } else if (!hasFileSystemErrorCode(error, 'ENOENT')) {
        complete = false;
      }
      continue;
    }

    for (const entry of entries) {
      const entryPath = path.join(directory, entry.name);
      if (entry.isFile()) {
        if (entry.name.endsWith('.jsonl') && !files.has(entry.name)) {
          files.set(entry.name, entryPath);
        }
      } else if (entry.isDirectory() && entry.name !== 'subagents') {
        pendingDirectories.push(entryPath);
      } else if (!entry.isDirectory()) {
        // Never follow symlinks or special files while resolving history.
        complete = false;
      }
    }
  }

  return { files, rootExists, complete };
}

/** The walk already made, unless `fresh`; a walk under way is shared. */
function fileIndexFor(projectsPath: string, fresh: boolean): { index: Promise<SessionFileIndex>; walked: boolean } {
  const existing = fileIndexes.get(projectsPath);
  if (existing && !fresh) {
    return { index: existing, walked: false };
  }
  const index = walkProjects(projectsPath);
  fileIndexes.set(projectsPath, index);
  index.catch(() => {
    if (fileIndexes.get(projectsPath) === index) fileIndexes.delete(projectsPath);
  });
  return { index, walked: true };
}

/**
 * Whether a place remembered from an earlier walk still holds an ordinary file
 * inside the projects folder. Like the walk, this never follows a link: neither
 * a transcript later replaced by a symlink (or a directory), nor one whose
 * folder was replaced by a link (a junction on Windows), may lead outside.
 * `projectsRoot` is the real place of the projects folder, which may itself be
 * reached through a link the user set up.
 */
async function isPresent(filePath: string, projectsRoot: () => Promise<string>): Promise<boolean> {
  try {
    return await isOrdinaryFileInside(filePath, projectsRoot);
  } catch {
    return false;
  }
}

/** `isPresent`, but a file system error (none there, no access) is thrown to the caller. */
async function isOrdinaryFileInside(filePath: string, projectsRoot: () => Promise<string>): Promise<boolean> {
  if (!(await fs.lstat(filePath)).isFile()) return false;
  return isInside(await projectsRoot(), await fs.realpath(filePath));
}

/** `path.relative` compares Windows paths without case and with either separator. */
function isInside(root: string, target: string): boolean {
  const relative = path.relative(root, target);
  return relative !== ''
    && relative !== '..'
    && !relative.startsWith(`..${path.sep}`)
    && !path.isAbsolute(relative);
}

export async function locateSDKSessions(
  vaultPath: string,
  sessionIds: string[],
  context?: ClaudeConfigDirContext,
): Promise<Map<string, SDKSessionLocation>> {
  const locations = new Map<string, SDKSessionLocation>();
  const unresolvedIds = new Set<string>();
  const projectsPath = getSDKProjectsPath(context);
  let realProjectsPath: Promise<string> | null = null;
  const projectsRoot = (): Promise<string> => (realProjectsPath ??= fs.realpath(projectsPath));

  await Promise.all([...new Set(sessionIds)].map(async (sessionId) => {
    let sessionPath: string;
    try {
      sessionPath = getSDKSessionPath(vaultPath, sessionId, context);
    } catch {
      locations.set(sessionId, { availability: 'unknown' });
      return;
    }

    try {
      // Checked like a remembered place: a link here (the transcript, or the
      // vault's folder) is not followed, and the session is looked for as if
      // nothing were here; the walk does not follow links either.
      if (await isOrdinaryFileInside(sessionPath, projectsRoot)) {
        locations.set(sessionId, { availability: 'available', sessionPath });
      } else {
        unresolvedIds.add(sessionId);
      }
    } catch (error) {
      if (hasFileSystemErrorCode(error, 'ENOENT')) {
        unresolvedIds.add(sessionId);
      } else {
        locations.set(sessionId, { availability: 'unknown' });
      }
    }
  }));

  if (unresolvedIds.size === 0) {
    return locations;
  }

  let remembered = rememberedPaths.get(projectsPath);
  if (!remembered) {
    remembered = new Map();
    rememberedPaths.set(projectsPath, remembered);
  }
  const found = (sessionId: string, sessionPath: string): void => {
    remembered.set(sessionId, sessionPath);
    locations.set(sessionId, { availability: 'relocated', sessionPath });
    unresolvedIds.delete(sessionId);
  };

  await Promise.all([...unresolvedIds].map(async (sessionId) => {
    const known = remembered.get(sessionId);
    if (!known) return;
    if (await isPresent(known, projectsRoot)) {
      found(sessionId, known);
    } else {
      remembered.delete(sessionId);
    }
  }));

  let index: SessionFileIndex | null = null;
  let fresh = false;
  while (unresolvedIds.size > 0) {
    const next = fileIndexFor(projectsPath, fresh);
    index = await next.index;
    await Promise.all([...unresolvedIds].map(async (sessionId) => {
      const candidate = index!.files.get(`${sessionId}.jsonl`);
      // A walk this call made has just seen the file; an older one is checked.
      if (candidate && (next.walked || await isPresent(candidate, projectsRoot))) {
        found(sessionId, candidate);
      }
    }));
    // Not in a walk made earlier: it may be newer than that walk, so walk once more.
    if (next.walked) break;
    fresh = true;
  }

  for (const sessionId of unresolvedIds) {
    locations.set(sessionId, {
      availability: index && index.rootExists && index.complete ? 'missing' : 'unknown',
    });
  }

  return locations;
}

export async function deleteSDKSession(
  vaultPath: string,
  sessionId: string,
  context?: ClaudeConfigDirContext,
): Promise<void> {
  try {
    // A chat that ran in a project folder is stored under that folder's name,
    // so the transcript is looked for rather than assumed.
    const location = (await locateSDKSessions(vaultPath, [sessionId], context)).get(sessionId);
    if (!location?.sessionPath) {
      return;
    }

    await fs.unlink(location.sessionPath);
  } catch {
    // Best-effort deletion
  }
}

export async function readSDKSession(
  vaultPath: string,
  sessionId: string,
  context?: ClaudeConfigDirContext,
): Promise<SDKSessionReadResult> {
  try {
    const sessionPath = getSDKSessionPath(vaultPath, sessionId, context);
    if (!existsSync(sessionPath)) {
      return { messages: [], skippedLines: 0 };
    }

    return readSDKSessionFile(sessionPath);
  } catch (error) {
    const errorMsg = error instanceof Error ? error.message : String(error);
    return { messages: [], skippedLines: 0, error: errorMsg };
  }
}

export async function readSDKSessionFile(sessionPath: string): Promise<SDKSessionReadResult> {
  try {
    const content = await fs.readFile(sessionPath, 'utf-8');
    const lines = content.split('\n').filter(line => line.trim());
    const messages: SDKNativeMessage[] = [];
    let skippedLines = 0;

    for (const line of lines) {
      try {
        const msg = JSON.parse(line) as SDKNativeMessage;
        messages.push(msg);
      } catch {
        skippedLines++;
      }
    }

    return { messages, skippedLines };
  } catch (error) {
    const errorMsg = error instanceof Error ? error.message : String(error);
    return { messages: [], skippedLines: 0, error: errorMsg };
  }
}
