import { readFileSync } from 'fs';

/**
 * Every decision the plugin asks for wears one shape.
 *
 * The design's rule for screen 2d: a glyph, what is being decided, the material
 * it acts on, and numbered choices. Three surfaces ask — a plan to approve, a
 * question to answer, a permission to grant — and before this each of them had
 * its own card weight, its own glyph treatment and its own idea of what a
 * chosen row looks like.
 */
const DECISION_SHEETS = [
  'src/style/features/ask-user-question.css',
  'src/style/features/plan-mode.css',
  // The inbox card is the same decision, asked from the sidebar rather than
  // the thread (docs/inbox-design.md §5.3).
  'src/style/features/inbox.css',
] as const;

function read(file: string): string {
  return readFileSync(file, 'utf8');
}

function getRule(css: string, selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, 'm'));
  expect(match).not.toBeNull();
  return match?.[1] ?? '';
}

interface CssRule {
  readonly selector: string;
  readonly body: string;
}

/** Every innermost rule of a sheet, comments removed; an @media block's rules are read as their own. */
function cssRules(css: string): CssRule[] {
  const plain = css.replace(/\/\*[\s\S]*?\*\//g, '');
  return [...plain.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
    .map(match => ({ selector: match[1].trim(), body: match[2] }));
}

/** The class as a whole token: `.grimoire-inbox-opt` and not `.grimoire-inbox-opt-key`. */
function namesClass(selector: string, cls: string): boolean {
  return new RegExp(`\\.${cls}(?![\\w-])`).test(selector);
}

/**
 * The inbox's plain buttons: a choice, "Not needed", Retry on a failed
 * delivery, and Send now / Send N for held answers (§6.6).
 */
const PLAIN_INBOX_BUTTONS = [
  'grimoire-inbox-dismiss',
  'grimoire-inbox-opt',
  'grimoire-inbox-retry',
  'grimoire-inbox-send-now',
  'grimoire-inbox-send-held',
];

/** Rules that fill a choice, "Not needed" or Retry with the accent. */
function filledChoiceRules(rules: readonly CssRule[]): string[] {
  return rules
    .filter(rule => PLAIN_INBOX_BUTTONS.some(cls => namesClass(rule.selector, cls)))
    .filter(rule => /background(-color)?\s*:[^;]*var\(--grimoire-accent/.test(rule.body))
    .map(rule => rule.selector);
}

/** Rules naming the inbox card whose shadow is anything but lift-0 or none. */
function liftedCardRules(rules: readonly CssRule[]): string[] {
  return rules
    .filter(rule => namesClass(rule.selector, 'grimoire-inbox-card'))
    .filter(rule => [...rule.body.matchAll(/box-shadow\s*:\s*([^;]+)/g)]
      .some(match => !['none', 'var(--grimoire-lift-0)'].includes(match[1].trim())))
    .map(rule => rule.selector);
}

describe('decision cards', () => {
  it('sits on the transcript rather than floating over it', () => {
    // A decision is part of the thread, not a modal. Both cards were a raised
    // plane with a full drop shadow and an accent inset ring.
    for (const [sheet, selector] of [
      [DECISION_SHEETS[0], '.grimoire-ask-form'],
      [DECISION_SHEETS[0], '.grimoire-permission-request'],
      [DECISION_SHEETS[1], '.grimoire-plan-approval-inline'],
      [DECISION_SHEETS[2], '.grimoire-inbox-card'],
    ] as const) {
      const rule = getRule(read(sheet), selector);
      expect(rule).toContain('border: 1px solid var(--grimoire-line)');
      expect(rule).toContain('border-radius: var(--grimoire-radius-2)');
      expect(rule).toContain('background: var(--grimoire-ground)');
      expect(rule).toContain('box-shadow: var(--grimoire-lift-0)');
    }
  });

  it('draws the glyph as a glyph, not as a tinted tile', () => {
    for (const [sheet, selector] of [
      [DECISION_SHEETS[0], '.grimoire-ask-glyph'],
      [DECISION_SHEETS[0], '.grimoire-permission-shield'],
      [DECISION_SHEETS[1], '.grimoire-plan-glyph'],
      [DECISION_SHEETS[2], '.grimoire-inbox-glyph'],
    ] as const) {
      const rule = getRule(read(sheet), selector);
      expect(rule).toContain('width: var(--grimoire-icon-l)');
      expect(rule).toContain('background: none');
      expect(rule).toContain('box-shadow: none');
      expect(rule).toContain('color: var(--grimoire-accent)');
    }
  });

  it('marks the chosen row with the same rule everywhere it offers a choice', () => {
    // The accent may be a line here, and the line is the one the history row
    // and the thread outline already use for "this one".
    const askOption = getRule(read(DECISION_SHEETS[0]), '.grimoire-ask-opt');
    const askChosen = getRule(read(DECISION_SHEETS[0]), '.grimoire-ask-opt.is-selected');
    const planOption = getRule(read(DECISION_SHEETS[1]), '.grimoire-plan-approval-inline .grimoire-ask-item');
    const planChosen = getRule(
      read(DECISION_SHEETS[1]),
      '.grimoire-plan-approval-inline .grimoire-ask-item.is-focused',
    );

    const inboxOption = getRule(read(DECISION_SHEETS[2]), 'button.grimoire-inbox-opt');
    const inboxChosen = getRule(read(DECISION_SHEETS[2]), 'button.grimoire-inbox-opt.is-selected');

    for (const rule of [askOption, planOption, inboxOption]) {
      expect(rule).toContain('height: 32px');
      expect(rule).toContain('border-inline-start: 1.5px solid transparent');
    }
    for (const rule of [askChosen, planChosen, inboxChosen]) {
      expect(rule).toContain('border-inline-start-color: var(--grimoire-accent)');
      expect(rule).toContain('background: var(--grimoire-hover)');
    }
  });

  it('keeps the keyboard hint in the system\'s meta type', () => {
    for (const hints of [
      getRule(read(DECISION_SHEETS[1]), '.grimoire-plan-approval-inline .grimoire-ask-hints'),
      getRule(read(DECISION_SHEETS[2]), '.grimoire-inbox-hints'),
    ]) {
      expect(hints).toContain('font-family: var(--grimoire-mono)');
      expect(hints).toContain('font-size: var(--grimoire-text-2xs)');
    }
  });

  /*
   * The inbox card offers one filled action, the shared primary one. "Not
   * needed" keeps its words on the ground: two filled buttons make neither of
   * them the answer.
   */
  it('fills only the send action on the inbox card', () => {
    const css = read(DECISION_SHEETS[2]);
    const dismiss = getRule(css, 'button.grimoire-inbox-dismiss');

    expect(dismiss).toContain('background: none');
    // The accent may fill a dot; no button on the card is filled but the
    // shared primary action, whose rule lives in base/primitives.css.
    const filledButtons = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)]
      .filter(rule => /button/.test(rule[1]) && /background:\s*var\(--grimoire-accent\)/.test(rule[2]))
      .map(rule => rule[1].trim());
    expect(filledButtons).toEqual([]);
  });

  /*
   * The two rules above read one selector each, so a second rule elsewhere in
   * the sheet could undo them: a shadow under `.is-expanded`, or an accent
   * fill on "Not needed" under a selector without `button` in it. These read
   * every rule in the sheet that names the class.
   */
  it('lets no rule in the inbox sheet fill a choice or "Not needed", or lift the card', () => {
    const rules = cssRules(read(DECISION_SHEETS[2]));

    expect(rules.filter(rule => namesClass(rule.selector, 'grimoire-inbox-card')).length).toBeGreaterThan(0);
    expect(filledChoiceRules(rules)).toEqual([]);
    expect(liftedCardRules(rules)).toEqual([]);
  });

  it('catches a fill or a lift added in a second rule', () => {
    const sheet = read(DECISION_SHEETS[2]);
    const lift = '.grimoire-inbox-row.is-expanded .grimoire-inbox-card';
    const dismissFill = '.grimoire-inbox-actions .grimoire-inbox-dismiss';
    const optionFill = '.grimoire-inbox-opts .grimoire-inbox-opt:hover';
    const retryFill = '.grimoire-inbox-row .grimoire-inbox-retry';

    // The two QA found getting past the gate, and a hover fill on a choice.
    expect(liftedCardRules(cssRules(`${sheet}\n${lift} { box-shadow: var(--grimoire-lift-2); }`))).toEqual([lift]);
    expect(filledChoiceRules(cssRules(`${sheet}\n${dismissFill} { background: var(--grimoire-accent); }`)))
      .toEqual([dismissFill]);
    expect(filledChoiceRules(cssRules(`${sheet}\n${optionFill} { background-color: var(--grimoire-accent); }`)))
      .toEqual([optionFill]);
    // Retry is a second try of an answer already sent, not a second answer.
    expect(filledChoiceRules(cssRules(`${sheet}\n${retryFill} { background: var(--grimoire-accent); }`)))
      .toEqual([retryFill]);
    // Send now and Send N say when answers already given go (§6.6), not a new answer.
    const sendNowFill = '.grimoire-inbox-row .grimoire-inbox-send-now';
    const sendHeldFill = '.grimoire-inbox-held .grimoire-inbox-send-held';
    expect(filledChoiceRules(cssRules(`${sheet}\n${sendNowFill} { background: var(--grimoire-accent); }`)))
      .toEqual([sendNowFill]);
    expect(filledChoiceRules(cssRules(`${sheet}\n${sendHeldFill} { background: var(--grimoire-accent); }`)))
      .toEqual([sendHeldFill]);
  });

  /*
   * The hint is the last line of the card, not a footer band. It carried a rule
   * above it and its own padding, so a card whose choices already sat under a
   * rule ended in two horizontal lines eight pixels apart.
   */
  it('ends the plan card on a line of text, not on a second band', () => {
    const hints = getRule(read(DECISION_SHEETS[1]), '.grimoire-plan-approval-inline .grimoire-ask-hints');

    expect(hints).not.toContain('border-top');
  });

  /*
   * The plan is the card's own material, set flush in it. It was a second card
   * inside the first - its own ring, its own raised ground, its own radius -
   * which is the one thing screen 2d never does: the decision surface has one
   * frame, and what is being decided is written inside it.
   */
  it('sets the plan flush in the card rather than in a card of its own', () => {
    const preview = getRule(read(DECISION_SHEETS[1]), '.grimoire-plan-content-preview');

    expect(preview).toContain('background: none');
    expect(preview).not.toContain('box-shadow: inset');
    expect(preview).not.toContain('border-radius');
  });

  /*
   * One column, one gap: the card's parts are stacked by the card, so a part
   * that grows or is hidden does not leave a row of padding behind it.
   */
  it('stacks the plan card in one column with one gap', () => {
    for (const card of [
      getRule(read(DECISION_SHEETS[1]), '.grimoire-plan-approval-inline'),
      getRule(read(DECISION_SHEETS[2]), '.grimoire-inbox-card'),
    ]) {
      expect(card).toContain('flex-direction: column');
      expect(card).toContain('gap: var(--grimoire-space-12)');
      expect(card).toContain('padding: var(--grimoire-space-14)');
      expect(card).not.toContain('grid-template-rows');
    }
  });
});
