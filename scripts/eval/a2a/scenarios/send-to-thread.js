(async()=>{
  const click=async label=>{await ev.sleep(800); [...activeDocument.querySelectorAll('.modal button')].filter(b=>b.textContent===label).slice(-1).forEach(b=>b.click());};
  app.commands.executeCommandById('grimoire:core-managed-tasks-on'); await click('Turn on'); await ev.sleep(1500);
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Ten|fast]] go'});
  await ev.sleep(20000);
  await m.switchToTab(parent.id);
  void parent.controllers.inputController.sendMessage({content:'[[send Ten|again]]'});
  await ev.sleep(25000);
  const conv=parent.state.currentConversationId;
  const kid=m.getAllTabs().find(t=>t.role?.parent?.conversationId===conv);
  const show=t=>t.state.messages.map(x=>x.role+': '+x.content.slice(0,100).replace(/\n/g,' '));
  return {parent:show(parent), kid:kid&&show(kid)};
})()
