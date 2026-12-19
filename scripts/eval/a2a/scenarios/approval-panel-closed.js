// The whole chat panel is closed while a started child waits for an approval: the notice must still lead to the card.
(async () => {
  const name = 'Pan' + Date.now().toString(36).slice(-4);
  const parent = await ev.manager().createTab(null, undefined, { activate: true, role: { notePath: 'Roles/PM.md' }, bypassTabLimit: true });
  void parent.controllers.inputController.sendMessage({ content: `[[spawn ${name}|colourlate]] go` });
  await ev.sleep(5000);
  for (const leaf of ev.plugin().getAllViews().map(v => v.leaf)) leaf.detach();
  let notice;
  const started = Date.now();
  while (!notice && Date.now() - started < 60000) {
    await ev.sleep(500);
    notice = [...activeDocument.querySelectorAll('.notice')].find(n => n.innerText.includes(name));
  }
  (notice?.querySelector('.notice-message') ?? notice)?.click();
  await ev.sleep(5000);
  const card = [...activeDocument.querySelectorAll('.grimoire-permission-request')].find(c => c.offsetParent !== null);
  const seen = { notice: notice?.innerText, views: ev.plugin().getAllViews().length, cardVisibleAfterClick: !!card };
  [...(card?.querySelectorAll('.grimoire-permission-actions button, .grimoire-permission-actions [role="button"]') ?? [])]
    .find(b => /deny/i.test(b.innerText))?.click();
  return seen;
})()
