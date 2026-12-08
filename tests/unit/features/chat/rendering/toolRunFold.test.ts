import { createMockEl } from '@test/helpers/mockElement';

import type { ToolCallInfo } from '@/core/types';
import {
  renderStoredToolCall,
  renderStoredToolCallGroup,
  renderToolCall,
  updateToolCallResult,
} from '@/features/chat/rendering/ToolCallRenderer';
import { foldToolRuns } from '@/features/chat/rendering/toolRunFold';
import {
  createWriteEditBlock,
  finalizeWriteEditBlock,
  renderStoredWriteEdit,
} from '@/features/chat/rendering/WriteEditRenderer';
import { setLocale } from '@/i18n/i18n';

jest.mock('obsidian', () => ({
  setIcon: jest.fn(),
}));

function call(id: string, overrides: Partial<ToolCallInfo> = {}): ToolCallInfo {
  return {
    id,
    name: 'Read',
    input: { file_path: `notes/${id}.md` },
    status: 'completed',
    result: 'ok',
    ...overrides,
  };
}

function text(parent: any, content: string): any {
  const el = parent.createDiv({ cls: 'grimoire-text-block' });
  el.textContent = content;
  return el;
}

function runs(contentEl: any): any[] {
  return contentEl.children.filter((child: any) => child.hasClass('grimoire-tool-run'));
}

function runBody(run: any): any {
  return run.children.find((child: any) => child.hasClass('grimoire-tool-run-body'));
}

function runHeader(run: any): any {
  return run.children.find((child: any) => child.hasClass('grimoire-tool-run-header'));
}

function headerText(run: any, cls: string): string {
  return runHeader(run).children.find((child: any) => child.hasClass(cls))?.textContent ?? '';
}

describe('foldToolRuns', () => {
  beforeEach(() => {
    setLocale('en');
  });

  describe('folds', () => {
    it('folds consecutive finished tool calls into one row that counts them', () => {
      const contentEl = createMockEl();
      text(contentEl, 'Let me look.');
      const steps = ['a', 'b', 'c'].map(id => renderStoredToolCall(contentEl, call(id)));
      text(contentEl, 'Found it.');

      foldToolRuns(contentEl);

      expect(contentEl.children.map((child: any) => child.hasClass('grimoire-tool-run')))
        .toEqual([false, true, false]);
      const [run] = runs(contentEl);
      expect(runBody(run).children).toEqual(steps);
      expect(headerText(run, 'grimoire-tool-run-name')).toBe('Tools');
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('3 calls');
      expect(run.dataset.toolCount).toBe('3');
    });

    it('is closed by default and opens and closes from its header', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));

      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      const header = runHeader(run);
      expect(runBody(run).hasClass('grimoire-hidden')).toBe(true);
      expect(header.getAttribute('aria-expanded')).toBe('false');
      expect(header.getAttribute('role')).toBe('button');
      expect(header.getAttribute('tabindex')).toBe('0');

      header.click();
      expect(run.hasClass('expanded')).toBe(true);
      expect(runBody(run).hasClass('grimoire-hidden')).toBe(false);
      expect(header.getAttribute('aria-expanded')).toBe('true');

      header.dispatchEvent({ type: 'keydown', key: 'Enter', preventDefault: jest.fn() });
      expect(run.hasClass('expanded')).toBe(false);
      expect(runBody(run).hasClass('grimoire-hidden')).toBe(true);
    });

    it('counts every call of a search group', () => {
      const contentEl = createMockEl();
      renderStoredToolCallGroup(contentEl, [
        call('g1', { name: 'Grep', input: { pattern: 'a' } }),
        call('g2', { name: 'Grep', input: { pattern: 'b' } }),
      ]);
      renderStoredToolCall(contentEl, call('r1'));

      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      expect(contentEl.children).toEqual([run]);
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('3 calls');
    });

    it('folds a thinking block that sits between two calls, but not one that trails them', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      const between = contentEl.createDiv({ cls: 'grimoire-thinking-block' });
      renderStoredToolCall(contentEl, call('b'));
      const trailing = contentEl.createDiv({ cls: 'grimoire-thinking-block' });

      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      expect(runBody(run).children).toContain(between);
      expect(contentEl.children).toEqual([run, trailing]);
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('2 calls');
    });

    it('leaves the streaming "thinking" indicator where it is', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      const indicator = contentEl.createDiv({ cls: 'grimoire-thinking' });
      renderStoredToolCall(contentEl, call('b'));

      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      expect(runBody(run).children).not.toContain(indicator);
      expect(contentEl.children).toContain(indicator);
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('2 calls');
    });

    it('says the row in each language', () => {
      setLocale('ja');
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));

      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      expect(headerText(run, 'grimoire-tool-run-name')).toBe('ツール');
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('2回');
    });
  });

  describe('does not fold', () => {
    it('across a sentence the agent wrote', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      text(contentEl, 'Now the next file.');
      renderStoredToolCall(contentEl, call('b'));

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it('a single call, which is already one row', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it('a search group on its own, which is already one row', () => {
      const contentEl = createMockEl();
      renderStoredToolCallGroup(contentEl, [
        call('g1', { name: 'Grep', input: { pattern: 'a' } }),
        call('g2', { name: 'Grep', input: { pattern: 'b' } }),
      ]);

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it.each([
      ['running'],
      ['error'],
      ['blocked'],
      ['unfinished'],
    ] as const)('a %s call: it stays on screen and splits the run', (status) => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));
      const pinned = renderStoredToolCall(contentEl, call('c', { status }));
      renderStoredToolCall(contentEl, call('d'));
      renderStoredToolCall(contentEl, call('e'));

      foldToolRuns(contentEl);

      const found = runs(contentEl);
      expect(found).toHaveLength(2);
      expect(contentEl.children).toEqual([found[0], pinned, found[1]]);
    });

    it('a call waiting for the reader\'s permission', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      const awaiting = renderStoredToolCall(contentEl, call('b'));
      awaiting.addClass('is-awaiting');

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it.each([['Write'], ['Edit']])('a finished %s block: its change stays on screen and splits the run', (name) => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));
      const edit = renderStoredWriteEdit(contentEl, call('e', { name, input: { file_path: 'notes/x.md' } }));
      renderStoredToolCall(contentEl, call('c'));
      renderStoredToolCall(contentEl, call('d'));

      foldToolRuns(contentEl);

      const found = runs(contentEl);
      expect(found).toHaveLength(2);
      expect(contentEl.children).toEqual([found[0], edit, found[1]]);
    });

    it('a finished apply_patch call, which shows its diff the same way', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      const patch = renderStoredToolCall(contentEl, call('p', {
        name: 'apply_patch',
        input: { patch: [
          '*** Begin Patch',
          '*** Update File: notes/x.md',
          '@@',
          '-old',
          '+new',
          '*** End Patch',
        ].join('\n') },
        result: 'Success',
      }));
      renderStoredToolCall(contentEl, call('b'));

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
      expect(contentEl.children[1]).toBe(patch);
    });

    it('two finished edits in a row, which are not folded together', () => {
      const contentEl = createMockEl();
      renderStoredWriteEdit(contentEl, call('e1', { name: 'Edit' }));
      renderStoredWriteEdit(contentEl, call('e2', { name: 'Write' }));

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it('a Write/Edit block that failed', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredWriteEdit(contentEl, call('e', { name: 'Edit', status: 'error' }));

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });

    it('a search group while one of its calls is still running', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCallGroup(contentEl, [
        call('g1', { name: 'Grep', input: { pattern: 'a' } }),
        call('g2', { name: 'Grep', input: { pattern: 'b' }, status: 'running' }),
      ]);

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toHaveLength(0);
    });
  });

  describe('while a turn streams', () => {
    it('keeps the running call visible, then folds it in once it settles', () => {
      const contentEl = createMockEl();
      const elements = new Map<string, HTMLElement>();
      const first = call('a', { status: 'running' });
      const second = call('b', { status: 'running' });
      const third = call('c', { status: 'running' });
      renderToolCall(contentEl, first, elements);
      renderToolCall(contentEl, second, elements);
      first.status = 'completed';
      updateToolCallResult('a', first, elements);
      second.status = 'completed';
      updateToolCallResult('b', second, elements);
      renderToolCall(contentEl, third, elements);

      foldToolRuns(contentEl);

      let found = runs(contentEl);
      expect(found).toHaveLength(1);
      expect(contentEl.children).toEqual([found[0], elements.get('c')]);

      third.status = 'completed';
      updateToolCallResult('c', third, elements);
      foldToolRuns(contentEl);

      found = runs(contentEl);
      expect(contentEl.children).toEqual(found);
      expect(runBody(found[0]).children).toEqual([elements.get('a'), elements.get('b'), elements.get('c')]);
      expect(headerText(found[0], 'grimoire-tool-count-chip')).toBe('3 calls');
    });

    it('leaves a streamed Write/Edit block on screen once it finishes', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));
      const state = createWriteEditBlock(contentEl, call('e', { name: 'Edit', status: 'running' }));
      renderStoredToolCall(contentEl, call('c'));
      renderStoredToolCall(contentEl, call('d'));

      foldToolRuns(contentEl);
      let found = runs(contentEl);
      expect(contentEl.children).toEqual([found[0], state.wrapperEl, found[1]]);

      finalizeWriteEditBlock(state, false);
      foldToolRuns(contentEl);

      found = runs(contentEl);
      expect(found).toHaveLength(2);
      expect(contentEl.children).toEqual([found[0], state.wrapperEl, found[1]]);
    });

    it('keeps a fold the reader opened open when its run grows', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));
      foldToolRuns(contentEl);
      runHeader(runs(contentEl)[0]).click();

      renderStoredToolCall(contentEl, call('c'));
      foldToolRuns(contentEl);

      const [run] = runs(contentEl);
      expect(run.hasClass('expanded')).toBe(true);
      expect(runBody(run).hasClass('grimoire-hidden')).toBe(false);
      expect(headerText(run, 'grimoire-tool-count-chip')).toBe('3 calls');
    });

    it('touches nothing when the runs have not changed', () => {
      const contentEl = createMockEl();
      renderStoredToolCall(contentEl, call('a'));
      renderStoredToolCall(contentEl, call('b'));
      foldToolRuns(contentEl);
      const [before] = runs(contentEl);

      foldToolRuns(contentEl);

      expect(runs(contentEl)).toEqual([before]);
    });

    it('accepts a missing answer element', () => {
      expect(() => foldToolRuns(null)).not.toThrow();
    });
  });
});
