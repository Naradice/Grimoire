// After human-wait (and a Core restart): answers one question before it expires, cancels one task, and lets the
// third expire. Then lists what the server showed and what the manager was told.
(async () => {
  const fs = require('node:fs');
  const path = require('node:path');
  const { tag, since, home, seen, look, times } = ev.wait;
  const inbox = ev.plugin().inbox;
  const question = async role => (await look()).find(e => e.item.status === 'open' && e.item.question.includes(`${tag} ${role}:`));
  const answer = await question('Answer');
  const cancel = await question('Cancel');
  if (!answer || !cancel) return { error: 'questions not open', items: [...seen.values()] };
  const answered = await inbox.answer(answer.item.id, { optionId: answer.item.options[0].id });
  const turns = () => fs.readFileSync(path.join(home, 'turns.ndjson'), 'utf8').split('\n').filter(Boolean)
    .map(line => JSON.parse(line)).filter(entry => entry.at >= since);
  // A spawned task is named by what the manager was answered when it started the thread.
  const started = turns().filter(t => t.event === 'tool' && t.name === 'start_thread').map(t => t.content);
  const listed = (await ev.core('GET', '/a2a/tasks')).body.tasks;
  const taskOf = role => {
    const conversation = started.filter(text => text.includes(`"${tag}-${role}"`)).at(-1)?.match(/as thread (conv-[\w-]+)/)?.[1];
    return listed.find(task => task.metadata['grimoire.servingThread']?.endsWith(conversation))?.id;
  };
  const cancelled = await ev.core('POST', `/a2a/tasks/${taskOf('Cancel')}/cancel`);
  const again = await ev.core('POST', `/a2a/tasks/${taskOf('Cancel')}/cancel`);
  const end = since + times.failAfterMs + 45000;
  while (Date.now() < end) {
    await look();
    await ev.sleep(2000);
  }
  const states = {};
  for (const role of ['Expire', 'Answer', 'Cancel']) {
    const task = (await ev.core('GET', `/a2a/tasks/${taskOf(role)}`)).body;
    const found = task.task ?? task;
    states[role] = [found.status?.state, found.metadata?.['grimoire.failureReason'] ?? null];
  }
  const own = ev.wait.parent();
  const wakes = turns().filter(t => t.event === 'turn' && t.threadId === own && t.prompt.includes('[Grimoire task'));
  fs.unlinkSync(path.join(home, 'play.json'));
  const items = [...seen.values()];
  const count = text => items.filter(item => item.question.includes(text)).length;
  return {
    answered: answered.ok ? 'ok' : answered, tasks: ['Expire', 'Answer', 'Cancel'].map(taskOf), states, cancelStatus: [cancelled.status, again.status], items,
    stillOpen: (await look()).filter(e => e.item.status === 'open' && seen.has(e.item.id)).map(e => e.item.question),
    reminders: count('is waiting'),
    managerWakes: wakes.map(t => t.prompt.slice(0, 120)),
    answersDelivered: turns().filter(t => t.event === 'turn' && t.prompt.includes('[Grimoire inbox') && t.prompt.includes(tag)).length,
    refused: turns().filter(t => t.event === 'tool' && t.isError).map(t => `${t.name}: ${t.content.slice(0, 120)}`),
  };
})()
