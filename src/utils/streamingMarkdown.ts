/**
 * Cuts a growing answer into blocks that will not change any more and the end
 * that still can, so that only the end is drawn again as text arrives.
 *
 * Nothing here knows about Obsidian or the DOM. It only has to be safe, not
 * exact: the finished answer is drawn once more as a whole, so a cut in the
 * wrong place shows for as long as the answer is being written and no longer.
 * Where the next words could change how earlier ones read, nothing is cut.
 */

export interface StreamingMarkdownParts {
  /** Finished blocks, in order. Text only ever gets appended to this list. */
  blocks: string[];
  /** What may still change. */
  tail: string;
  /** Code, or a long table, at the end of `tail` that is not worth parsing until it ends. */
  plain: { before: string; text: string } | null;
}

/** A table still being written is shown as text once it is this long. */
export const PLAIN_TABLE_ABOVE = 4_000;

const FENCE = /^( {0,3})(`{3,}|~{3,})(.*)$/;
const LIST_ITEM = /^ {0,3}([-+*]|\d{1,9}[.)])(\s|$)/;
/** Definitions and raw HTML reach across blocks, so such a text is left whole. */
const REACHES_ACROSS = /^ {0,3}(\[[^\]]+\]:|<[a-zA-Z!/])|\[\^[^\]\s]+\]/;

export function splitStreamingMarkdown(markdown: string): StreamingMarkdownParts {
  const lines = markdown.split('\n');
  const blocks: string[] = [];
  let blockStart = 0;
  let fence: { marker: string; indent: number; line: number } | null = null;
  let math: '$$' | '\\]' | null = null;
  let comment = false;
  let blankAfter = -1;
  let listOpen = false;
  let whole = false;

  const cut = (end: number): void => {
    const block = lines.slice(blockStart, end).join('\n');
    if (block.trim()) blocks.push(block);
    blockStart = end;
    listOpen = false;
  };

  // The last element has no newline yet: what kind of line it is can still change.
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const complete = i < lines.length - 1;
    const fenceMatch = FENCE.exec(line);

    if (fence) {
      if (
        fenceMatch
        && fenceMatch[2][0] === fence.marker[0]
        && fenceMatch[2].length >= fence.marker.length
        && !fenceMatch[3].trim()
      ) {
        const topLevel = fence.indent === 0;
        fence = null;
        if (topLevel && complete && !whole) cut(i + 1);
      }
      continue;
    }
    const trimmed = line.trim();
    if (math) {
      if (trimmed.endsWith(math)) math = null;
      continue;
    }
    if (comment) {
      if (countOf(line, '%%') % 2 === 1) comment = false;
      continue;
    }
    if (!trimmed) {
      blankAfter = i;
      continue;
    }

    if (REACHES_ACROSS.test(line)) {
      // Cuts already made are given back: the definition may be what they need.
      whole = true;
    }
    // A blank line ends a block unless what follows carries it on: indented
    // lines, the next item of a list, or more of a quotation.
    if (
      complete && !whole && blankAfter === i - 1 && blankAfter >= blockStart
      && !/^\s/.test(line) && !line.startsWith('>')
      && !(listOpen && LIST_ITEM.test(line))
    ) {
      cut(i);
    }
    if (LIST_ITEM.test(line)) listOpen = true;

    if (fenceMatch) {
      if (complete && !whole && fenceMatch[1].length === 0) cut(i);
      fence = { marker: fenceMatch[2], indent: fenceMatch[1].length, line: i };
    } else if (trimmed.startsWith('$$') && !(trimmed.length > 3 && trimmed.endsWith('$$'))) {
      math = '$$';
    } else if (trimmed.startsWith('\\[') && !trimmed.endsWith('\\]')) {
      math = '\\]';
    } else if (countOf(line, '%%') % 2 === 1) {
      comment = true;
    }
  }

  if (whole) {
    return { blocks: [], tail: markdown, plain: null };
  }
  const tail = lines.slice(blockStart).join('\n');
  return { blocks, tail, plain: plainEnd(lines, blockStart, fence) };
}

function plainEnd(
  lines: string[],
  blockStart: number,
  fence: { indent: number; line: number } | null,
): StreamingMarkdownParts['plain'] {
  if (fence) {
    // An indented fence belongs to a list item, which plain text would break out of.
    if (fence.indent > 0 || fence.line >= lines.length - 1) return null;
    return {
      before: lines.slice(blockStart, fence.line).join('\n'),
      text: lines.slice(fence.line + 1).join('\n'),
    };
  }
  let start = lines.length - 1;
  if (!lines[start].trim()) start--;
  while (start >= blockStart && lines[start].startsWith('|')) start--;
  start++;
  const table = lines.slice(start).join('\n');
  if (!table.startsWith('|') || table.length <= PLAIN_TABLE_ABOVE) return null;
  return { before: lines.slice(blockStart, start).join('\n'), text: table };
}

function countOf(line: string, token: string): number {
  return line.split(token).length - 1;
}
