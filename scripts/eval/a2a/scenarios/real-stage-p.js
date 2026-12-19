// Scenario P: two children, ten steps each, a turn per step, the same words with managed tasks off and on.
// window.evalRun = { tag: 'PL1', fake: false }. Every checkpoint question is answered "Continue" after 10 s,
// long enough for a parent's turn on a notice to end. With `fake: true` the fake worker plays the parts.
(async () => {
  const m = ev.manager();
  const { tag, fake } = window.evalRun;
  const titles = [`${tag}a`, `${tag}b`];
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const mode = await ev.plugin().coreThreadMode('claude', 'claude');
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  window.sendError = undefined;
  const started = Date.now();
  const brief = title => 'Do ten steps, one per turn. In step N (1 to 10), work out N times N. Then record the progress: '
    + 'if you have the report_task tool, report TASK_STATE_WORKING with the text "step N: <the square>". '
    + `After steps 1 to 9, ask the person with ask_human "Step N of ${title} done. Continue?" with the options Continue and Stop, and end your turn. `
    + `After step 10 ask nothing: if you have report_task, report TASK_STATE_COMPLETED with "DONE ${title}"; in either case reply with one line "DONE ${title}".`;
  const message = fake
    ? `[[spawn ${titles.map(title => `${title}|steps`).join(';')}]] please`
    : [
      `Start two threads with start_thread, role Roles/Developer.md, titled ${titles[0]} and ${titles[1]}, each with exactly the task below for its title:`,
      ...titles.map(title => `${title}: """${brief(title)}"""`),
      'After starting them, say that you are waiting and end your turn. Notices about their turns need no action: send nothing to the children and reply "noted".',
      'When both have reported DONE, repeat the two DONE lines. Do not do their work yourself.',
    ].join('\n');
  void parent.controllers.inputController.sendMessage({ content: message }).catch(error => { window.sendError = String(error); });
  const seen = new Map();
  const answered = new Map(titles.map(title => [title, 0]));
  const cards = [];
  let quietSince = 0;
  let changed = Date.now();
  while (Date.now() - started < 1500000) {
    await ev.sleep(3000);
    for (const card of activeDocument.querySelectorAll('.grimoire-permission-request')) {
      if (card.dataset.seen) continue;
      card.dataset.seen = '1';
      // No step needs an approval: one that is asked for is recorded and left for a person.
      cards.push(card.innerText.replace(/\s+/g, ' ').slice(0, 200));
    }
    const inbox = ev.plugin().inbox;
    await inbox.resync();
    for (const { item } of inbox.entries()) {
      const title = item.origin.threadTitle;
      if (item.status !== 'open' || !titles.includes(title) || item.createdAt < started - 5000) continue;
      if (!seen.has(item.id)) { seen.set(item.id, { at: Date.now() }); changed = Date.now(); }
      const entry = seen.get(item.id);
      if (entry.sent || Date.now() - entry.at < 10000) continue;
      const go = (item.options || []).find(option => /continue/i.test(option.label));
      const sent = await inbox.answer(item.id, go ? { optionId: go.id } : { text: 'Continue' });
      if (!sent.ok) window.sendError = JSON.stringify(sent);
      entry.sent = true;
      answered.set(title, answered.get(title) + 1);
      changed = Date.now();
    }
    const busy = m.getAllTabs().some(tab => tab.state.isStreaming);
    if (busy) changed = Date.now();
    const all = titles.every(title => answered.get(title) >= 9);
    if (all && !busy) { quietSince ||= Date.now(); if (Date.now() - quietSince > 45000) break; }
    else quietSince = 0;
    // Nobody is working and nothing is asked: the run has stopped short.
    if (!all && Date.now() - changed > 120000) break;
  }
  const children = m.getAllTabs().filter(tab => tab.role?.parent?.conversationId === parent.state.currentConversationId);
  const turns = parent.state.messages.filter(x => x.role === 'user').map(x => x.content.replace(/\s+/g, ' ').slice(0, 120));
  return { tag, mode, error: window.sendError, seconds: Math.round(((quietSince || Date.now()) - started) / 1000), finished: !!quietSince,
    answered: Object.fromEntries(answered), cards,
    parentWakes: turns.length - 1,
    parentNotices: turns.slice(1),
    childTurns: children.map(tab => tab.state.messages.filter(x => x.role === 'user').length),
    childLast: children.map(tab => tab.state.messages.filter(x => x.role === 'assistant').at(-1)?.content.slice(0, 120)),
    parentLast: parent.state.messages.filter(x => x.role === 'assistant').at(-1)?.content.slice(0, 200) };
})()
