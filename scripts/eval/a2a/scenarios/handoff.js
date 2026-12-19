(async()=>{
  const click=async label=>{await ev.sleep(800); [...activeDocument.querySelectorAll('.modal button')].filter(b=>b.textContent===label).slice(-1).forEach(b=>b.click());};
  app.commands.executeCommandById('grimoire:core-managed-tasks-shadow'); await ev.sleep(1500);
  app.commands.executeCommandById('grimoire:core-managed-tasks-on'); await click('Turn on'); await ev.sleep(1500);
  const mode=await ev.plugin().coreThreadMode('claude','claude');
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Nine|slow]] go'});
  await ev.sleep(9000);
  const conv=parent.state.currentConversationId;
  await m.closeTab(parent.id,true);
  const closed=!m.getAllTabs().some(t=>t.state.currentConversationId===conv);
  app.commands.executeCommandById('grimoire:core-managed-tasks-handoff'); await click('Hand back');
  await ev.sleep(45000);
  const t=m.getAllTabs().find(t=>(t.state.currentConversationId??t.conversationId)===conv);
  const c=await ev.plugin().getConversationById(conv);
  return {mode, closed, openedInBackground:!!t, after:await ev.plugin().coreThreadMode('claude','claude'), parent:c.messages.map(x=>x.role+': '+x.content.slice(0,140).replace(/\n/g,' '))};
})()
