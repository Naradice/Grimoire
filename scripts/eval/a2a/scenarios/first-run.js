(async () => {
  await app.plugins.setEnable(true);
  await app.plugins.enablePluginAndSave('grimoire');
  const plugin = app.plugins.plugins.grimoire;
  for (const [id, config] of Object.entries(plugin.settings.providerConfigs)) config.enabled = id === 'claude';
  plugin.settings.providerConfigs.claude.cliPath = '';
  plugin.settings.inboxBackend = 'wordstation';
  plugin.settings.wordstationUrl = 'http://127.0.0.1:3843';
  await plugin.saveSettings();
  await app.plugins.disablePlugin('grimoire');
  await app.plugins.enablePlugin('grimoire');
  await app.commands.executeCommandById('grimoire:open-view');
  await new Promise(r => setTimeout(r, 3000));
  app.commands.executeCommandById('grimoire:core-managed-tasks-on');
  await new Promise(r => setTimeout(r, 800));
  [...activeDocument.querySelectorAll('.modal button')].filter(b => b.textContent === 'Turn on').slice(-1).forEach(b => b.click());
  await new Promise(r => setTimeout(r, 1500));
  const loaded = app.plugins.plugins.grimoire;
  return { managed: await loaded.coreThreadMode('claude', 'claude'), views: loaded.getAllViews().length };
})()
