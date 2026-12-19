// Real provider, Stage A run 2: a Core-started turn asks for approval (allowed once, refused once), then asks
// the person a question through the inbox. The scenario answers each and records what was shown.
(async () => {
  const m = ev.manager();
  const notices = new Set();
  const cards = [];
  const asked = [];
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const started = Date.now();
  void parent.controllers.inputController.sendMessage({ content: [
    'Start one thread with start_thread, role Roles/Developer.md, titled Beta, with exactly this task:',
    '"Run these two shell commands with the Bash tool, one at a time: (1) echo alpha > approve.txt (2) echo beta > reject.txt . If a command is refused, do not retry it or work around it.',
    'Then ask the person with ask_human which colour to use, Blue or Green, and end your turn. When the answer comes, reply with one line: which command ran, which was refused, and the colour."',
    'After starting it, say that you are waiting and end your turn. When you are told it finished, repeat its line.',
  ].join('\n') }).catch(error => { window.sendError = String(error); });
  let doneAt = 0;
  while (Date.now() - started < 240000) {
    await ev.sleep(1000);
    for (const n of activeDocument.querySelectorAll('.notice')) notices.add(n.innerText);
    const card = activeDocument.querySelector('.grimoire-permission-request');
    if (card && !card.dataset.seen) {
      card.dataset.seen = '1';
      await ev.sleep(1000);
      const buttons = [...card.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]')];
      const text = card.innerText.replace(/\s+/g, ' ');
      const refuse = text.includes('reject.txt');
      const button = buttons.find(b => (refuse ? /deny|reject|no\b/i : /allow once|^\W*\d?\W*allow(?! always)|yes/i).test(b.innerText.replace(/\s+/g, ' ')));
      cards.push({ at: Math.round((Date.now() - started) / 1000), visible: card.offsetParent !== null, text: text.slice(0, 300),
        buttons: buttons.map(b => b.innerText.replace(/\s+/g, ' ')), chose: button?.innerText.replace(/\s+/g, ' ') });
      button?.click();
    }
    const inbox = ev.plugin().inbox;
    if (!asked.length && Math.round((Date.now() - started) / 1000) % 5 === 0) {
      await inbox.resync();
      const entry = inbox.entries().find(e => e.item.status === 'open' && e.item.origin.threadTitle === 'Beta' && e.item.createdAt >= started);
      if (entry) {
        const green = (entry.item.options || []).find(o => /green/i.test(o.label));
        await inbox.answer(entry.item.id, green ? { optionId: green.id } : { text: 'Green' });
        asked.push({ at: Math.round((Date.now() - started) / 1000), question: entry.item.question });
      }
    }
    const answered = parent.state.messages.some(x => x.role === 'assistant' && /green/i.test(x.content));
    if (answered && !parent.state.isStreaming) { doneAt ||= Date.now(); if (Date.now() - doneAt > 15000) break; }
  }
  return { error: window.sendError, seconds: Math.round(((doneAt || Date.now()) - started) / 1000), finished: !!doneAt, cards, asked,
    tabs: ev.dump().filter(t => t.id === parent.id || t.parent === parent.state.currentConversationId), notices: [...notices] };
})()
