// The turn that carries the person's answer is under way: close the child's chat (window.how = 'close'), which
// must leave the run and its task alone, or press Stop ('stop'), which cancels as it does for a woken turn.
(async () => {
  const m = ev.manager();
  const how = window.how || 'close';
  const name = 'Hold' + Date.now().toString(36).slice(-4);
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const started = Date.now();
  void parent.controllers.inputController.sendMessage({ content: `[[spawn ${name}|colourheld]] go` });
  const childOf = () => m.getAllTabs().find(t => t.role?.parent?.conversationId === parent.state.currentConversationId);
  const inbox = ev.plugin().inbox;
  let entry;
  let allowed = false;
  while (!entry && Date.now() - started < 90000) {
    await ev.sleep(1500);
    const button = [...activeDocument.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]')]
      .find(b => /allow once/i.test(b.innerText));
    if (button && !allowed) { button.click(); allowed = true; }
    await inbox.resync();
    entry = inbox.entries().find(e => e.item.status === 'open' && e.item.origin.threadTitle === name);
  }
  if (!entry) return { name, error: 'no question', tabs: ev.dump() };
  await ev.sleep(5000);
  const green = entry.item.options[1].id;
  void inbox.answer(entry.item.id, { optionId: green });
  let child;
  while (Date.now() - started < 120000) {
    await ev.sleep(500);
    child = childOf();
    if (child?.state.isStreaming) break;
  }
  const streaming = !!child?.state.isStreaming;
  await ev.sleep(4000);
  if (how === 'stop') child.controllers.inputController.cancelStreaming();
  else await m.closeTabForUndo(child.id);
  await ev.sleep(35000);
  return { name, how, allowed, streaming, childOpen: !!childOf(),
    parent: parent.state.messages.filter(x => x.role === 'user').slice(1).map(x => x.content.replace(/\s+/g, ' ').slice(0, 220)) };
})()
