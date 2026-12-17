import { Setting } from 'obsidian';

import { t } from '../../../i18n/i18n';
import { formatContextLimit, parseContextLimit } from '../../../utils/env';

interface AutoCompactHost {
  settings: { autoCompactTokens?: Record<string, number> };
  saveSettings(): Promise<void>;
}

/**
 * One provider's "compact by itself at this size" row. The provider's CLI does the
 * compacting; Grimoire only tells it where, so an empty box leaves the CLI's own default.
 */
export function renderAutoCompactSetting(
  container: HTMLElement,
  plugin: AutoCompactHost,
  providerId: string,
): Setting {
  const setting = new Setting(container)
    .setName(t('settings.autoCompact.name'))
    .setDesc(t('settings.autoCompact.desc'));
  setting.addText((input) => {
    const chosen = plugin.settings.autoCompactTokens?.[providerId];
    input
      .setPlaceholder(t('settings.autoCompact.placeholder'))
      .setValue(chosen ? formatContextLimit(chosen) : '');
    input.inputEl.ariaLabel = t('settings.autoCompact.name');
    input.onChange(async (value) => {
      const text = value.trim();
      const limits = { ...plugin.settings.autoCompactTokens };
      if (!text) {
        delete limits[providerId];
      } else {
        const parsed = parseContextLimit(text);
        if (parsed === null) {
          input.inputEl.toggleClass('grimoire-input-error', true);
          input.inputEl.title = t('settings.autoCompact.invalid');
          return;
        }
        limits[providerId] = parsed;
      }
      input.inputEl.toggleClass('grimoire-input-error', false);
      input.inputEl.title = '';
      plugin.settings.autoCompactTokens = limits;
      await plugin.saveSettings();
    });
  });
  return setting;
}
