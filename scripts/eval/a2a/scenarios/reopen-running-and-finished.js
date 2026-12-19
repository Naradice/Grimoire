(async()=>{
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn Four|slow;Five|slow]] go'});
  await ev.sleep(9000);
  const conv=parent.state.currentConversationId;
  const kids=m.getAllTabs().filter(t=>t.role?.parent?.conversationId===conv);
  const [a,b]=kids.map(t=>t.state.currentConversationId);
  for (const t of kids) await m.closeTab(t.id,true);
  await ev.sleep(2000);
  const show=t=>({streaming:t.state.isStreaming, messages:t.state.messages.map(x=>x.role+': '+x.content.slice(-60))});
  // Four is reopened while it runs, Five after it has finished.
  const four=await m.createTab(a, undefined, {activate:true, bypassTabLimit:true});
  await ev.sleep(6000);
  const live=show(four);
  await ev.sleep(25000);
  const five=await m.createTab(b, undefined, {activate:true, bypassTabLimit:true});
  await ev.sleep(6000);
  return {live, four:show(four), five:show(five), errors: window.sendError};
})()
