import { type App, type ButtonComponent, Modal, Setting } from 'obsidian';

import type { CoreProcess, CoreStatus } from '@/app/core-process/CoreProcess';
import { t } from '@/i18n/i18n';
import { confirm } from '@/shared/modals/ConfirmModal';

/** Status and control of this vault's Grimoire Core. */
export function renderCoreSettings(app: App, container: HTMLElement, core: CoreProcess): void {
  new Setting(container).setName(t('settings.core.heading')).setHeading();
  const row = new Setting(container).setName(t('settings.core.status'));
  const buttons: Partial<Record<'start' | 'stop' | 'restart' | 'refresh', ButtonComponent>> = {};
  let busy = false;

  const show = (status: CoreStatus) => {
    const details = [
      t(`settings.core.state.${status.state}`),
      status.version ? `v${status.version}` : '',
      ...(status.problems ?? []).map(problem => t(`settings.core.problem.${problem}`)),
      status.workDir ?? '',
      status.error ?? '',
    ].filter(Boolean).join(' · ');
    row.setDesc(status.state === 'unconfigured' ? t('settings.core.setupHint') : details);
    const up = status.state === 'running' || status.state === 'incompatible';
    buttons.start?.setDisabled(busy || status.state !== 'stopped');
    buttons.stop?.setDisabled(busy || !up);
    buttons.restart?.setDisabled(busy || !up || !core.configured());
    buttons.refresh?.setDisabled(busy);
  };

  const run = async (action: () => Promise<CoreStatus>, during?: CoreStatus) => {
    busy = true;
    show(during ?? { state: 'starting' });
    let result: CoreStatus;
    try {
      result = await action();
    } catch (error) {
      result = { ...await core.status(), error: error instanceof Error ? error.message : String(error) };
    }
    busy = false;
    show(result);
  };

  /** Stopping ends running agents, so it is always asked about. */
  const confirmed = (action: () => Promise<CoreStatus>, label: string) => async () => {
    if (await confirm(app, t('settings.core.confirmStop'), label)) await run(action);
  };

  const button = (name: keyof typeof buttons, onClick: () => unknown) => {
    row.addButton(component => {
      buttons[name] = component;
      component.setButtonText(t(`settings.core.${name}`)).onClick(() => { void onClick(); });
    });
  };
  button('start', () => run(() => core.start()));
  button('stop', confirmed(() => core.stop(), t('settings.core.stop')));
  button('restart', confirmed(() => core.restart(), t('settings.core.restart')));
  button('refresh', () => run(() => core.status()));

  new Setting(container).setName(t('settings.core.log')).addButton(component => {
    component.setButtonText(t('settings.core.showLog')).onClick(() => new CoreLogModal(app, core).open());
  });

  void run(() => core.status());
}

class CoreLogModal extends Modal {
  constructor(app: App, private readonly core: CoreProcess) {
    super(app);
  }

  onOpen(): void {
    this.setTitle(t('settings.core.log'));
    const log = this.contentEl.createEl('pre', {
      cls: 'grimoire-core-log',
      text: this.core.readLog() || t('settings.core.logEmpty'),
    });
    log.scrollTop = log.scrollHeight;
  }

  onClose(): void {
    this.contentEl.empty();
  }
}
