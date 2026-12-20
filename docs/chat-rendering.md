# Drawing a long chat

What keeps the chat column quick, why, and which parts a host other than Obsidian can reuse.
The numbers behind it are in [§ Measured](#measured).

## Where the time goes

Layout and markdown, not memory. 200 messages add about 10 MB; drawing and laying them out takes
seconds. So the aim is fewer elements on screen and less markdown parsed, not smaller data.

## Rules

1. **Draw the end.** A long transcript is drawn as its latest 20 messages. Older ones are drawn only
   when the reader goes up, or asks for one (outline, "top").
2. **Give the older end back.** A column left at its end is shortened again, after a second there or
   when its tab is left. Not while a turn runs, not while something older is still running (its
   element receives the result), and not under a reader who has scrolled up.
3. **While text arrives, draw only what can still change.** Finished blocks are drawn once. An
   unfinished top-level code block, or a table past 4,000 characters, is plain text until it ends.
4. **Finish by drawing the whole block once.** This, not the cutting rules, is what makes the result
   equal to drawing it in one go. The cutting only has to be harmless while the answer is written.
5. **Cut only where later words cannot reach back.** Not inside fences, `$$` / `\[` math or `%%`
   comments; not between list items or before indented lines; not at all in a text with reference
   definitions, footnotes or raw HTML. A line is classified only once its newline has arrived.
6. **Slow passes buy a pause.** A long list cannot be cut, so the next pass waits three times as long
   as the last one took (at most a second), for answers and for thinking.
7. **Whatever loads something is unloaded with it.** Each drawn block owns a child component, released
   when the block is drawn again, taken off the column, or the tab is closed.

## What does not depend on Obsidian

| Part | Where | Depends on |
|------|-------|------------|
| Cutting a growing answer | `src/utils/streamingMarkdown.ts` | Nothing. Text in, blocks and tail out |
| Math delimiter handling | `src/utils/markdownMath.ts` | Nothing |
| Swapping the drawn end | `src/features/chat/rendering/StreamingMarkdown.ts` | DOM, and `createDiv` / `createEl` / `empty`; takes the markdown renderer as a function |
| Window, trimming, release | `src/features/chat/rendering/MessageRenderer.ts` | Obsidian `Component` and `MarkdownRenderer` |

A desktop host (for example on Tauri) can take the first two as they are and the third with three
small DOM helpers. It needs its own markdown renderer with a way to release what a block loaded, and
it should keep rules 1–7. The cutting rules assume CommonMark plus Obsidian's `%%` comments and
`![[…]]` embeds; a different renderer should be checked the same way: stream a document in small
pieces, finish it, and compare the elements with drawing it at once.

## Measured

Obsidian 1.15.1 on Windows, one machine, a 446 px column, synthetic text at about 800 characters a
second, no provider. Median of three runs, before and after these rules (2026-12-20). Compare the
shape, not the milliseconds.

| While an answer is written | Longest task before | After |
|----------------------------|---------------------|-------|
| Prose, block of 8,000+ characters, 20 messages drawn | 110 ms | none over 50 ms |
| Prose, block of 30,000+ characters | 270 ms | none over 50 ms |
| Code block, 8,000+ characters | 390 ms | none over 50 ms |
| Code block, 30,000+ characters | 2,600 ms | none over 50 ms |
| Thinking, 30,000+ characters | 95 ms | none over 50 ms |

With 200 messages drawn a run still shows a task of about 60 ms now and then.

| Column | Elements | Relayout on width change | Showing the tab again |
|--------|----------|--------------------------|-----------------------|
| Latest 20 (opening, and after trimming) | 793 | 5-10 ms | 70-125 ms |
| 200 messages all drawn | 7,902 | 65-90 ms | 0.7-1 s |
| 1,000 messages all drawn | 39,502 | 0.3-0.4 s | 3-5 s |

The cost of a fully drawn column did not change; a column now does not stay that way. Components
loaded by two embeds streamed into one answer: 99 before and still loaded after the column was
cleared, 3 after, and none once cleared.
