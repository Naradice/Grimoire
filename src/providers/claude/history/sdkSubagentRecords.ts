import * as fs from 'fs/promises';
import * as path from 'path';

import type {
  ProviderSubagentListing,
  ProviderSubagentRecord,
} from '../../../core/providers/ProviderModule';
import type { ClaudeConfigDirContext } from '../config/ClaudeConfigDir';
import { isValidSessionId, locateSDKSessions } from './sdkSessionPaths';

/*
 * Claude Code keeps each child agent beside the session that started it:
 * `<session>/subagents/agent-<id>.jsonl` for what it did, and
 * `agent-<id>.meta.json` for what it was asked to be. Neither is a published
 * format, so everything here reads defensively and counts what it cannot read
 * rather than leaving it out without a word.
 */

const TRANSCRIPT_NAME = /^agent-([a-zA-Z0-9_-]{1,128})\.(jsonl|meta\.json)$/;

interface TranscriptSummary {
  readonly startedAt: number | null;
  readonly lastAt: number | null;
  readonly toolCount: number;
  readonly recentTools: ProviderSubagentRecord['recentTools'];
  readonly lastText: string | null;
  readonly lastTextAt: number | null;
}

const RECENT_TOOLS = 5;

interface CachedTranscript {
  readonly mtimeMs: number;
  readonly size: number;
  readonly summary: TranscriptSummary | null;
}

interface SubagentMeta {
  readonly description: string | null;
  readonly agentType: string | null;
  readonly finished: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

function isMissing(error: unknown): boolean {
  return isRecord(error) && error.code === 'ENOENT';
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

/** Null where there is text and not one line of it is an entry: a changed format. */
function summarizeTranscript(content: string): TranscriptSummary | null {
  let entries = 0;
  let startedAt: number | null = null;
  let lastAt: number | null = null;
  let toolCount = 0;
  const recentTools: ProviderSubagentRecord['recentTools'][number][] = [];
  let lastText: string | null = null;
  let lastTextAt: number | null = null;

  for (const line of content.split('\n')) {
    if (!line.trim()) continue;
    let entry: unknown;
    try {
      entry = JSON.parse(line);
    } catch {
      // The line being written while it is read.
      continue;
    }
    if (!isRecord(entry) || typeof entry.type !== 'string') continue;
    entries += 1;

    const at = typeof entry.timestamp === 'string' ? Date.parse(entry.timestamp) : Number.NaN;
    if (!Number.isNaN(at)) {
      startedAt ??= at;
      lastAt = lastAt === null ? at : Math.max(lastAt, at);
    }

    if (entry.type !== 'assistant' || !isRecord(entry.message)) continue;
    const blocks = entry.message.content;
    if (!Array.isArray(blocks)) continue;
    for (const block of blocks) {
      if (!isRecord(block)) continue;
      if (block.type === 'text') {
        const said = text(block.text);
        if (said) {
          lastText = said;
          lastTextAt = Number.isNaN(at) ? null : at;
        }
      } else if (block.type === 'tool_use' && typeof block.name === 'string') {
        toolCount += 1;
        recentTools.push({ name: block.name, input: isRecord(block.input) ? block.input : {} });
        if (recentTools.length > RECENT_TOOLS) recentTools.shift();
      }
    }
  }

  return entries === 0 && content.trim()
    ? null
    : { startedAt, lastAt, toolCount, recentTools, lastText, lastTextAt };
}

export class ClaudeSubagentRecordReader {
  private readonly sessionPaths = new Map<string, string>();
  private readonly transcripts = new Map<string, CachedTranscript>();

  async list(
    vaultPath: string,
    sessionIds: readonly string[],
    context?: ClaudeConfigDirContext,
  ): Promise<ProviderSubagentListing> {
    const records: ProviderSubagentRecord[] = [];
    let unreadable = 0;

    for (const directory of await this.subagentDirectories(vaultPath, sessionIds, context)) {
      let names: string[];
      try {
        names = await fs.readdir(directory);
      } catch (error) {
        if (isMissing(error)) continue;
        throw error;
      }

      const agentIds = new Set<string>();
      for (const name of names) {
        const match = TRANSCRIPT_NAME.exec(name);
        if (match) agentIds.add(match[1]);
      }

      for (const agentId of agentIds) {
        const record = await this.readRecord(directory, agentId);
        if (record) {
          records.push(record);
        } else {
          unreadable += 1;
        }
      }
    }

    return { records, unreadable };
  }

  /**
   * A chat in a project folder is stored under that folder's name, so a session
   * is looked for rather than derived. Finding one that moved walks every
   * project, which is why the answer is kept.
   */
  private async subagentDirectories(
    vaultPath: string,
    sessionIds: readonly string[],
    context?: ClaudeConfigDirContext,
  ): Promise<string[]> {
    const wanted = [...new Set(sessionIds)].filter(isValidSessionId);
    const unknown: string[] = [];
    for (const sessionId of wanted) {
      const known = this.sessionPaths.get(sessionId);
      if (!known || !await exists(known)) {
        this.sessionPaths.delete(sessionId);
        unknown.push(sessionId);
      }
    }
    if (unknown.length > 0) {
      const locations = await locateSDKSessions(vaultPath, unknown, context);
      for (const [sessionId, location] of locations) {
        if (location.sessionPath) this.sessionPaths.set(sessionId, location.sessionPath);
      }
    }
    return wanted.flatMap((sessionId) => {
      const sessionPath = this.sessionPaths.get(sessionId);
      return sessionPath ? [path.join(path.dirname(sessionPath), sessionId, 'subagents')] : [];
    });
  }

  private async readRecord(
    directory: string,
    agentId: string,
  ): Promise<ProviderSubagentRecord | null> {
    const metaPath = path.join(directory, `agent-${agentId}.meta.json`);
    const meta = await readMeta(metaPath);
    let transcript: CachedTranscript;
    try {
      transcript = await this.readTranscript(path.join(directory, `agent-${agentId}.jsonl`));
    } catch (error) {
      // Just launched: the description is written before the first entry.
      if (!meta || !isMissing(error)) return null;
      transcript = { mtimeMs: await modifiedAt(metaPath), size: 0, summary: summarizeTranscript('') };
    }
    const { summary, mtimeMs } = transcript;
    if (!summary) return null;
    return {
      id: agentId,
      description: meta?.description ?? null,
      agentType: meta?.agentType ?? null,
      finished: meta?.finished ?? false,
      startedAt: summary.startedAt,
      lastActivityAt: summary.lastAt ?? mtimeMs,
      toolCount: summary.toolCount,
      recentTools: summary.recentTools,
      lastText: summary.lastText,
      lastTextAt: summary.lastTextAt,
    };
  }

  /** Read again only where the file moved on; a finished agent is parsed once. */
  private async readTranscript(file: string): Promise<CachedTranscript> {
    const { mtimeMs, size } = await fs.stat(file);
    const cached = this.transcripts.get(file);
    if (cached && cached.mtimeMs === mtimeMs && cached.size === size) return cached;
    const next = { mtimeMs, size, summary: summarizeTranscript(await fs.readFile(file, 'utf-8')) };
    this.transcripts.set(file, next);
    return next;
  }
}

async function modifiedAt(file: string): Promise<number> {
  try {
    return (await fs.stat(file)).mtimeMs;
  } catch {
    return Date.now();
  }
}

async function exists(file: string): Promise<boolean> {
  try {
    await fs.access(file);
    return true;
  } catch {
    return false;
  }
}

/** Null where there is none to read; the transcript still says what happened. */
async function readMeta(file: string): Promise<SubagentMeta | null> {
  try {
    const parsed: unknown = JSON.parse(await fs.readFile(file, 'utf-8'));
    if (!isRecord(parsed)) return null;
    return {
      description: text(parsed.description),
      agentType: text(parsed.agentType),
      finished: parsed.finished === true,
    };
  } catch {
    return null;
  }
}
