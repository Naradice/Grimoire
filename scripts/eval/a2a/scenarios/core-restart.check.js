(async()=>{
  const show=async id=>{let t=ev.manager().getAllTabs().find(t=>(t.state.currentConversationId??t.conversationId)===id); if(t){await ev.manager().switchToTab(t.id); await ev.sleep(5000);} return t?{streaming:t.state.isStreaming, messages:t.state.messages.map(x=>x.role+': '+x.content.slice(-120).replace(/\n/g,' '))}:null};
  const kid=await show(window.s5.kid); const parent=await show(window.s5.conv);
  return {kid, parent, status: await (await ev.plugin().applicationRuntime.coreExecution('claude').client()).getA2aStatus()};
})()
