import { readFileSync } from 'fs';

/**
 * An answer that only waits for its thread goes quiet (D4, 2026-12-08): the
 * person has nothing left to do with it, so its words step down to the
 * theme's muted and faint inks. A row that still needs the person — open, or
 * a failed delivery with Retry — keeps its ink.
 */
const SHEET = 'src/style/features/inbox.css';

interface CssRule {
  readonly selector: string;
  readonly body: string;
}

function cssRules(css: string): CssRule[] {
  const plain = css.replace(/\/\*[\s\S]*?\*\//g, '');
  return [...plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(match => ({ selector: match[1].trim(), body: match[2] }));
}

function colourOf(rules: readonly CssRule[], selector: string): string | undefined {
  const rule = rules.find(candidate => candidate.selector.split(',').map(part => part.trim()).includes(selector));
  return rule?.body.match(/(?:^|;|\s)color\s*:\s*([^;]+);/)?.[1].trim();
}

describe('inbox row: an answer waiting for its thread', () => {
  const rules = cssRules(readFileSync(SHEET, 'utf8'));
  const quiet = '.grimoire-inbox-row.is-awaiting-delivery';

  it('steps the title down to the muted ink, and the glyph and answer to the faint ink', () => {
    expect(colourOf(rules, `${quiet} .grimoire-inbox-row-title`)).toBe('var(--grimoire-ink-muted)');
    expect(colourOf(rules, `${quiet} .grimoire-inbox-row-glyph`)).toBe('var(--grimoire-ink-faint)');
    expect(colourOf(rules, `${quiet} .grimoire-inbox-row-answer`)).toBe('var(--grimoire-ink-faint)');
  });

  it('quiets with theme tokens only, and never by hiding or fading the whole row', () => {
    const quieting = rules.filter(rule => rule.selector.includes('is-awaiting-delivery'));
    expect(quieting.length).toBeGreaterThan(0);
    for (const rule of quieting) {
      expect(rule.body).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(/i);
      expect(rule.body).not.toMatch(/\b(display|visibility|opacity|height)\s*:/);
    }
  });

  it('leaves the title of a row that needs the person in full ink', () => {
    expect(colourOf(rules, '.grimoire-inbox-row-title')).toBe('var(--grimoire-ink)');
    expect(rules.filter(rule => /data-state="(open|overdue|failed)"/.test(rule.selector) && rule.selector.includes('is-awaiting-delivery')))
      .toEqual([]);
  });
});
