(async()=>{
  const m=ev.manager();
  const all=()=>m.getAllTabs().filter(t=>[window.s2.conv,window.s2.oneConv].includes(t.state.currentConversationId??t.conversationId)).map(t=>({conv:(t.state.currentConversationId??t.conversationId).slice(-9),streaming:t.state.isStreaming,messages:t.state.messages.map(x=>x.role+': '+x.content.slice(0,200))}));
  const stored=id=>ev.plugin().getConversationSync(id).messages.map(x=>x.role+': '+x.content.slice(-90));
  return {open:all(), one:stored(window.s2.oneConv), parent:stored(window.s2.conv)};
})()
