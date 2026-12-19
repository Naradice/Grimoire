// A task that waits for a person shows it in its thread and can be cancelled there; a turn still running
// behind a closed chat shows Stop when the chat is opened again, and Stop cancels the task.
(async () => {
  const m = ev.manager();
  const inbox = ev.plugin().inbox;
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const row = tab => tab?.dom.messagesEl.querySelector('.grimoire-core-working');
  const shown = tab => row(tab)?.innerText.replace(/\s+/g, ' ') ?? null;
  const allow = () => [...activeDocument.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]')]
    .find(b => /allow once/i.test(b.innerText))?.click();
  const until = async (test, ms = 90000) => {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      const found = await test();
      if (found) return found;
      await ev.sleep(700);
    }
    return null;
  };

  async function ask() {
    const name = 'Wait' + Date.now().toString(36).slice(-4);
    const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
    void parent.controllers.inputController.sendMessage({ content: `[[spawn ${name}|colourheld]] go` });
    const entry = await until(async () => {
      allow();
      await inbox.resync();
      return inbox.entries().find(e => e.item.status === 'open' && e.item.origin.threadTitle === name);
    });
    const child = () => m.getAllTabs().find(t => t.role?.parent?.conversationId === parent.state.currentConversationId);
    return { name, parent, entry, child };
  }

  const out = {};

  const first = await ask();
  if (!first.entry) return { error: 'no question', tabs: ev.dump() };
  await m.switchToTab(first.child().id);
  out.waiting = await until(() => (/waiting/i.test(shown(first.child()) ?? '') ? shown(first.child()) : null), 30000);
  row(first.child())?.querySelector('button')?.click();
  out.rowGoneAfterCancel = !!await until(() => !row(first.child()), 30000);
  out.itemClosedAfterCancel = !!await until(async () => {
    await inbox.resync();
    return !inbox.entries().some(e => e.item.id === first.entry.item.id && e.item.status === 'open');
  }, 30000);

  const second = await ask();
  if (!second.entry) return { ...out, error: 'no second question' };
  await ev.sleep(5000);
  void inbox.answer(second.entry.item.id, { optionId: second.entry.item.options[1].id });
  await until(() => second.child()?.state.isStreaming);
  await ev.sleep(2000);
  const conversation = second.child().state.currentConversationId;
  await m.closeTabForUndo(second.child().id);
  await ev.sleep(1500);
  const reopened = await m.createTab(conversation, undefined, { activate: true, bypassTabLimit: true });
  out.reopened = await until(() => shown(reopened), 10000);
  row(reopened)?.querySelector('button')?.click();
  out.rowGoneAfterStop = !!await until(() => !row(reopened), 15000);
  await ev.sleep(25000);
  return { ...out, names: [first.name, second.name] };
})()
