import { type App, Notice, Setting } from 'obsidian';

import type { CoreA2aSettings, CoreHttpClient } from '@/core/next/CoreHttpClient';
import { t } from '@/i18n/i18n';
import { confirm } from '@/shared/modals/ConfirmModal';

export type DelegationClient = Pick<CoreHttpClient, 'getA2aSettings' | 'setA2aSettings'>;

export interface DelegationSettingsHost {
  /** Whether a chat without approvals may start and message threads. */
  threadsAllowed(): boolean;
  allowThreads(value: boolean): Promise<void>;
  /** Absent where this vault has no Core: there are only threads then. */
  readonly connectCore?: () => Promise<DelegationClient>;
}

/**
 * How work an agent hands on is run — as threads, or as tasks Grimoire Core manages — and, for
 * whichever is chosen, whether a chat without approvals may hand work on. The choice and the
 * managed tasks' answer are Core's; the threads' answer is the plugin's.
 */
export function renderDelegationSettings(app: App, container: HTMLElement, host: DelegationSettingsHost): void {
  new Setting(container).setName(t('settings.delegation.heading')).setHeading();
  const body = container.createDiv();
  let core: CoreA2aSettings | null = null;
  let unavailable = false;

  const change = async (next: Partial<CoreA2aSettings>) => {
    try {
      const client = await host.connectCore!();
      await client.setA2aSettings({ ...await client.getA2aSettings(), ...next });
      core = await client.getA2aSettings();
    } catch (error) {
      new Notice(t('settings.delegation.failed', { error: error instanceof Error ? error.message : String(error) }));
    }
    show();
  };

  /** Turning something on that runs unwatched is asked about; turning it off is not. */
  const confirmed = async (question: string, apply: () => Promise<void>) => {
    if (await confirm(app, question, t('settings.delegation.confirm'))) await apply();
    else show();
  };

  const show = () => {
    body.empty();
    const managed = core?.enabled === true;
    if (host.connectCore) {
      new Setting(body)
        .setName(t('settings.delegation.mode.name'))
        .setDesc(t('settings.delegation.mode.desc'))
        .addDropdown(dropdown => {
          dropdown
            .addOption('threads', t('settings.delegation.mode.threads'))
            .addOption('managed', t('settings.delegation.mode.managed'))
            .setValue(managed ? 'managed' : 'threads')
            .setDisabled(!core)
            .onChange(value => {
              if (value === 'managed') {
                void confirmed(t('settings.delegation.mode.confirm'), () => change({ enabled: true }));
              } else {
                void change({ enabled: false });
              }
            });
        });
      if (unavailable) new Setting(body).setDesc(t('settings.delegation.unavailable'));
    }

    new Setting(body)
      .setName(t('settings.delegation.withoutApprovals.name'))
      .setDesc(t(managed
        ? 'settings.delegation.withoutApprovals.managedDesc'
        : 'settings.delegation.withoutApprovals.threadsDesc'))
      .addToggle(toggle => {
        toggle
          .setValue(managed ? core!.allowFullAccess : host.threadsAllowed())
          .onChange(value => {
            const apply = async () => {
              if (managed) return change({ allowFullAccess: value });
              await host.allowThreads(value);
              show();
            };
            if (value) void confirmed(t('settings.delegation.withoutApprovals.confirm'), apply);
            else void apply();
          });
      });
  };

  show();
  if (!host.connectCore) return;
  void (async () => {
    try {
      core = await (await host.connectCore!()).getA2aSettings();
    } catch {
      unavailable = true;
    }
    show();
  })();
}
