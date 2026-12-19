// A Core-run chat asks the person; the answer is given in the plugin's inbox.
(async () => {
  const tab = await ev.manager().createTab(null, undefined, { activate: true, bypassTabLimit: true });
  void tab.controllers.inputController.sendMessage({ content: '[[ask Ship the build today?]]' });
  await ev.sleep(9000);
  const inbox = ev.plugin().inbox;
  await inbox.resync();
  const entry = inbox.entries().find(e => e.item.status === 'open' && e.item.question.startsWith('Ship'));
  await inbox.answer(entry.item.id, { optionId: entry.item.options[0].id });
  await ev.sleep(20000);
  return tab.state.messages.map(x => x.role + ': ' + x.content.slice(0, 160));
})()
