/**
 * @jest-environment jsdom
 */
import { Component, MarkdownRenderer } from 'obsidian';

import { MessageRenderer } from '@/features/chat/rendering/MessageRenderer';

type Options = { cls?: string; text?: string; attr?: Record<string, string> };

function make(parent: HTMLElement, tag: string, options: Options = {}): HTMLElement {
  const el = document.createElement(tag);
  if (options.cls) el.className = options.cls;
  if (options.text) el.textContent = options.text;
  for (const [name, value] of Object.entries(options.attr ?? {})) el.setAttribute(name, value);
  parent.appendChild(el);
  return el;
}

beforeAll(() => {
  Object.assign(HTMLElement.prototype, {
    createDiv(this: HTMLElement, o?: Options) { return make(this, 'div', o); },
    createSpan(this: HTMLElement, o?: Options) { return make(this, 'span', o); },
    createEl(this: HTMLElement, tag: string, o?: Options) { return make(this, tag, o); },
    empty(this: HTMLElement) { this.textContent = ''; },
  });
});

function setup() {
  const column = make(document.body, 'div');
  const view = new Component();
  const loaded = new Set<Component>();
  jest.spyOn(view, 'addChild').mockImplementation((child) => { loaded.add(child); return child; });
  jest.spyOn(view, 'removeChild').mockImplementation((child) => { loaded.delete(child); return child; });
  jest.spyOn(MarkdownRenderer, 'render').mockImplementation(async (_app, markdown, el) => {
    make(el, 'p', { text: markdown });
  });
  const renderer = new MessageRenderer({ app: {}, settings: {} } as never, view, column);
  return { column, renderer, loaded };
}

describe('what a drawn transcript keeps loaded', () => {
  afterEach(() => { jest.restoreAllMocks(); jest.clearAllMocks(); });

  it('unloads what an element held before drawing it again', async () => {
    const { column, renderer, loaded } = setup();
    const el = make(column, 'div');
    await renderer.renderContent(el, 'one');
    await renderer.renderContent(el, 'two');
    expect(loaded.size).toBe(1);
    renderer.dispose();
    expect(loaded.size).toBe(0);
  });

  it('draws only the end of a growing answer again, and lets go of what it replaces', async () => {
    const { column, renderer, loaded } = setup();
    const el = make(column, 'div');
    const draws = MarkdownRenderer.render as jest.Mock;
    await renderer.renderStreamingContent(el, 'One.\n\nTwo');
    await renderer.renderStreamingContent(el, 'One.\n\nTwo.\n');
    await renderer.renderStreamingContent(el, 'One.\n\nTwo.\n more');
    expect(draws.mock.calls.filter(call => call[1] === 'One.\n')).toHaveLength(1);
    expect(Array.from(el.children).map(child => child.textContent)).toEqual(['One.\n', 'Two.\n more']);
    expect(loaded.size).toBe(2);

    await renderer.finishStreamingContent(el, 'One.\n\nTwo.\n more');
    expect(el.children).toHaveLength(1);
    expect(loaded.size).toBe(1);
  });

  it('does not draw a finished answer again when it was drawn whole', async () => {
    const { column, renderer } = setup();
    const el = make(column, 'div');
    await renderer.renderStreamingContent(el, 'Short.');
    await renderer.finishStreamingContent(el, 'Short.');
    expect(MarkdownRenderer.render).toHaveBeenCalledTimes(1);
  });

  const transcript = (count: number) => Array.from({ length: count }, (_, i) => (
    { id: `m${i}`, role: 'user' as const, content: `q${i}`, timestamp: i }
  ));
  const ids = (column: HTMLElement) => Array.from(column.querySelectorAll('[data-message-id]'))
    .map(el => el.getAttribute('data-message-id'));

  it('takes the older end off again and draws it back when asked', () => {
    const { column, renderer, loaded } = setup();
    const messages = transcript(60);
    renderer.setTrimSource(() => messages, () => true);
    renderer.renderMessages(messages, () => 'hi');
    renderer.revealAll();
    expect(ids(column)).toHaveLength(60);

    renderer.trimEarlier();
    expect(ids(column)).toEqual(messages.slice(40).map(msg => msg.id));
    expect(column.querySelectorAll('.grimoire-load-earlier')).toHaveLength(1);
    expect(loaded.size).toBe(20);

    renderer.revealAll();
    expect(ids(column)).toEqual(messages.map(msg => msg.id));
  });

  it('counts messages that arrived after the transcript was drawn', () => {
    const { column, renderer } = setup();
    let messages = transcript(20);
    renderer.setTrimSource(() => [...messages], () => true);
    renderer.renderMessages(messages, () => 'hi');
    messages = transcript(50);
    for (const msg of messages.slice(20)) renderer.addMessage(msg);

    renderer.trimEarlier();
    expect(ids(column)).toEqual(messages.slice(30).map(msg => msg.id));
    renderer.revealAll();
    expect(ids(column)).toEqual(messages.map(msg => msg.id));
  });

  it('shortens a new conversation, whose column was never drawn as a transcript', () => {
    const { column, renderer } = setup();
    make(column, 'div', { cls: 'grimoire-welcome' });
    const messages = transcript(40);
    renderer.setTrimSource(() => messages, () => true);
    for (const msg of messages) renderer.addMessage(msg);

    renderer.trimEarlier();
    expect(ids(column)).toEqual(messages.slice(20).map(msg => msg.id));
    renderer.revealAll();
    expect(ids(column)).toEqual(messages.map(msg => msg.id));
  });

  it.each([
    ['a turn is running', false, null],
    ['something older is still running', true, 'status-running'],
  ])('leaves the column alone while %s', (_name, canTrim, running) => {
    const { column, renderer } = setup();
    const messages = transcript(60);
    renderer.setTrimSource(() => messages, () => canTrim);
    renderer.renderMessages(messages, () => 'hi');
    renderer.revealAll();
    if (running) make(column.querySelector('[data-message-id="m3"]')!, 'div', { cls: running });
    renderer.trimEarlier();
    expect(ids(column)).toHaveLength(60);
  });
});
