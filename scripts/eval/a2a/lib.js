window.ev = {
  plugin: () => app.plugins.plugins.grimoire,
  manager: () => app.plugins.plugins.grimoire.getAllViews()[0].getTabManager(),
  sleep: ms => new Promise(r => setTimeout(r, ms)),
  dump: () => window.ev.manager().getAllTabs().map(t => ({
    id: t.id, conv: t.state.currentConversationId ?? t.conversationId, title: t.role?.notePath, parent: t.role?.parent?.conversationId,
    streaming: t.state.isStreaming, active: t.id === window.ev.manager().getActiveTab()?.id,
    messages: t.state.messages.map(m => `${m.role}${m.id.includes('core') ? '(' + m.id.slice(0, 18) + ')' : ''}: ${(m.content || '').slice(0, 140)}`),
    tools: t.state.messages.flatMap(m => (m.toolCalls || []).map(c => c.name)).length,
  })),
};
'ok'
