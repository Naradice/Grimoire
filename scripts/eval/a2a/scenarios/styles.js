// Five ways of working, set up by role notes and played with the task tools alone. In each the manager is woken
// exactly once, after its own first turn.
(async () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const vault = app.vault.adapter.getBasePath();
  const home = path.dirname(vault);
  const m = ev.manager();
  const note = (front, words) => (front ? `---\n${front}\n---\n` : '') + `${words}\n`;
  const spawns = (dir, ...roles) => `spawn:\n${roles.map(role => `  - role: ${dir}/${role}.md\n    max: 2`).join('\n')}`;
  const done = (text, task = '{task}') => [
    ['report_task', { taskId: task, state: 'TASK_STATE_WORKING', text: 'halfway' }],
    ['report_task', { taskId: task, state: 'TASK_STATE_COMPLETED', text }],
  ];
  const give = (to, text) => ['delegate_task', { assigneeAgent: `{${to}}`, text }];
  const group = (groupId, ...tasks) => ['delegate_tasks', {
    groupId, tasks: tasks.map(([to, text]) => ({ assigneeAgent: `{${to}}`, text })),
  }];

  const styles = {
    hierarchical: {
      roles: dir => ({ PM: note(spawns(dir, 'Developer', 'QA'), 'You manage.'), Developer: note('', 'You build.'), QA: note('', 'You test.') }),
      rules: [
        { has: ['[[start]]'], calls: [group('feature', ['Developer', '[[build]]'], ['QA', '[[review]]'])] },
        { has: ['[[build]]'], lacks: ['You asked:', 'Also task'], calls: done('BUILT') },
        { has: ['[[review]]'], lacks: ['You asked:'], calls: done('REVIEWED') },
      ],
      tasks: 2,
    },
    waterfall: {
      roles: dir => ({
        PM: note(spawns(dir, 'Developer'), 'You manage.'),
        Developer: note(`handoff_to: ${dir}/QA.md\nhandoff_brief: Test it.`, 'You build.'),
        QA: note('', 'You test.'),
      }),
      rules: [
        { has: ['[[start]]'], calls: [give('Developer', '[[build]]')] },
        { has: ['Test it.'], lacks: ['You asked:'], calls: done('TESTED') },
        { has: ['[[build]]'], lacks: ['You asked:', 'Test it.'], calls: done('BUILT') },
      ],
      tasks: 2,
    },
    agile: {
      roles: dir => ({
        PM: note(`${spawns(dir, 'Developer', 'QA')}\nwake_debounce_ms: 8000`, 'You manage.'),
        Developer: note('', 'You build.'), QA: note('', 'You test.'),
      }),
      rules: [
        { has: ['[[start]]'], calls: [give('Developer', '[[one]]'), give('QA', '[[two]]')] },
        { has: ['[[one]]'], lacks: ['You asked:'], calls: done('ONE') },
        { has: ['[[two]]'], lacks: ['You asked:'], calls: done('TWO') },
      ],
      tasks: 2,
    },
    peer: {
      roles: dir => ({ PM: note(spawns(dir, 'Developer'), 'You manage.'), Developer: note(spawns(dir, 'QA'), 'You build.'), QA: note('', 'You test.') }),
      rules: [
        { has: ['[[start]]'], calls: [give('Developer', '[[ship]]')] },
        { has: ['[[ship]]'], lacks: ['You asked:'], calls: [give('QA', '[[check]]')] },
        { has: ['[[check]]'], lacks: ['You asked:', 'build 7'], calls: [['report_task', { taskId: '{task}', state: 'TASK_STATE_INPUT_REQUIRED', text: 'which build?' }]] },
        { has: ['You asked: [[check]]', 'requester_input'], calls: [['message_task', { taskId: '{task}', intent: 'answer', text: 'build 7' }]] },
        { has: ['[[check]]', 'build 7'], lacks: ['You asked:'], calls: done('APPROVED') },
        { has: ['You asked: [[check]]', 'completion_notice'], calls: done('SHIPPED', '{own}') },
      ],
      tasks: 2,
    },
    mixed: {
      roles: dir => ({
        PM: note(spawns(dir, 'Developer', 'Designer'), 'You manage.'),
        Developer: note(`handoff_to: ${dir}/QA.md\nhandoff_brief: Test it.`, 'You build.'),
        Designer: note('', 'You draw.'), QA: note('', 'You test.'),
      }),
      rules: [
        { has: ['[[start]]'], calls: [group('release', ['Developer', '[[build]]'], ['Designer', '[[draw]]'])] },
        { has: ['Test it.'], lacks: ['You asked:'], calls: done('TESTED') },
        { has: ['[[build]]'], lacks: ['You asked:', 'Test it.'], calls: done('BUILT') },
        { has: ['[[draw]]'], lacks: ['You asked:'], calls: done('DRAWN') },
      ],
      tasks: 3,
    },
    // The developer's role hands on to itself, which would repeat a stage: no next stage can be made.
    broken: {
      roles: dir => ({
        PM: note(spawns(dir, 'Developer', 'Designer'), 'You manage.'),
        Developer: note(`handoff_to: ${dir}/Developer.md`, 'You build.'),
        Designer: note('', 'You draw.'),
      }),
      rules: [
        { has: ['[[start]]'], calls: [group('release', ['Developer', '[[build]]'], ['Designer', '[[draw]]'])] },
        { has: ['[[build]]'], lacks: ['You asked:'], calls: done('BUILT') },
        { has: ['[[draw]]'], lacks: ['You asked:'], calls: done('DRAWN') },
      ],
      tasks: 2,
    },
  };

  const turns = () => fs.readFileSync(path.join(home, 'turns.ndjson'), 'utf8').split('\n').filter(Boolean)
    .map(line => JSON.parse(line)).filter(entry => entry.event === 'turn' || entry.event === 'tool');
  const out = {};
  const only = window.evalStyles ?? Object.keys(styles);
  for (const name of only) {
    const style = styles[name];
    const dir = `Styles/${name}-${Date.now().toString(36)}`;
    await app.vault.createFolder('Styles').catch(() => undefined);
    await app.vault.createFolder(dir);
    for (const [role, text] of Object.entries(style.roles(dir))) await app.vault.create(`${dir}/${role}.md`, text);
    for (const file of fs.readdirSync(home)) if (file.startsWith('known-')) fs.unlinkSync(path.join(home, file));
    fs.writeFileSync(path.join(home, 'play.json'), JSON.stringify(style.rules));
    await ev.sleep(1000);
    const since = Date.now();
    for (const tab of [...m.getAllTabs()].slice(1)) await m.closeTab(tab.id, true);
    const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: `${dir}/PM.md` }, bypassTabLimit: true });
    void parent.controllers.inputController.sendMessage({ content: '[[start]] go' });
    const own = () => `chat-conversation-${parent.state.currentConversationId}`;
    const wakes = () => turns().filter(t => t.at >= since && t.event === 'turn' && t.threadId === own() && t.prompt.includes('[Grimoire task'));
    const end = Date.now() + 90000;
    while (Date.now() < end && wakes().length === 0) await ev.sleep(1000);
    // Long enough for a second wake to show, were one coming.
    await ev.sleep(15000);
    const made = turns().filter(t => t.at >= since);
    out[name] = {
      managerWakes: wakes().length,
      ...(name === 'broken' ? { told: wakes().map(t => t.prompt.replace(/\s+/g, ' ')) } : {}),
      wakeSays: wakes()[0]?.prompt.match(/(BUILT|REVIEWED|TESTED|ONE|TWO|SHIPPED|DRAWN)/g),
      refused: made.filter(t => t.event === 'tool' && t.isError).map(t => `${t.name}: ${t.content.slice(0, 160)}`),
      calls: made.filter(t => t.event === 'tool').map(t => t.name).join(' '),
      since: new Date(since).toISOString(),
    };
  }
  fs.unlinkSync(path.join(home, 'play.json'));
  return out;
})()
