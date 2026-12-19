import type { ViewStateResult, WorkspaceLeaf } from 'obsidian';
import { DropdownComponent, ItemView, Setting } from 'obsidian';

import type { CoreClientSessionState } from '@/core/next';
import { CoreClientSession } from '@/core/next';
import type { CorePermissionMode } from '@/core/next/CoreHttpClient';

type Choice = { id: string; name: string };

const terminalStatuses = new Set(['completed', 'cancelled', 'failed']);

function choices(dropdown: DropdownComponent, placeholder: string, entries: Choice[], selected = '') {
  dropdown.selectEl.empty();
  dropdown.addOption('', placeholder);
  for (const entry of entries) dropdown.addOption(entry.id, entry.name);
  dropdown.setValue(entries.some(entry => entry.id === selected) ? selected : '');
}

export const CORE_WORKSPACE_VIEW = 'grimoire-core-workspace';

export class CoreWorkspaceView extends ItemView {
  private session?: CoreClientSession;
  private unsubscribe?: () => void;
  private mounted = false;
  private savedSelection = { threadId: '', runId: '' };

  constructor(leaf: WorkspaceLeaf, private readonly configPath: string) {
    super(leaf);
  }

  getViewType(): string { return CORE_WORKSPACE_VIEW; }
  getDisplayText(): string { return 'Grimoire core workspace'; }
  getState(): Record<string, unknown> { return this.savedSelection; }

  async setState(state: unknown, result: ViewStateResult): Promise<void> {
    if (state && typeof state === 'object') {
      this.savedSelection = {
        threadId: 'threadId' in state && typeof state.threadId === 'string' ? state.threadId : '',
        runId: 'runId' in state && typeof state.runId === 'string' ? state.runId : '',
      };
    }
    await super.setState(state, result);
  }

  async onOpen(): Promise<void> {
    this.mounted = true;
    const status = this.contentEl.createEl('p', { text: 'Connecting to core…' });
    status.setAttribute('role', 'status');
    void this.openWorkspace(status);
  }

  async onClose(): Promise<void> {
    this.mounted = false;
    this.unsubscribe?.();
    this.session?.disconnect();
    this.session = undefined;
    this.contentEl.empty();
  }

  private async openWorkspace(status: HTMLElement): Promise<void> {
    let session: CoreClientSession | undefined;
    try {
      const config: unknown = JSON.parse(await this.app.vault.adapter.read(this.configPath));
      if (!this.mounted) return;
      if (!config || typeof config !== 'object' || !('baseUrl' in config) || !('token' in config)
        || typeof config.baseUrl !== 'string' || typeof config.token !== 'string') {
        throw new Error('Invalid Core connection file.');
      }
      session = new CoreClientSession({ baseUrl: config.baseUrl, token: config.token, autoReconnect: true });
      this.session = session;
      await session.connect();
      if (this.session !== session) {
        session.disconnect();
        return;
      }
      await this.renderWorkspace(session, status);
    } catch (error) {
      session?.disconnect();
      status.setText(session && error instanceof Error
        ? session.http.sanitizeMessage(error.message)
        : 'Core connection unavailable. Check core-connection.json in the Grimoire plugin directory.');
    }
  }

  private async renderWorkspace(session: CoreClientSession, status: HTMLElement): Promise<void> {
    const providers = (await session.listProviders()).filter(provider => provider.verified);
    if (this.session !== session) return;

    const content = this.contentEl;
    let pending = false;
    let message = '';
    const controls: Array<(state: CoreClientSessionState) => void> = [];
    const refresh = (state = session.getState()) => {
      status.setText([state.lastError ?? state.connectionState, message].filter(Boolean).join(' · '));
      for (const update of controls) update(state);
    };
    const action = async (callback: () => Promise<void>) => {
      if (pending || session.getState().connectionState !== 'connected') return;
      pending = true;
      message = '';
      refresh();
      try {
        await callback();
      } catch (error) {
        message = error instanceof Error ? session.http.sanitizeMessage(error.message) : 'Core request failed.';
      } finally {
        pending = false;
        if (this.session === session) refresh();
      }
    };
    const text = (name: string) => {
      const setting = new Setting(content).setName(name);
      const input = setting.controlEl.createEl('input', { type: 'text', attr: { 'aria-label': name } });
      return input;
    };
    const dropdown = (name: string) => {
      const component = new DropdownComponent(new Setting(content).setName(name).controlEl);
      component.selectEl.setAttribute('aria-label', name);
      return component;
    };
    const button = (label: string, callback: () => Promise<void>, enabled = () => true) => {
      new Setting(content).addButton(component => {
        component.setButtonText(label).onClick(() => { void action(callback); });
        controls.push(state => component.setDisabled(pending || state.connectionState !== 'connected' || !enabled()));
      });
    };

    const thread = dropdown('Thread');
    const run = dropdown('Run');
    controls.push(() => {
      thread.setDisabled(pending);
      run.setDisabled(pending);
    });
    const provider = dropdown('Provider');
    choices(provider, 'Use resolved profile', providers.map(item => ({ id: item.id, name: item.id })));
    const preferred = providers.find(item => item.id === 'acp-agy');
    if (preferred) provider.setValue(preferred.id);
    const permission = dropdown('Permission');
    permission.addOption('read_only', 'Read only');
    permission.addOption('approval_required', 'Ask before changes');
    permission.addOption('workspace_write', 'Allow workspace edits');
    permission.setValue('approval_required');
    const profile = dropdown('Profile');
    const role = dropdown('Role');
    const project = dropdown('Project');
    const agent = dropdown('Agent');
    const prompt = content.createEl('textarea', { attr: { 'aria-label': 'Prompt', placeholder: 'Prompt' } });
    const output = content.createEl('pre', { attr: { 'aria-label': 'Run output', tabindex: '0' } });
    const runDetail = content.createEl('p');
    const restored = session.getState();
    const savedThread = restored.threads[this.savedSelection.threadId];
    const restoredRuns = Object.values(restored.runs).filter(item => !savedThread || item.threadId === savedThread.id);
    const restoredRun = restoredRuns.find(item => item.id === this.savedSelection.runId)
      ?? restoredRuns.find(item => !terminalStatuses.has(item.status)) ?? restoredRuns.at(-1);
    let selectedThread = savedThread?.id ?? restoredRun?.threadId ?? '';
    let selectedRun = restoredRun?.id ?? '';
    const saveSelection = () => {
      this.savedSelection = { threadId: selectedThread, runId: selectedRun };
      this.app.workspace.requestSaveLayout();
    };
    const notifications = content.createEl('ul', { attr: { 'aria-label': 'Thread notifications' } });
    let notificationKey = '';
    controls.push(state => {
      const entries = Object.values(state.deliveries).filter(item => item.threadId === selectedThread
        && item.status === 'delivered' && item.kind === 'child_completed');
      const key = JSON.stringify(entries.map(item => item.id));
      if (key !== notificationKey) {
        notificationKey = key;
        notifications.empty();
        for (const entry of entries) notifications.createEl('li', { text: `Child thread completed · ${entry.subjectId}` });
      }
    });
    const configuration = content.createEl('pre', { attr: { 'aria-label': 'Run configuration', tabindex: '0' } });
    let threadChoices = '';
    let runChoices = '';
    const refreshRuns = (state: CoreClientSessionState) => {
      const threads = Object.values(state.threads).map(item => ({
        id: item.id,
        name: item.parentThreadId ? `${item.id} (child of ${item.parentThreadId})` : item.id,
      }));
      const threadKey = JSON.stringify(threads);
      if (threadChoices !== threadKey || selectedThread !== thread.getValue()) {
        choices(thread, 'Select thread', threads, selectedThread);
        threadChoices = threadKey;
      }
      const runs = Object.values(state.runs).filter(item => item.threadId === selectedThread).map(item => ({
        id: item.id, name: `${item.providerId ?? 'Core'} · ${item.status} · ${item.id}`,
      }));
      const runKey = JSON.stringify(runs);
      if (runChoices !== runKey || selectedRun !== run.getValue()) {
        choices(run, 'Select run', runs, selectedRun);
        runChoices = runKey;
      }
      const current = state.runs[selectedRun];
      const outputText = state.outputByRunId[selectedRun] ?? '';
      if (output.textContent !== outputText) output.setText(outputText);
      runDetail.setText(current?.errorMessage ?? (current?.sessionId ? `Session ${current.sessionId}` : ''));
    };
    controls.push(refreshRuns);
    thread.onChange(value => { selectThread(value); refresh(); });
    run.onChange(value => { selectedRun = value; saveSelection(); configuration.empty(); refresh(); });

    const selectThread = (id: string) => {
      selectedThread = id;
      selectedRun = '';
      configuration.empty();
      saveSelection();
    };
    const selection = () => ({
      profileId: profile.getValue() || undefined,
      roleId: role.getValue() || undefined,
      projectId: project.getValue() || undefined,
      agentId: agent.getValue() || undefined,
    });
    button('New thread', async () => selectThread((await session.createThread(selection())).id));
    button('New child thread', async () => {
      const parent = session.getState().threads[selectedThread];
      const child = await session.createThread({ parentThreadId: parent.id, projectId: parent.projectId });
      selectThread(child.id);
    }, () => !!selectedThread);
    const currentRun = () => session.getState().runs[selectedRun];
    const send = async (resume: boolean) => {
      const previous = resume ? currentRun() : undefined;
      const input = { threadId: selectedThread, providerId: provider.getValue() || undefined, ...selection() };
      const value = prompt.value.trim();
      if (!value) throw new Error('Enter a prompt.');
      if (resume && !previous?.sessionId) throw new Error('Select a run with a resumable session.');
      const snapshot = previous ? await session.getRunSnapshot(previous.id) : undefined;
      const result = await session.startRun({
        ...input,
        ...(snapshot && {
          providerId: snapshot.providerId,
          profileId: snapshot.profileId ?? undefined,
          roleId: snapshot.roleId ?? undefined,
          projectId: snapshot.projectId ?? undefined,
          agentId: snapshot.agentId ?? undefined,
        }),
        resumeSessionId: previous?.sessionId,
        permissionMode: permission.getValue() as CorePermissionMode,
        prompt: value,
      });
      selectedRun = result.run.id;
      saveSelection();
      if (prompt.value.trim() === value) prompt.value = '';
    };
    button('Run', () => send(false), () => !!selectedThread);
    button('Resume session', () => send(true), () => {
      const previous = currentRun();
      return !!previous?.sessionId && terminalStatuses.has(previous.status)
        && providers.some(item => item.id === previous.providerId && item.capabilities.supportsResume);
    });
    button('Cancel run', async () => { await session.cancelRun(selectedRun, true); }, () => {
      const current = currentRun();
      return !!current && !terminalStatuses.has(current.status);
    });
    button('Inspect run configuration', async () => {
      const snapshot = await session.getRunSnapshot(selectedRun);
      configuration.setText(JSON.stringify(snapshot, null, 2));
    }, () => !!selectedRun);

    new Setting(content).setName('Services').setHeading()
      .setDesc('Processes a thread started that keep running after its run. Listed for the selected project.');
    const services = content.createEl('pre', { attr: { 'aria-label': 'Services', tabindex: '0' } });
    const serviceName = text('Service name');
    button('Show services', async () => {
      const projectId = project.getValue();
      if (!projectId) throw new Error('Select a project first.');
      const rows = await session.listServices(projectId);
      services.setText(rows.length === 0 ? 'No services.' : rows.map(row => {
        const ended = row.state === 'running' ? '' : ` (${row.stopReason ?? row.state}${row.exitCode === null ? '' : `, exit ${row.exitCode}`})`;
        return `${row.name}  ${row.state}  pid ${row.pid ?? '-'}${ended}`;
      }).join('\n'));
    }, () => !!project.getValue());
    button('Stop service', async () => {
      const projectId = project.getValue();
      const name = serviceName.value.trim();
      if (!projectId || !name) throw new Error('Select a project and name the service.');
      const result = await session.stopService(projectId, name);
      services.setText(result.status === 'stopped' ? `${name} stopped.` : result.message ?? `${name}: ${result.status}`);
    }, () => !!project.getValue());

    new Setting(content).setName('Human inbox').setHeading()
      .setDesc('Approvals and questions from running providers, and local questions for a thread.');
    const question = text('Question');
    button('Open question', async () => {
      await session.createInboxQuestion(selectedThread, { question: question.value });
      question.value = '';
    }, () => Object.values(session.getState().runs).some(item => item.threadId === selectedThread));
    const inbox = dropdown('Inbox question');
    const questionDetail = content.createEl('pre', { attr: { 'aria-label': 'Question detail', tabindex: '0' } });
    let inboxChoices = '';
    controls.push(state => {
      const entries = Object.values(state.inbox).filter(item => item.threadId === selectedThread);
      const options = entries.map(item => ({
        id: item.externalId, name: `${item.question.split('\n')[0].slice(0, 80)} (${item.status})`,
      }));
      const key = JSON.stringify(options);
      if (key !== inboxChoices) {
        // A question that is holding a run up comes forward by itself.
        const waiting = entries.find(entry => entry.status === 'open' && entry.runId);
        const current = entries.find(entry => entry.externalId === inbox.getValue());
        choices(inbox, 'Select question', options,
          current?.status === 'open' || !waiting ? inbox.getValue() : waiting.externalId);
        inboxChoices = key;
      }
      const item = entries.find(entry => entry.externalId === inbox.getValue());
      questionDetail.setText(item?.question ?? '');
      answerStatus.setText([item?.answer, item?.delivery].filter(Boolean).join(' · '));
      const offered = item?.status === 'open' ? item.options ?? [] : [];
      const offeredKey = JSON.stringify([item?.externalId, offered]);
      if (offeredKey !== offeredChoices) {
        choices(offeredAnswer, 'Select answer', offered.map(option => ({ id: option.id, name: option.label })));
        offeredChoices = offeredKey;
      }
    });
    const offeredAnswer = dropdown('Offered answer');
    let offeredChoices = '';
    const answer = text('Answer');
    const answerStatus = content.createEl('p');
    inbox.onChange(() => refresh());
    const selectedQuestion = () => Object.values(session.getState().inbox).find(
      item => item.threadId === selectedThread && item.externalId === inbox.getValue(),
    );
    button('Submit answer', async () => {
      const item = selectedQuestion();
      if (!item) return;
      const chosen = offeredAnswer.getValue() || (item.kind === 'approval' ? '' : answer.value);
      if (!chosen) throw new Error('Choose or enter an answer.');
      await session.answerInboxQuestion(selectedThread, item.externalId, {
        expectedRevision: item.revision, answer: chosen,
      });
      answer.value = '';
    }, () => selectedQuestion()?.status === 'open');

    new Setting(content).setName('Workspace configuration').setHeading();
    const name = text('Name');
    const refreshConfiguration = async () => {
      const [profiles, roles, projects, agents] = await Promise.all([
        session.listProfiles(), session.listRoles(), session.listProjects(), session.listAgents(),
      ]);
      choices(profile, 'Select profile', profiles.filter(item => item.status === 'active'), profile.getValue());
      choices(role, 'Select role', roles, role.getValue());
      choices(project, 'Select project', projects, project.getValue());
      choices(agent, 'Select agent', agents, agent.getValue());
    };
    button('Create profile', async () => {
      const result = await session.createProfile({ name: name.value, providerId: provider.getValue() });
      await refreshConfiguration();
      profile.setValue(result.id);
    }, () => !!provider.getValue());
    button('Create role', async () => {
      const result = await session.createRole({ name: name.value, defaultProfileId: profile.getValue() || undefined });
      await refreshConfiguration();
      role.setValue(result.id);
    });
    button('Create project', async () => {
      const result = await session.createProject({ name: name.value, defaultRoleId: role.getValue() || undefined });
      await refreshConfiguration();
      project.setValue(result.id);
    });
    button('Create agent', async () => {
      const result = await session.createAgent({ name: name.value, ...selection(), projectId: project.getValue() });
      await refreshConfiguration();
      agent.setValue(result.id);
    }, () => !!project.getValue());
    button('Change agent profile', async () => {
      await session.updateAgent(agent.getValue(), { profileId: profile.getValue() });
      message = 'Agent profile updated.';
    }, () => !!agent.getValue() && !!profile.getValue());
    provider.onChange(() => refresh());
    profile.onChange(() => refresh());
    project.onChange(() => refresh());
    agent.onChange(() => refresh());
    this.unsubscribe = session.subscribe(refresh);
    refresh();
    await refreshConfiguration();
    refresh();
  }
}
