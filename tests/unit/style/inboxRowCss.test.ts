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

/**
 * The plain row actions (Retry, Send now, Send N) name the element, so their
 * `box-shadow: none` and `cursor: pointer` tie the host's `button:focus-visible`
 * ring and `button[disabled]` cursor and, coming later, win. A render against
 * the real app.css (design-system §16) showed no focus ring at all and a
 * pointer with a hover wash on a disabled button; these rules answer that.
 */
describe('inbox plain row actions against the host', () => {
  const rules = cssRules(readFileSync(SHEET, 'utf8'));
  const selectorsOf = (rule: CssRule) => rule.selector.split(',').map(part => part.trim());
  const bodyFor = (selector: string) => rules.filter(rule => selectorsOf(rule).includes(selector)).map(rule => rule.body).join('\n');
  const actions = [
    'button.grimoire-inbox-retry',
    'button.grimoire-inbox-send-now',
    'button.grimoire-inbox-send-held',
    // Not needed, Ask back and its field's buttons (§6.7).
    'button.grimoire-inbox-dismiss',
    'button.grimoire-inbox-ask-back',
    'button.grimoire-inbox-ask-send',
    'button.grimoire-inbox-ask-cancel',
  ];

  it.each(actions)('%s draws a focus ring of its own on :focus-visible', action => {
    expect(bodyFor(`${action}:focus-visible`)).toMatch(/box-shadow\s*:\s*var\(--grimoire-focus-ring\)\s*;/);
  });

  it.each(actions)('%s gives up the pointer and the hover wash while disabled', action => {
    expect(bodyFor(`${action}:disabled`)).toMatch(/cursor\s*:\s*not-allowed\s*;/);
    expect(bodyFor(`${action}:hover`)).toBe('');
    expect(bodyFor(`${action}:hover:not(:disabled)`)).toMatch(/background\s*:\s*var\(--grimoire-hover\)/);
  });

  it('uses the focus ring token as the whole box-shadow, never inside another shadow', () => {
    for (const rule of rules) expect(rule.body).not.toMatch(/box-shadow\s*:[^;]*\S\s+var\(--grimoire-focus-ring\)/);
  });
});
