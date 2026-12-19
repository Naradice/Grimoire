import { type App, Notice, Setting, type ToggleComponent } from 'obsidian';

import type { CoreA2aSettings, CoreHttpClient } from '@/core/next/CoreHttpClient';
import { t } from '@/i18n/i18n';
import { confirm } from '@/shared/modals/ConfirmModal';

export type ManagedTaskClient = Pick<CoreHttpClient, 'getA2aSettings' | 'setA2aSettings'>;

/**
 * Turning managed tasks on and off, and whether they may run without approvals. Both are Core's
 * settings, not the plugin's: what is shown is what Core answers, and each change asks Core.
 */
export function renderManagedTaskSettings(
  app: App,
  container: HTMLElement,
  connect: () => Promise<ManagedTaskClient>,
): void {
  new Setting(container).setName(t('settings.managedTasks.heading')).setHeading();
  const toggles = new Map<'enabled' | 'allowFullAccess', ToggleComponent>();
  let current: CoreA2aSettings | null = null;
  let showing = false;

  const show = () => {
    showing = true;
    for (const [key, toggle] of toggles) {
      toggle.setDisabled(!current);
      toggle.setValue(current?.[key] === true);
    }
    showing = false;
  };

  const change = async (key: 'enabled' | 'allowFullAccess', value: boolean) => {
    // Setting a toggle to what Core said reports a change too.
    if (showing || !current || current[key] === value) return;
    const name = key === 'enabled' ? 'enabled' : 'fullAccess';
    if (value && !await confirm(app, t(`settings.managedTasks.${name}.confirm`), t('settings.managedTasks.turnOn'))) {
      show();
      return;
    }
    try {
      const client = await connect();
      await client.setA2aSettings({ ...await client.getA2aSettings(), [key]: value });
      current = await client.getA2aSettings();
    } catch (error) {
      new Notice(t('settings.managedTasks.failed', { error: error instanceof Error ? error.message : String(error) }));
    }
    show();
  };

  const row = (key: 'enabled' | 'allowFullAccess', name: 'enabled' | 'fullAccess') => {
    new Setting(container)
      .setName(t(`settings.managedTasks.${name}.name`))
      .setDesc(t(`settings.managedTasks.${name}.desc`))
      .addToggle(toggle => {
        toggles.set(key, toggle);
        toggle.setValue(false).setDisabled(true).onChange(value => { void change(key, value); });
      });
  };
  row('enabled', 'enabled');
  row('allowFullAccess', 'fullAccess');

  void (async () => {
    try {
      current = await (await connect()).getA2aSettings();
    } catch {
      new Setting(container).setDesc(t('settings.managedTasks.unavailable'));
    }
    show();
  })();
}
