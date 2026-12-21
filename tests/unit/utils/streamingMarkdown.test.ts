import { PLAIN_TABLE_ABOVE, splitStreamingMarkdown } from '@/utils/streamingMarkdown';

const split = (text: string) => splitStreamingMarkdown(text);

describe('splitStreamingMarkdown', () => {
  it('cuts at a blank line once the line after it is complete', () => {
    expect(split('One.\n\nTwo').blocks).toEqual([]);
    expect(split('One.\n\nTwo.\n')).toMatchObject({ blocks: ['One.\n'], tail: 'Two.\n' });
  });

  it('keeps a loose list and its indented continuation together', () => {
    expect(split('1. a\n\n2. b\n\n   more\n').blocks).toEqual([]);
    expect(split('- a\n\n- b\n\nAfter.\n').blocks).toEqual(['- a\n\n- b\n']);
  });

  it('does not cut inside a code fence, and shows the open one as text', () => {
    const parts = split('Intro.\n```ts\nconst a = 1;\n\nconst b = 2;\n');
    expect(parts.blocks).toEqual(['Intro.']);
    expect(parts.plain).toEqual({ before: '', text: 'const a = 1;\n\nconst b = 2;\n' });
  });

  it('finishes a code block where its fence closes', () => {
    expect(split('```\na\n```\nNext\n')).toMatchObject({ blocks: ['```\na\n```'], plain: null });
  });

  it('closes a fence only with a fence of its own kind and length', () => {
    expect(split('````\n```\n\nstill code\n').blocks).toEqual([]);
    expect(split('~~~\n```\n\nstill code\n').blocks).toEqual([]);
  });

  it('leaves a fence inside a list to markdown', () => {
    expect(split('- item\n  ```\n  code\n').plain).toBeNull();
  });

  it('does not cut inside display math or an Obsidian comment', () => {
    expect(split('$$\na\n\nb\n').blocks).toEqual([]);
    expect(split('\\[\na\n\nb\n').blocks).toEqual([]);
    expect(split('%% note\n\nstill hidden\n').blocks).toEqual([]);
  });

  it.each([
    ['a reference definition', 'See [x].\n\nMore.\n\n[x]: https://example.com\n'],
    ['a footnote', 'Claim.[^1]\n\nMore.\n'],
    ['raw HTML', '<details>\n\nhidden\n'],
  ])('leaves the text whole for %s', (_name, text) => {
    expect(split(text)).toEqual({ blocks: [], tail: text, plain: null });
  });

  it('shows a long unfinished table as text', () => {
    const table = `| a |\n|---|\n${'| row |\n'.repeat(PLAIN_TABLE_ABOVE / 7)}`;
    expect(split(`Head.\n\n${table}`).plain).toEqual({ before: '', text: table });
    expect(split('| a |\n|---|\n| b |\n').plain).toBeNull();
  });

  it('only ever appends finished blocks as ordinary text grows', () => {
    const text = 'Para one.\n\n- a\n- b\n\nPara two.\n\n```js\nx\n\ny\n```\n\n| a |\n|---|\n| 1 |\n\n$$\nm\n$$\n\nEnd.\n';
    let before: string[] = [];
    for (let length = 1; length <= text.length; length++) {
      const { blocks } = split(text.slice(0, length));
      expect(blocks.slice(0, before.length)).toEqual(before);
      before = blocks;
    }
    expect(before.length).toBeGreaterThan(3);
  });
});
