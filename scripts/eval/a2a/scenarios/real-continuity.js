// Real provider, Stage A run 1: a child streams and uses the task tools, its parent is woken once and remembers.
(async () => {
  const m = ev.manager();
  const notices = new Set();
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const started = Date.now();
  void parent.controllers.inputController.sendMessage({ content: [
    'Remember the code word PELICAN-47. Do not put it in anything you send to another thread.',
    'Start one thread with start_thread, role Roles/Developer.md, titled Alpha, with this task:',
    '"Use report_task to report progress three times, one short note each. Then write eight numbered sentences about rivers, and end with the sum of 17 and 25."',
    'After starting it, say that you are waiting and end your turn.',
    'When you are told it finished, reply in one line with the code word and the sum it gave.',
  ].join('\n') }).catch(error => { window.sendError = String(error); });
  const lengths = [];
  let doneAt = 0;
  while (Date.now() - started < 180000) {
    await ev.sleep(400);
    for (const n of activeDocument.querySelectorAll('.notice')) notices.add(n.innerText);
    const child = m.getAllTabs().find(t => t.role?.parent?.conversationId === parent.state.currentConversationId);
    if (child) {
      const last = child.state.messages.filter(x => x.role === 'assistant').at(-1);
      const size = (last?.content || '').length;
      if (size && size !== lengths.at(-1)) lengths.push(size);
    }
    const answered = parent.state.messages.some(x => x.role === 'assistant' && x.content.includes('PELICAN-47'));
    if (answered && !parent.state.isStreaming) { doneAt ||= Date.now(); if (Date.now() - doneAt > 15000) break; }
  }
  return { error: window.sendError, seconds: Math.round(((doneAt || Date.now()) - started) / 1000), childStreamSteps: lengths.length,
    tabs: ev.dump().filter(t => t.id === parent.id || t.parent === parent.state.currentConversationId), notices: [...notices] };
})()
