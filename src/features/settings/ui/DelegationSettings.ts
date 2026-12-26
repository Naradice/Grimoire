import { type App, Notice, Setting } from 'obsidian';

import type {
  CoreA2aSettings,
  CoreHttpClient,
  CoreRemoteAgent,
  CoreRemoteAgentInput,
} from '@/core/next/CoreHttpClient';
import { t } from '@/i18n/i18n';
import { confirm } from '@/shared/modals/ConfirmModal';

export type DelegationClient = Pick<CoreHttpClient, 'getA2aSettings' | 'setA2aSettings'>
  & Partial<Pick<CoreHttpClient, 'getRemoteAgents' | 'registerRemoteAgent' | 'removeRemoteAgent'>>;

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
  // The boxes as last drawn, so a redraw can read which are open. Read then rather than on `toggle`,
  // which arrives later than a redraw may.
  const boxes = new Map<string, HTMLElement>();
  let core: CoreA2aSettings | null = null;
  let unavailable = false;
  // Null where Core has no external agents to show (an older Core).
  let agents: CoreRemoteAgent[] | null = null;

  const readAgents = async (client: DelegationClient) => {
    agents = await client.getRemoteAgents?.().catch(() => null) ?? null;
  };

  /** Changes the external agents and shows what Core holds afterwards. */
  const changeAgents = async (apply: (client: DelegationClient) => Promise<unknown>) => {
    try {
      const client = await host.connectCore!();
      await apply(client);
      await readAgents(client);
    } catch (error) {
      new Notice(t('settings.delegation.external.failed', { error: error instanceof Error ? error.message : String(error) }));
      return;
    }
    show();
  };

  /** One external agent's settings, or the form for another: a box of its own, folded until asked for. */
  const box = (key: string, title: string): HTMLElement => {
    const details = body.createEl('details', { cls: 'grimoire-sp-advanced-section grimoire-delegation-agent' });
    details.createEl('summary', { cls: 'grimoire-sp-advanced-summary grimoire-delegation-agent-name', text: title });
    if (boxes.get(key)?.getAttribute('open') != null) details.setAttribute('open', '');
    boxes.set(key, details);
    return details.createDiv();
  };

  const showAgents = (known: readonly CoreRemoteAgent[]) => {
    new Setting(body)
      .setName(t('settings.delegation.external.heading'))
      .setDesc(t('settings.delegation.external.desc'));
    for (const agent of known) {
      const rows = box(agent.agentId, `a2a:${agent.name}`);
      new Setting(rows).setName(t('settings.delegation.external.url')).setDesc(agent.cardUrl);
      new Setting(rows)
        .setDesc(agent.description ? `${agent.endpointUrl} — ${agent.description}` : agent.endpointUrl)
        .addButton(button => {
          button.setButtonText(t('settings.delegation.external.remove')).onClick(async () => {
            if (await confirm(app, t('settings.delegation.external.confirmRemove', { name: agent.name }), t('settings.delegation.confirm'))) {
              await changeAgents(client => client.removeRemoteAgent!(agent.agentId));
            }
          });
        });
    }

    // Kept across a refused attempt: the form is not redrawn then.
    let name = '';
    let cardUrl = '';
    let secret = '';
    let header = '';
    // The key no agent can have: ids are Core's.
    const form = box('', t('settings.delegation.external.add'));
    const field = (label: string, placeholder: string, keep: (value: string) => void, desc?: string) => {
      const row = new Setting(form).setName(label);
      if (desc) row.setDesc(desc);
      row.addText(text => text.setPlaceholder(placeholder).onChange(value => keep(value.trim())));
    };
    field(t('settings.delegation.external.name'), 'reviewer', value => { name = value; });
    field(t('settings.delegation.external.url'), 'https://agent.example.com', value => { cardUrl = value; });
    field(t('settings.delegation.external.secret'), 'file:C:\\secrets\\agent.token', value => { secret = value; },
      t('settings.delegation.external.secretDesc'));
    field(t('settings.delegation.external.header'), 'Authorization', value => { header = value; });
    new Setting(form).addButton(button => {
      button.setButtonText(t('settings.delegation.external.add')).onClick(async () => {
        if (!name || !cardUrl) return;
        if (!await confirm(app, t('settings.delegation.external.confirmAdd', { url: cardUrl }), t('settings.delegation.confirm'))) return;
        const auth: CoreRemoteAgentInput['auth'] = !secret
          ? undefined
          : header && header.toLowerCase() !== 'authorization'
            ? { type: 'header', header, secret }
            : { type: 'bearer', secret };
        await changeAgents(client => client.registerRemoteAgent!({ name, cardUrl, ...(auth ? { auth } : {}) }));
      });
    });
  };

  const change = async (next: Partial<CoreA2aSettings>) => {
    try {
      const client = await host.connectCore!();
      await client.setA2aSettings({ ...await client.getA2aSettings(), ...next });
      core = await client.getA2aSettings();
      await readAgents(client);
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

    if (managed && agents) showAgents(agents);
  };

  show();
  if (!host.connectCore) return;
  void (async () => {
    try {
      const client = await host.connectCore!();
      core = await client.getA2aSettings();
      await readAgents(client);
    } catch {
      unavailable = true;
    }
    show();
  })();
}
