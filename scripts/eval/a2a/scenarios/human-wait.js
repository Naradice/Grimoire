// Waiting for a person, against a real wordstation with shortened times: reminders, escalation, expiry with
// withdrawal, an answer recorded before expiry, and a cancel. This asks three questions and returns at the first
// reminder of each, so that Core can be restarted in the middle; human-wait.check reads what came of it.
(async () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const vault = app.vault.adapter.getBasePath();
  const home = path.dirname(vault);
  const m = ev.manager();
  const inbox = ev.plugin().inbox;
  const times = { remindEveryMs: 40000, reminders: 2, failAfterMs: 180000 };
  // Kept on `ev`, which the check reads; run `lib.js` again only after a reload.
  ev.core = (method, route, body) => new Promise((resolve, reject) => {
    const { baseUrl, token } = JSON.parse(fs.readFileSync(path.join(vault, '.obsidian/plugins/grimoire/core-connection.json'), 'utf8'));
    const request = require('node:http').request(baseUrl + route,
      { method, headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' } }, response => {
        let text = '';
        response.on('data', chunk => { text += chunk; });
        response.on('end', () => resolve({ status: response.statusCode, body: text ? JSON.parse(text) : null }));
      });
    request.on('error', reject);
    request.end(body ? JSON.stringify(body) : undefined);
  });
  const set = await ev.core('PUT', '/a2a/settings/human-wait', times);
  if (set.status !== 200) return { error: 'times not set', status: set.status };

  const tag = 'HW' + Date.now().toString(36).slice(-5);
  const dir = `Waits/${tag}`;
  await app.vault.createFolder('Waits').catch(() => undefined);
  await app.vault.createFolder(dir);
  const roles = ['Expire', 'Answer', 'Cancel'];
  const spawn = `spawn:\n${roles.map(role => `  - role: ${dir}/${role}.md`).join('\n')}`;
  await app.vault.create(`${dir}/PM.md`, `---\n${spawn}\n---\nYou manage.\n`);
  for (const role of roles) await app.vault.create(`${dir}/${role}.md`, `You ask.\n`);
  for (const file of fs.readdirSync(home)) if (file.startsWith('known-')) fs.unlinkSync(path.join(home, file));
  const ask = role => ['ask_human', { question: `${tag} ${role}: which way?`, options: [{ id: 'left', label: 'Left' }, { id: 'right', label: 'Right' }] }];
  fs.writeFileSync(path.join(home, 'play.json'), JSON.stringify([
    { has: ['[[start]]'], calls: roles.map(role => ['start_thread', { role: `${dir}/${role}.md`, title: `${tag}-${role}`, message: `[[q ${role}]]` }]) },
    ...roles.map(role => ({ has: [`[[q ${role}]]`], lacks: ['You asked:'], calls: [ask(role)] })),
    { has: ['[Grimoire inbox'], calls: [['report_task', { taskId: '{own}', state: 'TASK_STATE_COMPLETED', text: 'ANSWERED' }]] },
  ]));
  await ev.sleep(1000);
  const since = Date.now();
  for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: `${dir}/PM.md` }, bypassTabLimit: true });
  void parent.controllers.inputController.sendMessage({ content: '[[start]] go' });
  ev.wait = { tag, since, times, home, parent: () => `chat-conversation-${parent.state.currentConversationId}`, seen: new Map() };
  // Everything the server has shown under this run, by item: what it asked and each status it had.
  ev.wait.look = async () => {
    await inbox.resync();
    const tasks = new Set([...ev.wait.seen.values()].map(item => item.question.match(/task-\w+/)?.[0]).filter(Boolean));
    for (const { item } of inbox.entries()) {
      const task = item.question.match(/task-\w+/)?.[0];
      const ours = item.question.includes(tag) || ev.wait.seen.has(item.id)
        || String(item.origin?.threadTitle ?? '').startsWith(tag)
        || (task && item.createdAt >= since);
      if (!ours) continue;
      const kept = ev.wait.seen.get(item.id) ?? { question: item.question, statuses: [], at: Math.round((Date.now() - since) / 1000) };
      if (kept.statuses.at(-1) !== item.status) kept.statuses.push(item.status);
      ev.wait.seen.set(item.id, kept);
    }
    return inbox.entries();
  };
  const reminded = () => [...ev.wait.seen.values()].filter(item => item.question.includes('is waiting')).length;
  const end = Date.now() + 120000;
  while (Date.now() < end && reminded() < 3) {
    await ev.wait.look();
    await ev.sleep(1500);
  }
  return { tag, reminded: reminded(), items: [...ev.wait.seen.values()], after: Math.round((Date.now() - since) / 1000) };
})()
