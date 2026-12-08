import { setIcon } from 'obsidian';

import { t } from '../../../i18n/i18n';
import { setupCollapsible } from './collapsible';

/**
 * Folds a run of finished tool calls into one row.
 *
 * A turn that reads ten files and runs three commands drew thirteen rows
 * between two sentences, and the sentences were what the reader came for.
 * A run of tool steps that have all finished now reads as one row — "Tools ·
 * 13 calls" — and opens in place.
 *
 * What a run is:
 * - Tool steps that sit next to each other in one answer: single calls and
 *   the search groups `ToolCallRenderer` already draws.
 * - A step that shows a change to a file is never folded, finished or not:
 *   Write/Edit blocks and `apply_patch` calls. The change is what the reader
 *   most needs to see, so it stays on screen and ends the run before it.
 * - Text the agent wrote ends a run, and so does anything else that is not a
 *   tool step: a subagent, a permission or question card, a plan, a progress
 *   block, the compaction boundary.
 * - A thinking block, or a text block with nothing in it, does not end a run
 *   when it sits between two steps; it is folded with them. Interleaved
 *   thinking would otherwise cut every run to one step.
 * - A step that is still running, that failed, that was refused, that the turn
 *   ended before it reported, or that is waiting for the reader's permission
 *   is never folded. It ends the run before it and stays on screen.
 * - A run is folded only when it has at least two steps. One step is already
 *   one row.
 *
 * The fold is applied to the elements already drawn, so the stream and a
 * reopened conversation share it: the stream calls this whenever a step is
 * drawn or settles, and the history renderer once per message. It is
 * idempotent; when the runs it would draw are the runs already drawn, it
 * touches nothing.
 */

const RUN_CLASS = 'grimoire-tool-run';
const RUN_BODY_CLASS = 'grimoire-tool-run-body';
const MIN_STEPS = 2;

type ItemKind = 'foldable' | 'pinned' | 'transparent' | 'ignored' | 'breaker';

interface RunRecord {
  wrapper: HTMLElement;
  items: HTMLElement[];
  expanded: boolean;
}

function isToolStepElement(el: HTMLElement): boolean {
  if (el.hasClass(RUN_CLASS)) return false;
  return el.hasClass('grimoire-tool-call')
    || el.hasClass('grimoire-tool-group')
    || el.hasClass('grimoire-write-edit-block');
}

function getGroupCalls(groupEl: HTMLElement): HTMLElement[] {
  return Array.from(groupEl.querySelectorAll<HTMLElement>('.grimoire-tool-call'));
}

function isSettledToolCall(el: HTMLElement): boolean {
  return el.hasClass('is-completed') && !el.hasClass('is-awaiting');
}

function classifyItem(el: HTMLElement): ItemKind {
  if (isToolStepElement(el)) {
    if (el.hasClass('grimoire-write-edit-block') || el.hasClass('grimoire-tool-call-diff')) {
      return 'pinned';
    }
    if (el.hasClass('grimoire-tool-group')) {
      /*
       * A streamed group's own state class is set once, when it is drawn, and
       * its calls settle under it afterwards; the calls are the truth.
       */
      const calls = getGroupCalls(el);
      return calls.length > 0 && calls.every(isSettledToolCall) ? 'foldable' : 'pinned';
    }
    return isSettledToolCall(el) ? 'foldable' : 'pinned';
  }
  if (el.hasClass('grimoire-thinking-block')) return 'transparent';
  /*
   * The stream's "thinking…" indicator is moved to the bottom whenever the
   * stream shows it again, so it can be caught between two steps for a
   * moment. It is not part of the answer: it neither ends a run nor is folded.
   */
  if (el.hasClass('grimoire-thinking')) return 'ignored';
  if (el.hasClass('grimoire-text-block') && !(el.textContent ?? '').trim()) return 'transparent';
  return 'breaker';
}

function countCalls(items: HTMLElement[]): number {
  let count = 0;
  for (const item of items) {
    if (!isToolStepElement(item)) continue;
    if (item.hasClass('grimoire-tool-group')) {
      count += Math.max(1, getGroupCalls(item).length);
    } else {
      count += 1;
    }
  }
  return count;
}

function countSteps(items: HTMLElement[]): number {
  return items.filter(isToolStepElement).length;
}

/** The element children of the answer, with any fold already drawn opened out. */
function flattenItems(contentEl: HTMLElement): { items: HTMLElement[]; runs: RunRecord[] } {
  const items: HTMLElement[] = [];
  const runs: RunRecord[] = [];
  for (const child of Array.from(contentEl.children) as HTMLElement[]) {
    if (child.hasClass(RUN_CLASS)) {
      const body = (Array.from(child.children) as HTMLElement[])
        .find(el => el.hasClass(RUN_BODY_CLASS));
      const runItems = body ? Array.from(body.children) as HTMLElement[] : [];
      runs.push({ wrapper: child, items: runItems, expanded: child.hasClass('expanded') });
      items.push(...runItems);
    } else {
      items.push(child);
    }
  }
  return { items, runs };
}

/** Exported for tests: the runs the fold would draw over these elements. */
export function computeToolRuns(items: HTMLElement[]): HTMLElement[][] {
  const runs: HTMLElement[][] = [];
  let current: HTMLElement[] = [];

  const close = () => {
    while (current.length > 0 && !isToolStepElement(current[current.length - 1])) {
      current.pop();
    }
    if (countSteps(current) >= MIN_STEPS) runs.push(current);
    current = [];
  };

  for (const item of items) {
    const kind = classifyItem(item);
    if (kind === 'foldable') {
      current.push(item);
    } else if (kind === 'transparent') {
      if (current.length > 0) current.push(item);
    } else if (kind !== 'ignored') {
      close();
    }
  }
  close();
  return runs;
}

function sameRuns(drawn: RunRecord[], wanted: HTMLElement[][]): boolean {
  if (drawn.length !== wanted.length) return false;
  return drawn.every((run, index) => {
    const target = wanted[index];
    return run.items.length === target.length
      && run.items.every((item, itemIndex) => item === target[itemIndex]);
  });
}

function getStepName(item: HTMLElement): string {
  const nameEl = item.querySelector('.grimoire-tool-name')
    ?? item.querySelector('.grimoire-write-edit-name');
  return (nameEl?.textContent ?? '').trim();
}

function getRunSummary(items: HTMLElement[]): string {
  const names: string[] = [];
  for (const item of items) {
    if (!isToolStepElement(item)) continue;
    const name = getStepName(item);
    if (name && !names.includes(name)) names.push(name);
  }
  const text = names.join(', ');
  return text.length > 72 ? `${text.slice(0, 71)}…` : text;
}

function getRunCountLabel(count: number): string {
  return t(count === 1 ? 'chat.ui.tools.toolRunCountOne' : 'chat.ui.tools.toolRunCountMany', { count });
}

function drawRun(contentEl: HTMLElement, items: HTMLElement[], expanded: boolean): HTMLElement {
  const count = countCalls(items);
  const name = t('chat.ui.tools.toolRun');
  const countLabel = getRunCountLabel(count);

  const wrapper = contentEl.createDiv({ cls: `${RUN_CLASS} grimoire-tool-step is-completed` });
  contentEl.insertBefore(wrapper, items[0]);
  wrapper.dataset.toolCount = String(count);

  const header = wrapper.createDiv({
    cls: 'grimoire-tool-header grimoire-tool-run-header grimoire-tool-step-row',
  });
  header.setAttribute('tabindex', '0');
  header.setAttribute('role', 'button');

  const iconEl = header.createSpan({ cls: 'grimoire-tool-icon grimoire-tool-icon-tile' });
  iconEl.setAttribute('aria-hidden', 'true');
  setIcon(iconEl, 'wrench');

  header.createSpan({ cls: 'grimoire-tool-name grimoire-tool-run-name', text: name });
  header.createSpan({ cls: 'grimoire-tool-summary grimoire-tool-run-summary', text: getRunSummary(items) });
  header.createSpan({ cls: 'grimoire-tool-count-chip', text: countLabel });
  const chevron = header.createSpan({ cls: 'grimoire-tool-chevron' });
  chevron.setAttribute('aria-hidden', 'true');

  const body = wrapper.createDiv({ cls: RUN_BODY_CLASS });
  for (const item of items) body.appendChild(item);

  setupCollapsible(wrapper, header, body, { isExpanded: false }, {
    initiallyExpanded: expanded,
    baseAriaLabel: `${name}: ${countLabel}`,
  });

  return wrapper;
}

/**
 * Folds the runs of settled tool steps among `contentEl`'s children, and opens
 * out a fold whose run has changed. A fold the reader opened stays open when
 * its run grows.
 */
export function foldToolRuns(contentEl: HTMLElement | null | undefined): void {
  if (!contentEl) return;
  const { items, runs: drawn } = flattenItems(contentEl);
  const wanted = computeToolRuns(items);
  if (sameRuns(drawn, wanted)) return;

  const openItems = new Set<HTMLElement>();
  for (const run of drawn) {
    if (run.expanded) run.items.forEach(item => openItems.add(item));
    for (const item of run.items) contentEl.insertBefore(item, run.wrapper);
    run.wrapper.remove();
  }

  for (const run of wanted) {
    drawRun(contentEl, run, run.some(item => openItems.has(item)));
  }
}
