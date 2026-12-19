(async()=>{
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Seven|slow]] go'});
  await ev.sleep(8000);
  const conv=parent.state.currentConversationId;
  window.s5={conv, kid:m.getAllTabs().find(t=>t.role?.parent?.conversationId===conv).state.currentConversationId};
  return window.s5;
})()
