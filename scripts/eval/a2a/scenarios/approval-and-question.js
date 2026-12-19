// A started child needs an approval while its chat is in the background (or, with window.closeChild, closed),
// then asks the person a question and finishes in the turn that carries the answer. The requester should be
// woken once, by the completion, and the notice should lead to the permission card.
(async () => {
  const m = ev.manager();
  const work = window.closeChild ? 'colourlate' : 'colour';
  const name = 'Hue' + Date.now().toString(36).slice(-4);
  const notices = new Set();
  const parent = await m.createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  const started = Date.now();
  void parent.controllers.inputController.sendMessage({ content: `[[spawn ${name}|${work}]] go` });
  const childOf = () => m.getAllTabs().find(t => t.role?.parent?.conversationId === parent.state.currentConversationId);
  const seen = {};
  if (window.closeChild) {
    while (!childOf() && Date.now() - started < 20000) await ev.sleep(300);
    await ev.sleep(2000);
    seen.closed = childOf()?.conversationId;
    await m.closeTab(childOf().id, true);
  }
  let notice;
  while (!notice && Date.now() - started < 60000) {
    await ev.sleep(500);
    notice = [...activeDocument.querySelectorAll('.notice')].find(n => n.innerText.includes(name));
  }
  seen.notice = notice?.innerText;
  seen.noticeAfter = Math.round((Date.now() - started) / 1000);
  seen.parentInFrontWhenNoticed = m.getActiveTab()?.id === parent.id;
  (notice?.querySelector('.notice-message') ?? notice)?.click();
  await ev.sleep(2500);
  const card = [...activeDocument.querySelectorAll('.grimoire-permission-request')].find(c => c.offsetParent !== null);
  seen.cardVisibleAfterClick = !!card;
  seen.childInFrontAfterClick = m.getActiveTab()?.id === childOf()?.id;
  [...(card?.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]') ?? [])]
    .find(b => /allow once/i.test(b.innerText))?.click();
  await m.switchToTab(parent.id);
  const inbox = ev.plugin().inbox;
  let entry;
  while (!entry && Date.now() - started < 90000) {
    await ev.sleep(2000);
    await inbox.resync();
    entry = inbox.entries().find(e => e.item.status === 'open' && e.item.question.startsWith('Which colour'));
  }
  await ev.sleep(8000);
  seen.parentTurnsBeforeAnswer = parent.state.messages.filter(x => x.role === 'user').length - 1;
  if (entry) await inbox.answer(entry.item.id, { optionId: entry.item.options[1].id });
  await ev.sleep(30000);
  seen.parent = parent.state.messages.filter(x => x.role === 'user').map(x => x.content.slice(0, 110).replace(/\n/g, ' '));
  seen.lingering = [...activeDocument.querySelectorAll('.notice')].map(n => n.innerText);
  return seen;
})()
