// A delegated task asks for permission. Leaves the answer given; task-permission.check.js reads what came of it.
(async () => {
  const parent = await ev.manager().createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const name = 'Gate' + Date.now().toString(36).slice(-4);
  void parent.controllers.inputController.sendMessage({ content: `[[spawn ${name}|auth]] go` });
  await ev.sleep(20000);
  const inbox = ev.plugin().inbox;
  await inbox.resync();
  const entry = inbox.entries().find(e => e.item.status === 'open' && e.item.question.includes('auth_required'));
  window.permission = { item: entry.item.id, task: entry.item.question.match(/task-\w+/)[0], parent };
  await inbox.answer(entry.item.id, { text: 'Yes, use the staging account.' });
  return { task: window.permission.task, question: entry.item.question };
})()
