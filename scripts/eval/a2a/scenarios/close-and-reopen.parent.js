(async()=>{
  const m=ev.manager();
  const one=m.getAllTabs().find(t=>t.state.currentConversationId===window.s2.oneConv);
  const parent=await m.createTab(window.s2.conv, undefined, {activate:true, bypassTabLimit:true});
  await ev.sleep(6000);
  const show=t=>({streaming:t.state.isStreaming, messages:t.state.messages.map(x=>x.role+(x.id.includes('core')?'*':'')+': '+x.content.slice(-80).replace(/\n/g,' '))});
  return {one:show(one), parent:show(parent)};
})()
