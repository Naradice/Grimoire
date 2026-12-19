(async()=>{
  const m=ev.manager();
  const parent=await m.createTab(null, undefined, {activate:true, role:{notePath:'Roles/PM.md'}});
  window.parentTab=parent;
  void parent.controllers.inputController.sendMessage({content:'[[spawn Alpha|slow]] please'}).catch(e=>window.sendError=String(e));
  await ev.sleep(9000);
  return {err:window.sendError, tabs:ev.dump(), notices:[...activeDocument.querySelectorAll('.notice')].map(n=>n.innerText)};
})()
