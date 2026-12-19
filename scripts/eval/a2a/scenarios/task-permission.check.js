(async () => {
  const inbox = ev.plugin().inbox;
  await inbox.resync();
  await ev.sleep(2000);
  const entry = inbox.entries().find(e => e.item.id === window.permission.item);
  return {
    delivery: entry?.delivery ?? entry?.item.delivery,
    access: (await ev.plugin().readCoreWordstation())?.status?.access,
    notices: [...activeDocument.querySelectorAll('.notice')].map(n => n.innerText),
  };
})()
