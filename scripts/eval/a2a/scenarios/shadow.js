(async()=>{
  app.commands.executeCommandById('grimoire:core-managed-tasks-off');
  await ev.sleep(1500);
  app.commands.executeCommandById('grimoire:core-managed-tasks-shadow');
  await ev.sleep(1500);
  const mode=await ev.plugin().coreThreadMode('claude','claude');
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Eight|fast]] go'});
  await ev.sleep(20000);
  const conv=parent.state.currentConversationId;
  const client=await ev.plugin().applicationRuntime.coreExecution('claude').client();
  return {mode, parent:parent.state.messages.map(x=>x.role+': '+x.content.slice(0,160).replace(/\n/g,' ')), report:await client.getShadowReport(), errors:window.sendError};
})()
