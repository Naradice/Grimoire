(async()=>{
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}, bypassTabLimit:true});
  void parent.controllers.inputController.sendMessage({content:'[[spawn One|slow;Two|slow;Three|slow]] go'});
  await ev.sleep(12000);
  const conv=parent.state.currentConversationId;
  const kids=m.getAllTabs().filter(t=>t.role?.parent?.conversationId===conv);
  const said=parent.state.messages.at(-1).content;
  // Close the parent and one child while the children are working.
  const one=kids[0];
  const oneConv=one.state.currentConversationId;
  await m.closeTab(one.id,true); await m.closeTab(parent.id,true);
  await ev.sleep(2000);
  const again=await m.createTab(oneConv, undefined, {activate:true, bypassTabLimit:true});
  await ev.sleep(3000);
  window.s2={conv,oneConv};
  return {said, kids:kids.length, reopened:{streaming:again.state.isStreaming, messages:again.state.messages.map(x=>x.role+': '+x.content.slice(0,90))}, parentOpen:m.getAllTabs().some(t=>t.state.currentConversationId===conv)};
})()
