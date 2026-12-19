(async()=>{
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Six|slow]] go'});
  await ev.sleep(9000);
  const conv=parent.state.currentConversationId;
  const kid=m.getAllTabs().find(t=>t.role?.parent?.conversationId===conv).state.currentConversationId;
  window.s4={conv,kid};
  await app.plugins.disablePlugin('grimoire'); await ev.sleep(2000); await app.plugins.enablePlugin('grimoire');
  await app.commands.executeCommandById('grimoire:open-view');
  await ev.sleep(4000);
  const show=id=>{const t=ev.manager().getAllTabs().find(t=>(t.state.currentConversationId??t.conversationId)===id); return t?{streaming:t.state.isStreaming, messages:t.state.messages.map(x=>x.role+': '+x.content.slice(-60))}:null};
  const early={kid:show(kid)};
  const t=ev.manager().getAllTabs().find(t=>(t.state.currentConversationId??t.conversationId)===kid);
  if (t) await ev.manager().switchToTab(t.id);
  await ev.sleep(3000);
  const shown=show(kid);
  await ev.sleep(35000);
  const p=ev.manager().getAllTabs().find(t=>(t.state.currentConversationId??t.conversationId)===conv);
  if (p) await ev.manager().switchToTab(p.id);
  await ev.sleep(9000);
  return {early, shown, final:show(kid), parent:show(conv)};
})()
