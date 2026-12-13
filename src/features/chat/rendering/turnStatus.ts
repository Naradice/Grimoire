import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import type { ProviderId } from '../../../core/types/provider';
import { t } from '../../../i18n/i18n';
import { createProviderIconSvg } from '../../../shared/icons';

export interface TurnStatus {
  readonly el: HTMLElement;
  setElapsed(sinceMs: number): void;
}

/** The line in the chat column that says a provider is still on a turn. */
export function createTurnStatus(parent: HTMLElement, providerId: ProviderId): TurnStatus {
  const el = parent.createDiv({ cls: 'grimoire-silent-turn-status' });
  el.setAttribute('aria-live', 'polite');
  el.setAttribute('role', 'status');
  const icon = providerCatalog().declarations(providerId).chatUI.icon();
  if (icon) {
    el.appendChild(createProviderIconSvg(icon, {
      className: 'grimoire-silent-turn-status-icon',
      dataProvider: providerId,
      height: 14,
      ownerDocument: el.ownerDocument,
      width: 14,
    }));
  }
  el.createSpan({
    text: `${providerCatalog().displayName(providerId)} · ${t('chat.ui.progress.stillWorking')}`,
  });
  const elapsedEl = el.createSpan({ cls: 'grimoire-silent-turn-status-elapsed' });
  return {
    el,
    setElapsed: sinceMs => {
      const seconds = Math.max(0, Math.floor((Date.now() - sinceMs) / 1000));
      elapsedEl.setText(` · ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`);
    },
  };
}
