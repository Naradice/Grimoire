import { splitStreamingMarkdown } from '../../../utils/streamingMarkdown';

/** Draws markdown into a host and answers with what releases what it loaded. */
export type DrawMarkdown = (host: HTMLElement, markdown: string) => Promise<() => void>;

interface Drawn {
  nodes: ChildNode[];
  release: () => void;
}

/**
 * One block of an answer while it is being written. Finished blocks are drawn
 * once; each pass draws only the end again. The elements are put straight into
 * `el`, so it looks like the answer drawn whole.
 */
export class StreamingMarkdown {
  private blocks: string[] = [];
  private readonly drawn: Drawn[] = [];
  private tail: Drawn[] = [];
  private plainEl: HTMLElement | null = null;

  constructor(private readonly el: HTMLElement) {}

  /** True when what is on screen is the whole text drawn in one go. */
  async render(markdown: string, draw: DrawMarkdown): Promise<boolean> {
    const parts = splitStreamingMarkdown(markdown);
    const kept = this.blocks.every((block, i) => parts.blocks[i] === block);
    if (!kept) this.clear();

    const added: Drawn[] = [];
    for (const block of parts.blocks.slice(this.blocks.length)) {
      added.push(await this.drawAside(block, draw));
    }
    const before = parts.plain ? parts.plain.before : parts.tail;
    const tail = before.trim() ? [await this.drawAside(before, draw)] : [];

    // Everything is ready: swap the old end for the new one in one step.
    for (const old of this.tail) discard(old);
    this.plainEl?.remove();
    this.plainEl = null;
    for (const part of [...added, ...tail]) {
      for (const node of part.nodes) this.el.appendChild(node);
    }
    this.drawn.push(...added);
    this.blocks = parts.blocks;
    this.tail = tail;
    if (parts.plain) {
      this.plainEl = this.el.createEl('pre', { cls: 'grimoire-streaming-plain' });
      this.plainEl.createEl('code', { text: parts.plain.text });
    }
    return parts.blocks.length === 0 && !parts.plain;
  }

  private async drawAside(markdown: string, draw: DrawMarkdown): Promise<Drawn> {
    const host = this.el.createDiv({ cls: 'grimoire-hidden' });
    const release = await draw(host, markdown);
    const nodes = Array.from(host.childNodes);
    host.remove();
    return { nodes, release };
  }

  private clear(): void {
    for (const part of [...this.drawn, ...this.tail]) discard(part);
    this.drawn.length = 0;
    this.tail = [];
    this.blocks = [];
    this.plainEl?.remove();
    this.plainEl = null;
    this.el.empty();
  }
}

function discard(part: Drawn): void {
  part.release();
  for (const node of part.nodes) node.parentNode?.removeChild(node);
}
