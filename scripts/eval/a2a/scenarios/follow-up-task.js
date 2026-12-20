// More is asked of a developer whose task has ended: the same tab and session should take it.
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
  await app.vault.create(`${dir}/PM.md`, `---\nspawn:\n  - role: ${dir}/Developer.md\n    max: 2\n---\nYou manage.\n`);
  await app.vault.create(`${dir}/Developer.md`, 'You build.\n');
  for (const file of fs.readdirSync(home)) if (file.startsWith('known-')) fs.unlinkSync(path.join(home, file));
  const report = text => [['report_task', { taskId: '{task}', state: 'TASK_STATE_COMPLETED', text }]];
  fs.writeFileSync(path.join(home, 'play.json'), JSON.stringify([
    { has: ['[[start]]'], calls: [['delegate_task', { assigneeAgent: '{Developer}', text: 'write a number [[one]]' }]] },
    { has: ['You asked: write a number'], calls: [['delegate_task', { assigneeAgent: '{Developer}', text: 'append its double [[two]]', followsTaskId: '{task}' }]] },
    { has: ['[[two]]'], lacks: ['You asked:'], calls: report('DOUBLED') },
    { has: ['[[one]]'], lacks: ['You asked:'], calls: report('21') },
  ]));
  await ev.sleep(1000);
  const since = Date.now();
  const m = ev.manager();
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: `${dir}/PM.md` }, bypassTabLimit: true });
  void parent.controllers.inputController.sendMessage({ content: '[[start]] go' });
  await ev.sleep(30000);
  fs.unlinkSync(path.join(home, 'play.json'));
  const seen = fs.readFileSync(path.join(home, 'turns.ndjson'), 'utf8').split('\n').filter(Boolean).map(JSON.parse).filter(e => e.at >= since);
  return {
    tabs: ev.dump().map(t => ({ id: t.id, messages: t.messages.length })),
    tools: seen.filter(e => e.event === 'tool').map(e => `${e.name} ${e.isError ? 'ERROR ' : ''}${String(e.content).slice(0, 80)}`),
    turns: seen.filter(e => e.event === 'turn').map(e => `${String(e.threadId).slice(-12)} resume=${e.resume ?? e.sessionId ?? '-'} ${e.prompt.replace(/\s+/g, ' ').slice(0, 70)}`),
  };
})()
