// With managed tasks off, the plugin itself tells the parent, once.
(async () => {
  await app.commands.executeCommandById('grimoire:core-managed-tasks-off');
  await ev.sleep(1500);
  const parent = await ev.manager().createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  void parent.controllers.inputController.sendMessage({ content: '[[spawn Old' + Date.now().toString(36).slice(-4) + '|fast]] go' });
  await ev.sleep(35000);
  const told = parent.state.messages.filter(x => x.role === 'user').map(x => x.content.slice(0, 90).replace(/\n/g, ' '));
  return { mode: await ev.plugin().coreThreadMode('claude', 'claude'), told };
})()
