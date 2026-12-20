// A delegation naming a provider, model and reasoning, and one naming a provider that cannot be chosen.
(async () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const home = path.dirname(app.vault.adapter.getBasePath());
  const plugin = ev.plugin();
  const client = await plugin.connectCore();
  await client.setA2aSettings({ ...await client.getA2aSettings(), enabled: true, allowFullAccess: false });
  plugin.settings.permissionMode = window.evalMode ?? 'approval_required';
  await plugin.saveSettings();
  const dir = `Tabs/${Date.now().toString(36)}`;
  await app.vault.createFolder('Tabs').catch(() => undefined);
  await app.vault.createFolder(dir);
  await app.vault.create(`${dir}/PM.md`, `---\nspawn:\n  - role: ${dir}/Developer.md\n    max: 2\n---\nYou manage.\n` + 'x'.repeat(17000));
  await app.vault.create(`${dir}/Developer.md`, 'You build.\n');
  for (const file of fs.readdirSync(home)) if (file.startsWith('known-')) fs.unlinkSync(path.join(home, file));
  const report = text => [['report_task', { taskId: '{task}', state: 'TASK_STATE_COMPLETED', text }]];
  fs.writeFileSync(path.join(home, 'play.json'), JSON.stringify([
    { has: ['[[start]]'], calls: [['delegate_tasks', { groupId: 'g', tasks: [
      { assigneeAgent: '{Developer}', text: 'alpha [[one]]', provider: 'claude', model: 'claude-opus-5-5', reasoning: 'high' },
      { assigneeAgent: '{Developer}', text: 'beta [[two]]', provider: 'nowhere' }] }]] },
    { has: ['[[one]]'], lacks: ['You asked:'], calls: report('ONE DONE') },
    { has: ['[[retry]]'], calls: [['delegate_task', { assigneeAgent: '{Developer}', text: 'gamma [[two]]', provider: 'claude', model: 'claude-opus-5-5', reasoning: 'high' }]] },
    { has: ['[[two]]'], lacks: ['You asked:'], calls: report('TWO DONE') },
  ]));
  await ev.sleep(1000);
  const since = Date.now();
  const m = ev.manager();
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: `${dir}/PM.md` }, bypassTabLimit: true });
  void parent.controllers.inputController.sendMessage({ content: '[[start]] go' });
  await ev.sleep(20000);
  void parent.controllers.inputController.sendMessage({ content: '[[retry]] again' });
  await ev.sleep(20000);
  fs.unlinkSync(path.join(home, 'play.json'));
  const seen = fs.readFileSync(path.join(home, 'turns.ndjson'), 'utf8').split('\n').filter(Boolean).map(JSON.parse).filter(e => e.at >= since);
  return {
    tabs: ev.dump().map(t => ({ ...t, conv: (t.conv || '').slice(0, 24), name: plugin.getConversationList().find(c => c.id === (ev.manager().getAllTabs().find(x => x.id === t.id).conversationId))?.title })),
    tools: seen.filter(e => e.event === 'tool').map(e => `${e.name} ${e.isError ? 'ERROR ' : ''}${String(e.content).slice(0, 200)}`),
    models: plugin.getConversationList().slice(0, 2).map(c => { const x = plugin.getConversationSync(c.id) ?? c; return `${x.title} ${x.model} ${x.reasoning}`; }),
    turns: seen.filter(e => e.event === 'turn').map(e => `${String(e.threadId).slice(0, 40)} ${e.model} ${e.reasoning} ${e.prompt.replace(/\s+/g, ' ').slice(0, 90)}`),
  };
})()
