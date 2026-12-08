import { readdirSync, readFileSync, statSync } from 'fs';
import { join } from 'path';

/**
 * `--grimoire-focus-ring` is a whole box-shadow (`0 0 0 2px color-mix(…)`), not
 * a colour. Put inside another shadow (`0 0 0 2px var(--grimoire-focus-ring)`)
 * the declaration is invalid at computed-value time and the browser draws no
 * ring at all. The project tab's keyboard focus drew nothing for this reason.
 */
const STYLE_ROOT = 'src/style';
const PROJECTS = 'src/style/components/projects.css';

interface CssRule {
  readonly selector: string;
  readonly body: string;
}

function cssRules(css: string): CssRule[] {
  const plain = css.replace(/\/\*[\s\S]*?\*\//g, '');
  return [...plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(match => ({ selector: match[1].trim(), body: match[2] }));
}

function cssFiles(dir: string): string[] {
  return readdirSync(dir).flatMap(entry => {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) return cssFiles(path);
    return path.endsWith('.css') ? [path] : [];
  });
}

const NESTED_RING = /box-shadow\s*:[^;]*\S\s+var\(--grimoire-focus-ring\)/;

describe('project tab focus ring', () => {
  const rules = cssRules(readFileSync(PROJECTS, 'utf8'));

  it('draws the focus ring token as the whole box-shadow on :focus-visible', () => {
    const body = rules
      .filter(rule => rule.selector.split(',').map(part => part.trim()).includes('button.grimoire-project-tab:focus-visible'))
      .map(rule => rule.body)
      .join('\n');
    expect(body).toMatch(/box-shadow\s*:\s*var\(--grimoire-focus-ring\)\s*;/);
  });
});

describe('focus ring token across the style sheets', () => {
  it.each(cssFiles(STYLE_ROOT))('%s never nests the token inside another shadow', file => {
    for (const rule of cssRules(readFileSync(file, 'utf8'))) {
      expect(`${rule.selector} { ${rule.body.trim()} }`).not.toMatch(NESTED_RING);
    }
  });
});

describe('project tab scroller', () => {
  const rules = cssRules(readFileSync(PROJECTS, 'utf8'));
  const body = rules.filter(rule => rule.selector === '.grimoire-project-tabs').map(rule => rule.body).join('\n');

  it('leaves room for the 2px focus ring it would otherwise clip', () => {
    expect(body).toMatch(/overflow\s*:\s*auto hidden\s*;/);
    expect(body).toMatch(/padding\s*:\s*var\(--grimoire-space-2\)\s*;/);
    expect(body).toMatch(/margin-inline\s*:\s*calc\(-1 \* var\(--grimoire-space-2\)\)\s*;/);
  });
});
