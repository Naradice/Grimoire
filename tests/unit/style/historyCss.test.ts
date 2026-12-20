import { readFileSync } from 'fs';

function readHistoryCss(): string {
  return readFileSync('src/style/components/history.css', 'utf8');
}

function getRule(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, 'm'));
  expect(match).not.toBeNull();
  return match?.[1] ?? '';
}

describe('history.css', () => {
  it('hangs history off the control that opened it, not over the conversation', () => {
    const css = readHistoryCss();

    // It was a sheet inset 13px on all four sides, so looking for another
    // conversation meant losing sight of this one.
    const menuRule = getRule(css, '.grimoire-history-menu');
    expect(menuRule).toContain('position: absolute');
    expect(menuRule).toContain('top: calc(var(--grimoire-header-h) + var(--grimoire-space-4))');
    expect(menuRule).toContain('right: var(--grimoire-space-8)');
    expect(menuRule).toContain('bottom: auto');
    expect(menuRule).toContain('left: auto');
    expect(menuRule).toContain('width: min(480px, calc(100% - var(--grimoire-space-16)))');
    expect(menuRule).toContain('box-shadow: var(--grimoire-lift-1)');
    expect(getRule(css, '.grimoire-history-menu.visible')).toContain('display: grid');
    // No header band, so no close button in one: the panel opens on its search
    // row and closes on an outside click or Escape.
    expect(css).not.toContain('.grimoire-history-close');
    expect(getRule(css, '.grimoire-history-footer')).toContain('border-top: 1px solid var(--grimoire-line)');
    expect(css).not.toContain('.grimoire-history-btn[aria-expanded="true"]');
  });

  it('gives every row the same height', () => {
    expect(getRule(readHistoryCss(), '.grimoire-history-item')).toContain('height: 56px');
  });

  it('styles the redesigned search and grouped history list', () => {
    const css = readHistoryCss();

    expect(getRule(css, '.grimoire-history-search')).toContain('display: flex');
    expect(getRule(css, '.grimoire-history-group')).toContain('display: grid');
    expect(css).not.toContain('.grimoire-history-provider-dot');
  });

  it('reveals history actions without moving anything, the title included', () => {
    const css = readHistoryCss();

    // Floated over the stamp, the controls reached back across the title and
    // sat on its last words: they are wider than the column they hovered. They
    // hold a cell of their own now, on the second line, opposite the stamp -
    // so the space is theirs at rest and revealing them shifts nothing.
    const actionsRule = getRule(css, '.grimoire-history-item-actions');
    expect(actionsRule).toContain('grid-area: 2 / 2');
    expect(actionsRule).not.toContain('position: absolute');
    expect(actionsRule).toContain('opacity: 0');
    expect(getRule(css, '.grimoire-history-item:hover .grimoire-history-item-actions')).toContain('opacity: 1');
    // The title spans both columns of the first line and yields none of it.
    expect(getRule(css, '.grimoire-history-item-content')).toContain('grid-area: 1 / 1 / 2 / 3');
    // The stamp has its own end of the second line, so it no longer has to
    // vanish to make room for them.
    // The stamp owns the cell now: the time and the model share it as one line,
    // which is what keeps the model from costing the row a third.
    expect(getRule(css, '.grimoire-history-item-stamp')).toContain('grid-area: 2 / 1');
    expect(getRule(css, '.grimoire-history-item-stamp')).toContain('display: flex');
    expect(css).not.toContain('.grimoire-history-item:hover .grimoire-history-item-stamp');
  });

  it('keeps new-tab controls in the same hover action row as rename', () => {
    const css = readHistoryCss();

    expect(css).not.toContain('.grimoire-history-quick-open');
    expect(css).not.toContain('.grimoire-history-item.has-quick-open');
    expect(getRule(css, '.grimoire-history-item-actions')).toContain('justify-self: end');
  });
});
