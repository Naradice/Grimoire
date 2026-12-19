// Stage B: the same task with the plugin's own parent notices (managed off) or Core's (managed on).
// window.evalRun = { tag: 'L1' }. One approval (allowed), one question to the person (answered Green).
(async () => {
  const m = ev.manager();
  const tag = window.evalRun.tag;
  const cards = [];
  const asked = [];
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const mode = await ev.plugin().coreThreadMode('claude', 'claude');
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const started = Date.now();
  void parent.controllers.inputController.sendMessage({ content: [
    `Start one thread with start_thread, role Roles/Developer.md, titled ${tag}, with exactly this task:`,
    `"Run this shell command with the Bash tool: echo ${tag} > out-${tag}.txt . Then ask the person with ask_human which colour to use, Blue or Green, and end your turn. When the answer comes, reply with one line: whether the command ran, and the colour."`,
    'After starting it, say that you are waiting and end your turn. When you are told it finished, repeat its line. Do not do the work yourself.',
  ].join('\n') }).catch(error => { window.sendError = String(error); });
  let quietSince = 0;
  let answeredAt = 0;
  while (Date.now() - started < 240000) {
    await ev.sleep(1000);
    for (const card of activeDocument.querySelectorAll('.grimoire-permission-request')) {
      if (card.dataset.seen) continue;
      card.dataset.seen = '1';
      await ev.sleep(17000);
      const notice = [...activeDocument.querySelectorAll('.notice')].some(n => n.innerText.includes(tag));
      const button = [...card.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]')]
        .find(b => /allow once/i.test(b.innerText.replace(/\s+/g, ' ')));
      const text = card.innerText.replace(/\s+/g, ' ').slice(0, 200);
      const ok = text.includes(`out-${tag}.txt`);
      cards.push({ text, allowed: ok && !!button, noticeShown: notice });
      if (ok) button?.click();
    }
    const inbox = ev.plugin().inbox;
    if (!asked.length && Math.round((Date.now() - started) / 1000) % 5 === 0) {
      await inbox.resync();
      const entry = inbox.entries().find(e => e.item.status === 'open' && e.item.origin.threadTitle === tag);
      if (entry) {
        const green = (entry.item.options || []).find(o => /green/i.test(o.label));
        const sent = await inbox.answer(entry.item.id, green ? { optionId: green.id } : { text: 'Green' });
        if (!sent.ok) window.sendError = JSON.stringify(sent);
        answeredAt = Date.now();
        asked.push({ at: Math.round((answeredAt - started) / 1000), question: entry.item.question });
      }
    }
    const busy = m.getAllTabs().some(t => t.state.isStreaming);
    const last = parent.state.messages.filter(x => x.role === 'assistant').at(-1)?.content ?? '';
    const done = answeredAt && !busy && /green/i.test(last);
    if (!done) quietSince = 0;
    else { quietSince ||= Date.now(); if (Date.now() - quietSince > 45000) break; }
  }
  const file = await app.vault.adapter.exists(`out-${tag}.txt`);
  const child = m.getAllTabs().find(t => t.role?.parent?.conversationId === parent.state.currentConversationId);
  return { tag, mode, error: window.sendError, seconds: Math.round(((quietSince || Date.now()) - started) / 1000), finished: !!quietSince,
    fileWritten: file, cards, asked,
    parentTurns: parent.state.messages.filter(x => x.role === 'user').map(x => x.content.replace(/\s+/g, ' ').slice(0, 110)),
    parentLast: parent.state.messages.filter(x => x.role === 'assistant').at(-1)?.content.slice(0, 200),
    childTurns: child?.state.messages.filter(x => x.role === 'user').length,
    childTools: child?.state.messages.flatMap(x => (x.toolCalls || []).map(c => c.name)) };
})()
