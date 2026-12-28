// Must run before any SDK imports to patch Electron/Node.js realm incompatibility
import { coreThreadId } from '@/core/next/CoreExecutionBackend';
import { confirm } from '@/shared/modals/ConfirmModal';

import { CoreApprovalNotices } from './app/execution/core/coreApprovalNotices';
import type {
  CoreChildOutcome,
  CoreChildStart,
  CoreConnection,
  CoreFollowerHooks,
} from './app/execution/core/CoreChatExecution';
import { CORE_PROVIDER_IDS } from './app/execution/core/CoreChatExecution';
import { CoreTaskTabs } from './app/execution/core/coreTaskThreads';
import { RetiredCoreThreads } from './app/execution/core/retiredCoreThreads';
import { patchSetMaxListenersForElectron } from './utils/electronCompat';
patchSetMaxListenersForElectron();

import './providers';

import { randomUUID } from 'node:crypto';
import * as nodePath from 'node:path';

import type { Command, Editor, WorkspaceLeaf } from 'obsidian';
import { addIcon, MarkdownView, Notice, Plugin, setTooltip } from 'obsidian';

import type { AntigravityExecution } from '@/providers/antigravity/execution/AntigravityExecutionComposition';
import type { ClaudeExecution } from '@/providers/claude/execution/ClaudeExecutionComposition';
import type { CodexExecution } from '@/providers/codex/execution/CodexExecutionComposition';
import type { DevinExecution } from '@/providers/devin/execution/DevinExecutionComposition';
import type { GeminiExecution } from '@/providers/gemini/execution/GeminiExecutionComposition';
import type { GrokExecution } from '@/providers/grok/execution/GrokExecutionComposition';
import type { KimicodeExecution } from '@/providers/kimicode/execution/KimicodeExecutionComposition';
import type { MimocodeExecution } from '@/providers/mimocode/execution/MimocodeExecutionComposition';
import type { OpencodeExecution } from '@/providers/opencode/execution/OpencodeExecutionComposition';
import type { QwenExecution } from '@/providers/qwen/execution/QwenExecutionComposition';
import type { ReasonixExecution } from '@/providers/reasonix/execution/ReasonixExecutionComposition';

import { ApplicationRuntime } from './app/ApplicationRuntime';
import { shouldShowWhatsNew } from './app/changelog/display';
import { parseChangelogRelease } from './app/changelog/parser';
import { readBundledChangelog } from './app/changelog/source';
import type { ChangelogRelease } from './app/changelog/types';
import type { ChatExecutionComposition } from './app/chat/ChatExecutionComposition';
import { CoreProcess } from './app/core-process/CoreProcess';
import type { ExecutionKernelHost } from './app/execution/ExecutionKernelHost';
import { delayThroughWindow } from './app/execution/hostTimers';
import {
  type LocalShellCommandOutcome,
} from './app/execution/local/LocalShellExecution';
import { DEFAULT_GRIMOIRE_SETTINGS } from './app/settings/defaultSettings';
import { quarantineEmptyInboxRecords } from './app/storage/quarantineEmptyControlRecords';
import { SharedStorageService } from './app/storage/SharedStorageService';
import { VaultDurableStorage } from './app/storage/VaultDurableStorage';
import { hydrateImageAttachments } from './core/attachments/hydrateImages';
import type { UnreadableConversation } from './core/bootstrap/SessionStorage';
import {
  applyAssistantResponseMetadataToMessages,
  applyVaultSearchContextsToMessages,
  collectAssistantResponseMetadata,
  collectVaultSearchContexts,
  CONVERSATION_METADATA_FIELDS,
  type ConversationMetadataField,
} from './core/bootstrap/SessionStorage';
import type { SharedAppStorage } from './core/bootstrap/storage';
import { getActiveProject, renameWorkingFolders, resolveProjectScope } from './core/context/projectScope';
import { ConversationAlreadyExistsError } from './core/conversations/ConversationRepository';
import { isSessionClaimed } from './core/conversations/sessionClaims';
import { type DebugLogEvent, DebugLogService } from './core/debug/DebugLogService';
import type { LocalShellInvocation } from './core/execution/local/LocalShellBackend';
import type { InboxBackend } from './core/inbox/InboxBackend';
import { InboxStore } from './core/inbox/InboxStore';
import { inboxVaultId } from './core/inbox/vaultIdentity';
import {
  testWordstationConnection,
  type WordstationConnectionTestResult,
} from './core/inbox/wordstationClient';
import { WordstationHumanSessionStore, type WordstationPairResult } from './core/inbox/wordstationHumanSession';
import { WordstationInboxStore } from './core/inbox/WordstationInboxStore';
import { DEFAULT_WORDSTATION_URL } from './core/inbox/wordstationProtocol';
import { WordstationTokenStore } from './core/inbox/wordstationTokenStore';
import { GrimoireMcpServer } from './core/mcp/GrimoireMcpServer';
import { CoreHttpClient,type CoreShadowEvent, type CoreTaskThread } from './core/next/CoreHttpClient';
import {
  assessWordstationRelay,
  giveWordstationRelayToken,
  readWordstationRelay,
  syncWordstationRelay,
  type WordstationRelayReading,
  type WordstationRelayTokenResult,
} from './core/next/wordstationRelay';
import {
  resolveSettingsProviderId,
  resolveTitleGenerationProviderId,
} from './core/providers/modelRouting';
import { providerCatalog } from './core/providers/ProviderCatalog';
import {
  getEnvironmentVariablesForScope as getScopedEnvironmentVariables,
  getRuntimeEnvironmentText,
  setEnvironmentVariablesForScope,
} from './core/providers/providerEnvironment';
import type {
  ProviderHistoryHydration,
  ProviderSubagentListing,
} from './core/providers/ProviderModule';
import { ProviderSettingsCoordinator } from './core/providers/ProviderSettingsCoordinator';
import { ProviderWorkspaceManager } from './core/providers/ProviderWorkspaceManager';
import type {
  ProviderId,
} from './core/providers/types';
import type { AppTabManagerState } from './core/providers/types';
import { DEFAULT_CHAT_PROVIDER_ID } from './core/providers/types';
import { HomeFileAdapter } from './core/storage/HomeFileAdapter';
import type {
  Conversation,
  ConversationMeta,
  GrimoireSettings,
  TitleSource,
} from './core/types';
import {
  VIEW_TYPE_GRIMOIRE,
  VIEW_TYPE_GRIMOIRE_INBOX,
  VIEW_TYPE_GRIMOIRE_THREADS,
} from './core/types';
import {
  type ChatViewPlacement,
  type EnvironmentScope,
  normalizeMaxTabs,
} from './core/types/settings';
import { GrimoireView } from './features/chat/GrimoireView';
import {
  type InboxAskBackOutcome,
  InboxDeliverer,
  type InboxDeliveryHost,
} from './features/chat/inbox/deliverInboxAnswer';
import { noticeNewInboxItem } from './features/chat/inbox/inboxNotice';
import type { InboxProblem } from './features/chat/inbox/InboxPanel';
import { InboxView, isInboxView } from './features/chat/InboxView';
import { type DelegateModelChoices,delegateModelChoices } from './features/chat/roles/resolveChildModel';
import { bindTabToConversation } from './features/chat/tabs/bindTabToConversation';
import { isThreadsView, ThreadsView } from './features/chat/ThreadsView';
import { registerVaultPathMenu } from './features/chat/vaultPathMenu';
import { CORE_WORKSPACE_VIEW, CoreWorkspaceView } from './features/core-workspace/CoreWorkspaceView';
import { type InlineEditContext, InlineEditModal } from './features/inline-edit/ui/InlineEditModal';
import { GrimoireSettingTab } from './features/settings/GrimoireSettings';
import { setLocale, t } from './i18n/i18n';
import type { Locale } from './i18n/types';
import { builtInWorkspaceInitializers } from './providers';
import { readClaudeCodeSettingsSnapshot } from './providers/claude/app/ClaudeCodeSettingsSnapshot';
import {
  getClaudeRuntimeEnvironmentText,
  snapshotClaudeCodeSettings,
  updateClaudeProviderSettings,
} from './providers/claude/settings';
import { OPENCODE_PLAN_MODE_ID, OPENCODE_SAFE_MODE_ID } from './providers/opencode/modes';
import type {
  ProviderWorkspaceServices,
} from './providers/shared/providerHostContracts';
import { GRIMOIRE_APP_ICON_ID, GRIMOIRE_APP_ICON_SVG } from './shared/appIcon';
import { buildCursorContext } from './utils/editor';
import { revealWorkspaceLeaf } from './utils/obsidianCompat';
import { getVaultPath } from './utils/path';

function isGrimoireView(value: unknown): value is GrimoireView {
  return !!value
    && typeof value === 'object'
    && typeof (value as { getTabManager?: unknown }).getTabManager === 'function';
}

function formatHistoryModelFallbackLabel(model: string): string {
  const trimmed = model.trim();
  if (!trimmed) {
    return 'Unknown';
  }
  if (/^gpt-/i.test(trimmed)) {
    return trimmed
      .replace(/^gpt-/i, 'GPT-')
      .replace(/-([a-z])/gi, (_, letter: string) => ` ${letter.toUpperCase()}`);
  }
  return trimmed
    .replace(/[-_]+/g, ' ')
    .replace(/\b\w/g, letter => letter.toUpperCase());
}

/** What a conversation still has going once its turn ended, as its session last reported it. */
export interface BackgroundWork {
  /** Background commands, sub agents and self-started turns, the reply being written included. */
  readonly count: number;
  /** Part of the count is a turn the CLI began by itself, usually the agent called back to report. */
  readonly answering: boolean;
}

/** How often Core is asked for notices that may belong to a closed chat. */
const CORE_NOTICE_POLL_MS = 15_000;
/** How often Core's wordstation token is checked for answers it could not take. */
const CORE_ACCESS_CHECK_MS = 5 * 60_000;

const NO_BACKGROUND_WORK: BackgroundWork = { count: 0, answering: false };

export default class GrimoirePlugin extends Plugin {
  settings!: GrimoireSettings;
  storage!: SharedAppStorage;
  /**
   * The human inbox (`.grimoire/inbox/`). Null until it has been read at load;
   * a store that failed to read stays not ready and its tools refuse as
   * unavailable rather than guessing.
   */
  inbox: InboxBackend | null = null;
  /**
   * Inbox files set aside or left unread at load, told to the person once in
   * the Inbox view and then forgotten (docs/inbox-design.md §7.1).
   */
  inboxProblems: InboxProblem[] = [];
  /** Puts answers into the threads that asked (docs/inbox-design.md §6). Null until the inbox is read. */
  inboxDelivery: InboxDeliverer | null = null;
  /** When the person last opened each inbox item. In memory only, like a tab's unread state. */
  readonly inboxSeen = new Map<string, number>();
  /** When this plugin started: the Inbox heading's "new" counts only what came after it (T-083). */
  readonly inboxStartedAt = Date.now();
  private inboxReloadGeneration = 0;
  private conversations: Conversation[] = [];
  private unloadedConversations = new Map<string, ConversationMeta>();
  private readonly conversationLoads = new Map<string, Promise<Conversation | null>>();
  /**
   * What the last hydration of each conversation reported.
   *
   * In memory only: it describes what this session found on disk, and a session
   * that starts again looks again.
   */
  private readonly historyHydration = new Map<string, ProviderHistoryHydration>();
  /**
   * Everything one load composes, owned by one object with one lifetime.
   *
   * These were eleven fields, each with a getter naming a provider. The getters
   * below still do — that is the seam the provider rows remove, since a
   * provider's registration asks the plugin for its own composition today — but
   * what they answer from is `ApplicationRuntime`, and it is what a reload
   * replaces.
   */
  private applicationRuntime: ApplicationRuntime | null = null;
  private unloading = false;
  private startup: Promise<void> | null = null;
  private debugLogService: DebugLogService | null = null;
  private lastKnownTabManagerState: AppTabManagerState | null = null;
  /**
   * Every tab a save has seen since the plugin began to unload. Obsidian closes
   * the chat views one after another then, and a view that has let go of its
   * tabs is no longer there to be merged; these stand in for it.
   */
  private tabsKeptWhileUnloading: AppTabManagerState['openTabs'] | null = null;
  private pendingWhatsNewRelease: ChangelogRelease | null = null;
  private pendingWhatsNewVersion = '';
  private ribbonIconEl: HTMLElement | null = null;
  private readonly shellCommands = new Map<string, Command>();
  private providerWorkspaces: ProviderWorkspaceManager<ProviderWorkspaceServices> | null = null;
  /**
   * The local MCP server offering Grimoire tools (ask_human, start_thread, etc.)
   * to external CLI agents over loopback HTTP JSON-RPC.
   */
  readonly grimoireMcpServer = new GrimoireMcpServer();
  /**
   * Conversations the vault holds and this build cannot read.
   *
   * Kept beside the list rather than folded into it: they have no title, no
   * messages and no provider, and every conversation operation would have to
   * guard against that. The history surface renders them as their own row.
   */
  private unreadableConversations: readonly UnreadableConversation[] = [];

  /** A project names its folder by path, so a rename has to be carried across. */
  private followRenamedProjectFolders(): void {
    this.registerEvent(this.app.vault.on('rename', (file, oldPath) => {
      const workspaces = this.settings.contextEngine?.projectWorkspaces;
      if (workspaces && renameWorkingFolders(workspaces, oldPath, file.path)) {
        void this.saveSettings();
        this.refreshProjects();
      }
    }));
  }

  async onload() {
    try {
      await this.loadSettings();
      this.followRenamedProjectFolders();
      // Obsidian shows no file until every plugin has loaded, so while the app
      // is starting the services wait for its layout. Turned on in a running
      // workspace there is nothing to hold up.
      const startsInBackground = this.app.workspace.layoutReady === false;
      if (startsInBackground) {
        this.startServicesAfterLayout();
      } else {
        await this.startServices();
      }
      await this.writeDebugLog({
        data: {
          providerCount: providerCatalog().ids().length,
        },
        event: 'loaded',
        level: 'info',
        scope: 'plugin',
      });
      addIcon(GRIMOIRE_APP_ICON_ID, GRIMOIRE_APP_ICON_SVG);
      await this.writeDebugLog({
        event: 'icon.registered',
        level: 'info',
        scope: 'plugin.onload',
      });

      this.registerView(
        VIEW_TYPE_GRIMOIRE,
        (leaf) => new GrimoireView(leaf, this)
      );
      this.registerView(
        VIEW_TYPE_GRIMOIRE_THREADS,
        (leaf) => new ThreadsView(leaf, this)
      );
      this.registerView(
        VIEW_TYPE_GRIMOIRE_INBOX,
        (leaf) => new InboxView(leaf, this)
      );
      await this.writeDebugLog({
        event: 'view.registered',
        level: 'info',
        scope: 'plugin.onload',
      });

      this.ribbonIconEl = this.addRibbonIcon(GRIMOIRE_APP_ICON_ID, t('plugin.openRibbon'), () => {
        void this.activateView();
      }) ?? null;
      await this.writeDebugLog({
        event: 'ribbon.registered',
        level: 'info',
        scope: 'plugin.onload',
      });

      registerVaultPathMenu({
        app: this.app,
        registerEvent: ref => this.registerEvent(ref),
        excludedFolders: () => this.settings.excludedFolders ?? [],
        openChatTab: async () => {
          await this.activateView();
          return this.getView()?.getActiveTab() ?? null;
        },
      });

      this.registerShellCommand({
        id: 'open-view',
        name: t('plugin.openChatView'),
        callback: () => {
          void this.activateView();
        },
      });

      if (this.manifest.dir) {
        const coreConfigPath = `${this.manifest.dir}/core-connection.json`;
        if (this.coreProcess || await this.app.vault.adapter.exists(coreConfigPath)) {
          this.registerView(CORE_WORKSPACE_VIEW, leaf => new CoreWorkspaceView(leaf, coreConfigPath));
          this.registerInterval(window.setInterval(() => void this.lookForCoreNotices(), CORE_NOTICE_POLL_MS));
          this.registerShellCommand({
            id: 'open-core-workspace',
            name: 'Open Core workspace',
            callback: () => { void this.activateCoreWorkspace(); },
          });
        }
      }

      for (const [id, name, enabled] of [
        ['core-managed-tasks-on', 'Turn on Core managed tasks', true],
        ['core-managed-tasks-off', 'Turn off Core managed tasks', false],
      ] as const) {
        this.registerShellCommand({
          id,
          name,
          checkCallback: (checking: boolean) => {
            if (!this.readCoreConnection) return false;
            if (!checking) void this.setCoreManagedTasks(enabled);
            return true;
          },
        });
      }
      for (const [id, name, run] of [
        ['core-managed-tasks-pause', 'Pause Core managed tasks', (client: CoreHttpClient) => this.pauseCoreTasks(client, true)],
        ['core-managed-tasks-resume', 'Resume Core managed tasks', (client: CoreHttpClient) => this.pauseCoreTasks(client, false)],
        ['core-managed-tasks-handoff', 'Hand open Core tasks back to this plugin', (client: CoreHttpClient) => this.handoffCoreTasks(client)],
        ['core-managed-tasks-shadow', 'Start or stop comparing with Core managed tasks', (client: CoreHttpClient) => this.toggleCoreShadow(client)],
        ['core-managed-tasks-shadow-report', 'Show the Core managed tasks comparison', (client: CoreHttpClient) => this.showCoreShadow(client)],
      ] as const) {
        this.registerShellCommand({
          id,
          name,
          checkCallback: (checking: boolean) => {
            if (!this.readCoreConnection) return false;
            if (!checking) void this.withCore(run);
            return true;
          },
        });
      }

      this.registerShellCommand({
        id: 'open-threads-view',
        name: t('plugin.openThreadsView'),
        callback: () => {
          void this.activateThreadsView();
        },
      });

      this.registerShellCommand({
        id: 'open-inbox-view',
        name: t('plugin.openInboxView'),
        callback: () => {
          void this.activateInboxView();
        },
      });

      this.registerShellCommand({
        id: 'inline-edit',
        name: t('plugin.inlineEdit'),
        editorCallback: async (editor: Editor, ctx) => {
          if (this.pendingStartup()) await this.pendingStartup();
          const view = ctx instanceof MarkdownView
            ? ctx
            : this.app.workspace.getActiveViewOfType(MarkdownView);
          if (!view) {
            new Notice(t('plugin.inlineEditViewUnavailable'));
            return;
          }

          const selectedText = editor.getSelection();
          const notePath = view.file?.path || 'unknown';

          let editContext: InlineEditContext;
          if (selectedText.trim()) {
            editContext = { mode: 'selection', selectedText };
          } else {
            const cursor = editor.getCursor();
            const cursorContext = buildCursorContext(
              (line) => editor.getLine(line),
              editor.lineCount(),
              cursor.line,
              cursor.ch
            );
            editContext = { mode: 'cursor', cursorContext };
          }

          const modal = new InlineEditModal(
            this.app,
            this,
            editor,
            view,
            editContext,
            notePath,
            () => this.getView()?.getActiveTab()?.ui.externalContextSelector?.getExternalContexts() ?? []
          );
          const result = await modal.openAndWait();

          if (result.decision === 'accept' && result.editedText !== undefined) {
            new Notice(t(editContext.mode === 'cursor' ? 'plugin.inlineEditInserted' : 'plugin.inlineEditApplied'));
          }
        },
      });

      this.registerShellCommand({
        id: 'new-tab',
        name: t('plugin.newTab'),
        checkCallback: (checking: boolean) => {
          if (!this.canCreateNewTab()) return false;

          if (!checking) {
            void this.openNewTab();
          }
          return true;
        },
      });

      this.registerShellCommand({
        id: 'new-session',
        name: t('plugin.newSession'),
        checkCallback: (checking: boolean) => {
          const view = this.getView();
          if (!view) return false;

          const tabManager = view.getTabManager();
          if (!tabManager) return false;

          const activeTab = tabManager.getActiveTab();
          if (!activeTab) return false;

          if (activeTab.state.isStreaming) return false;

          if (!checking) {
            void tabManager.createNewConversation();
          }
          return true;
        },
      });

      this.registerShellCommand({
        id: 'close-current-tab',
        name: t('plugin.closeCurrentTab'),
        checkCallback: (checking: boolean) => {
          const view = this.getView();
          if (!view) return false;

          const tabManager = view.getTabManager();
          if (!tabManager) return false;
          if (tabManager.getTabCount() <= 1) return false;

          if (!checking) {
            const activeTabId = tabManager.getActiveTabId();
            if (activeTabId) {
              void view.requestTabClose(activeTabId);
            }
          }
          return true;
        },
      });

      this.registerShellCommand({
        id: 'manage-context',
        name: t('plugin.manageContext'),
        checkCallback: (checking: boolean) => {
          const attachments = this.getView()?.getActiveTab()?.ui.contextAttachments;
          if (!attachments) return false;

          if (!checking) {
            attachments.manage();
          }
          return true;
        },
      });

      for (let index = 1; index <= 9; index++) {
        this.registerShellCommand({
          id: `switch-to-tab-${index}`,
          name: t('plugin.switchToTab', { index }),
          checkCallback: (checking: boolean) => {
            const view = this.getView();
            if (!view) return false;

            const tabManager = view.getTabManager();
            if (!tabManager) return false;

            const tabs = tabManager.getAllTabs();
            if (tabs.length < index) return false;

            if (!checking) {
              void tabManager.switchToTab(tabs[index - 1].id);
            }
            return true;
          },
        });
      }
      await this.writeDebugLog({
        event: 'commands.registered',
        level: 'info',
        scope: 'plugin.onload',
      });

      if (!startsInBackground) {
        await this.registerSettingTab();
      }
      await this.maybeShowWhatsNew();
      // Answers that did not reach their thread before the last close go now:
      // last, so the kernel and the views exist, and on layout-ready, which
      // runs at once when the plugin is turned on in a running workspace.
      // Delivery itself waits for the chat views to bring back their tabs (§6.3).
      const workspace = this.app.workspace;
      if (!startsInBackground && typeof workspace.onLayoutReady === 'function') {
        workspace.onLayoutReady(() => { void this.deliverWaitingInboxAnswers(); });
      }
    } catch (error) {
      await this.writeDebugLog({
        event: 'onload.failed',
        level: 'error',
        scope: 'plugin.onload',
        error,
      });
      throw error;
    }
  }

  private async startServices(): Promise<void> {
    // Neither waits on the other, and each spends its time on a busy window
    // waiting for files, so they are started together.
    await Promise.all([this.startHumanInbox(), this.startExecutionKernel()]);
    this.startProviderWorkspaces();
  }

  private async registerSettingTab(): Promise<void> {
    this.addSettingTab(new GrimoireSettingTab(this.app, this));
    await this.writeDebugLog({
      event: 'settings-tab.registered',
      level: 'info',
      scope: 'plugin.onload',
    });
  }

  private startServicesAfterLayout(): void {
    let finished: () => void = () => undefined;
    this.startup = new Promise<void>(resolve => { finished = resolve; });
    this.app.workspace.onLayoutReady(() => {
      // One turn of the event loop first, so the restored file is painted.
      window.setTimeout(() => {
        void this.finishStartup().finally(() => {
          this.startup = null;
          finished();
          if (!this.unloading) void this.deliverWaitingInboxAnswers();
        });
      }, 0);
    });
  }

  private async finishStartup(): Promise<void> {
    if (this.unloading) return;
    try {
      await this.startServices();
      if (this.unloading) return;
      await this.registerSettingTab();
      this.refreshInboxViews();
    } catch (error) {
      new Notice(error instanceof Error ? error.message : String(error), 0);
      await this.writeDebugLog({
        event: 'onload.failed',
        level: 'error',
        scope: 'plugin.onload',
        error,
      });
    }
  }

  /** Settles once services started after the layout exist, or null when nothing is pending. */
  pendingStartup(): Promise<void> | null {
    return this.startup;
  }

  /** A chat view opened during startup has no tabs until it is over. */
  private async whenStartupViewRestored(): Promise<void> {
    const pending = this.pendingStartup();
    if (!pending) return;
    await pending;
    await this.getView()?.whenRestored();
  }

  /** Reads the Core connection file afresh, since a restarted Core has a new token. */
  private async coreConnectionReader(): Promise<(() => Promise<CoreConnection>) | null> {
    if (!this.manifest?.dir) return null;
    const path = `${this.manifest.dir}/core-connection.json`;
    const vaultPath = getVaultPath(this.app);
    const core = vaultPath
      ? new CoreProcess(nodePath.join(vaultPath, this.manifest.dir), delayThroughWindow)
      : null;
    const launchable = core?.configured() === true;
    // A vault that cannot be asked has no Core: the local providers stay in charge.
    const connected = await this.app.vault.adapter.exists?.(path).catch(() => false);
    if (!connected && !launchable) return null;
    this.coreProcess = core;
    const readConnection = async (): Promise<CoreConnection> => {
      await core?.settled();
      const config: unknown = JSON.parse(await this.app.vault.adapter.read(path));
      if (!config || typeof config !== 'object' || !('baseUrl' in config) || !('token' in config)
        || typeof config.baseUrl !== 'string' || typeof config.token !== 'string') {
        throw new Error('Invalid Core connection file.');
      }
      return { baseUrl: config.baseUrl, token: config.token };
    };
    this.readCoreConnection = readConnection;
    if (launchable) void this.startCore();
    return readConnection;
  }

  private readCoreConnection: (() => Promise<CoreConnection>) | null = null;

  /** Whether this vault runs Core. */
  hasCore(): boolean {
    return !!this.readCoreConnection;
  }

  async connectCore(): Promise<CoreHttpClient> {
    if (!this.readCoreConnection) throw new Error('Grimoire Core is not set up for this vault.');
    return new CoreHttpClient(await this.readCoreConnection());
  }

  /**
   * Tells Grimoire Core which wordstation the settings name, so a question it
   * registers while Obsidian is closed goes where the Inbox looks. Core would
   * otherwise keep the address it was started with, and an `ask_human` would
   * reach a server nobody reads. Null when there is no Core, or it is not asked.
   */
  async syncCoreWordstation(): Promise<WordstationRelayReading | null> {
    if (this.settings.inboxBackend !== 'wordstation' || !this.readCoreConnection) return null;
    try {
      const client = new CoreHttpClient(await this.readCoreConnection());
      return await syncWordstationRelay(client, this.wordstationBaseUrl());
    } catch {
      return null;
    }
  }

  /**
   * Gives Core this connection's wordstation token, for when Core's own is
   * missing or refused. The value goes to Core and nowhere else: not into a
   * log, a setting, or a message.
   */
  async giveCoreWordstationToken(): Promise<WordstationRelayTokenResult> {
    if (!this.readCoreConnection) return 'unsupported';
    try {
      const client = new CoreHttpClient(await this.readCoreConnection());
      const url = this.wordstationBaseUrl();
      const token = this.createWordstationHumanSessionStore().getAdapterTokenFor(url);
      return await giveWordstationRelayToken(client, token, url);
    } catch {
      return 'failed';
    }
  }

  /** How Core's own registration with wordstation is doing, without changing it. */
  async readCoreWordstation(): Promise<WordstationRelayReading | null> {
    if (!this.readCoreConnection) return null;
    try {
      return await readWordstationRelay(new CoreHttpClient(await this.readCoreConnection()));
    } catch {
      return null;
    }
  }

  /**
   * Whether this conversation's thread serves a Core task, whose requester Core wakes itself. A task that
   * ended since `turnAskedAt` ended in that turn, and counts.
   */
  async isCoreTaskThread(conversationId: string, turnAskedAt?: number): Promise<boolean> {
    if (!this.readCoreConnection) return false;
    try {
      const client = new CoreHttpClient(await this.readCoreConnection());
      const threadId = coreThreadId({ kind: 'conversation', ownerId: conversationId });
      return (await client.getThreadManaged(threadId, turnAskedAt)).managed;
    } catch {
      // Not knowing, the person's existing notification stays.
      return false;
    }
  }

  /** Whether this conversation's thread ended its turn only to wait: held for a result, or about to be woken. */
  async isCoreThreadWaiting(conversationId: string): Promise<boolean> {
    if (!this.readCoreConnection) return false;
    try {
      const client = new CoreHttpClient(await this.readCoreConnection());
      const threadId = coreThreadId({ kind: 'conversation', ownerId: conversationId });
      return (await client.getThreadManaged(threadId)).waiting === true;
    } catch {
      return false;
    }
  }

  /** Turns Core's managed tasks on or off, after saying what turning them on trusts an agent with. */
  private async setCoreManagedTasks(enabled: boolean): Promise<void> {
    if (!this.readCoreConnection) return;
    if (enabled && !await confirm(this.app, 'Core will run role agents without you watching each turn, '
      + 'with the permission mode of the thread that delegated to them. An agent that can run commands '
      + 'can reach Core with your authority. Turn managed tasks on?', 'Turn on')) return;
    try {
      const client = new CoreHttpClient(await this.readCoreConnection());
      await client.setA2aSettings({ ...await client.getA2aSettings(), enabled });
      new Notice(enabled
        ? 'Core managed tasks are on.'
        : 'Core managed tasks are off for new work. Tasks already managed carry on; pause or hand them back to stop that.');
    } catch (error) {
      new Notice(`Core did not change managed tasks: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  private async withCore(run: (client: CoreHttpClient) => Promise<void>): Promise<void> {
    if (!this.readCoreConnection) return;
    try {
      await run(new CoreHttpClient(await this.readCoreConnection()));
    } catch (error) {
      new Notice(`Core did not do that: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  private async pauseCoreTasks(client: CoreHttpClient, paused: boolean): Promise<void> {
    await client.setA2aPaused(paused);
    new Notice(paused
      ? 'Core starts no more task turns until you resume. Turns already running finish.'
      : 'Core managed tasks are resumed.');
  }

  private async handoffCoreTasks(client: CoreHttpClient): Promise<void> {
    if (!await confirm(this.app, 'Core stops managing its open tasks, and managed tasks go off. Each '
      + 'thread that delegated gets one notice. Nothing is canceled.', 'Hand back')) return;
    const { taskIds } = await client.handoffA2a();
    new Notice(`${taskIds.length} task(s) handed back.`);
  }

  private async toggleCoreShadow(client: CoreHttpClient): Promise<void> {
    const settings = await client.getA2aSettings();
    await client.setA2aSettings({ ...settings, shadow: !settings.shadow });
    new Notice(settings.shadow
      ? 'Core no longer records what managed tasks would decide.'
      : settings.enabled
        ? 'Comparison starts once managed tasks are off.'
        : 'Core records what managed tasks would decide. Nothing is run by it.');
  }

  private async showCoreShadow(client: CoreHttpClient): Promise<void> {
    const { compared, differing } = await client.getShadowReport();
    new Notice(`${compared} thread(s) compared, ${differing} with a different number of notices.`, 0);
  }

  private readonly toldAlerts = new Set<string>();

  /** Tasks Core has already said wait for a person. */
  private readonly toldBlocked = new Set<string>();

  /**
   * Opens, without showing it, a chat that Core has a notice for and no tab holds, so that the
   * notice reaches it; and says once when a task waits for a person.
   */
  /** Says once, per cause, that Core's wordstation token cannot bring answers back. */
  private async checkCoreWordstationAccess(): Promise<void> {
    if (this.settings.inboxBackend !== 'wordstation' || Date.now() < this.nextAccessCheck) return;
    const reading = await this.readCoreWordstation();
    if (!reading) return;
    this.nextAccessCheck = Date.now() + CORE_ACCESS_CHECK_MS;
    const { key, params } = assessWordstationRelay(reading, this.wordstationBaseUrl());
    const told = key === 'missingScopes' || key === 'unauthorized' || key === 'tokenMissing' ? key : null;
    if (told && told !== this.toldAccess) {
      new Notice(t(`settings.wordstationRelay.${told}`, params), 0);
    }
    this.toldAccess = told;
  }

  private nextAccessCheck = 0;
  private toldAccess: string | null = null;

  private async lookForCoreNotices(): Promise<void> {
    if (!this.readCoreConnection) return;
    await this.retiredCoreThreads.flush();
    try {
      await this.checkCoreWordstationAccess();
      const client = new CoreHttpClient(await this.readCoreConnection());
      const { threadIds, approvals, taskThreads, alerts } = await client.getThreadsWithNotices();
      for (const alert of alerts ?? []) {
        if (this.toldAlerts.has(alert.id)) continue;
        this.toldAlerts.add(alert.id);
        const key = alert.reason === 'dispatch_rejected' ? 'dispatchRejected'
          : alert.reason === 'task_failed' ? 'taskFailed' : 'other';
        new Notice(t(`chat.ui.coreTasks.alert.${key}`, { id: alert.taskId.slice(0, 17), reason: alert.reason }), 0);
      }
      await this.coreTaskTabs.update(taskThreads ?? []);
      for (const threadId of threadIds) {
        const conversation = this.conversationOfCoreThread(threadId);
        if (conversation) await this.openInBackground(conversation.id);
      }
      await this.coreApprovals.update(approvals ?? []);
      for (const task of (await client.getA2aStatus()).blocked) {
        if (this.toldBlocked.has(task.taskId)) continue;
        this.toldBlocked.add(task.taskId);
        new Notice(`A Grimoire task is waiting: ${task.reason}.`, 0);
      }
    } catch {
      // Core is away or older; the next look finds what was missed.
    }
  }

  private conversationOfCoreThread(threadId: string): { id: string; title: string } | null {
    return this.getConversationList()
      .find(item => coreThreadId({ kind: 'conversation', ownerId: item.id }) === threadId) ?? null;
  }

  /** The chat view and tab showing a conversation, if any does. */
  private tabOfConversation(conversationId: string) {
    for (const view of this.getAllViews()) {
      const manager = view.getTabManager();
      const tab = manager?.getAllTabs()
        .find(item => (item.state.currentConversationId ?? item.conversationId) === conversationId);
      if (manager && tab) return { view, manager, tab };
    }
    return null;
  }

  private readonly coreTaskTabs = new CoreTaskTabs({
    hasConversation: conversationId => this.getConversationList().some(item => item.id === conversationId),
    createConversation: (conversationId, task) => this.createTaskConversation(conversationId, task),
    open: async conversationId => {
      await this.openInBackground(conversationId);
      return !!this.tabOfConversation(conversationId);
    },
  });

  delegateModelChoices(projectId: string | null): DelegateModelChoices[] {
    return delegateModelChoices(this, projectId);
  }

  /** The chat of a delegated task: the role it was given to, under the chat that asked. */
  private async createTaskConversation(conversationId: string, task: CoreTaskThread): Promise<boolean> {
    const providerId = (Object.keys(CORE_PROVIDER_IDS) as (keyof typeof CORE_PROVIDER_IDS)[])
      .find(id => CORE_PROVIDER_IDS[id] === task.providerId);
    if (!providerId) return false;
    const parent = task.parentThreadId ? this.conversationOfCoreThread(task.parentThreadId) : null;
    const conversation = await this.createConversation({
      id: conversationId,
      providerId,
      projectId: parent ? this.getConversationSync(parent.id)?.projectId ?? null : null,
      ...(task.model ? { model: task.model } : {}),
      ...(task.reasoning ? { reasoning: task.reasoning } : {}),
    });
    const brief = task.brief?.split('\n')[0].trim();
    await this.updateConversation(conversation.id, {
      title: brief ? `${task.name}: ${brief.slice(0, 40)}` : task.name,
      ...(task.rolePath
        ? { role: { notePath: task.rolePath, ...(parent ? { parent: { conversationId: parent.id } } : {}) } }
        : {}),
    });
    return conversation.id === conversationId;
  }

  private readonly coreApprovals = new CoreApprovalNotices<Notice>({
    conversationFor: threadId => this.conversationOfCoreThread(threadId),
    isInFront: conversationId => {
      const found = this.tabOfConversation(conversationId);
      return !!found && found.manager.getActiveTab()?.id === found.tab.id
        && found.view.containerEl.offsetParent !== null;
    },
    open: conversationId => this.openInBackground(conversationId),
    notify: (title, reveal) => {
      const notice = new Notice(t('chat.ui.coreTasks.needsApproval', { title }), 0);
      notice.messageEl.addEventListener('click', reveal);
      return notice;
    },
    dismiss: notice => notice.hide(),
    reveal: conversationId => void this.revealConversationTab(conversationId),
  });

  /** Brings a conversation's tab forward, opening the chat panel and the tab where they are closed. */
  private async revealConversationTab(conversationId: string): Promise<void> {
    if (this.getAllViews().length === 0) await this.activateView();
    await this.openInBackground(conversationId);
    const found = this.tabOfConversation(conversationId);
    if (!found) return;
    await revealWorkspaceLeaf(this.app.workspace, found.view.leaf);
    await found.manager.switchToTab(found.tab.id);
  }

  private async openInBackground(conversationId: string): Promise<void> {
    const managers = this.getAllViews()
      .map(view => view.getTabManager())
      .filter((manager): manager is NonNullable<typeof manager> => !!manager);
    if (managers.some(manager => manager.holdsConversation(conversationId))) return;
    const tab = await managers[0]?.createTab(conversationId, undefined, { activate: false, bypassTabLimit: true });
    if (tab) await bindTabToConversation(tab, conversationId);
  }

  /** Whether Core runs child threads itself, where it runs both providers; `null` where it does not. */
  async coreThreadMode(
    parentProviderId: ProviderId,
    childProviderId: ProviderId,
  ): Promise<{ enabled: boolean; shadow: boolean } | null> {
    const child = this.applicationRuntime?.coreExecution(childProviderId);
    if (!child || !this.applicationRuntime?.coreExecution(parentProviderId)) return null;
    return child.managedMode();
  }

  async startCoreChild(providerId: ProviderId, start: CoreChildStart): Promise<CoreChildOutcome> {
    const core = this.applicationRuntime?.coreExecution(providerId);
    return core
      ? core.startChild(start)
      : { ok: false, reason: 'unavailable', message: 'Core does not run that provider.' };
  }

  reportShadow(providerId: ProviderId, event: CoreShadowEvent): void {
    if (!this.applicationRuntime?.coreExecution(providerId)) return;
    void this.withCore(client => client.sendShadowEvent(event));
  }

  private async startCore(): Promise<void> {
    const status = await this.coreProcess?.start().catch((error: unknown) => ({
      state: 'stopped' as const,
      error: error instanceof Error ? error.message : String(error),
    }));
    if (status?.state === 'running') void this.syncCoreWordstation();
    // A Core with no tool server at all may be meant; an older part never is.
    for (const problem of status && 'problems' in status ? status.problems ?? [] : []) {
      if (problem !== 'toolServerMissing') new Notice(t(`settings.core.problem.${problem}`), 0);
    }
    if (!status || status.state === 'running') return;
    this.recordDebugLog({
      data: { state: status.state },
      event: 'core.start.failed',
      level: 'warn',
      scope: 'core',
    });
    new Notice(status.state === 'incompatible'
      ? t('settings.core.incompatibleNotice')
      : t('settings.core.startFailedNotice', { reason: status.error ?? status.state }));
  }

  private async activateCoreWorkspace(): Promise<void> {
    const workspace = this.app.workspace;
    const existing = workspace.getLeavesOfType(CORE_WORKSPACE_VIEW)[0];
    const leaf = existing ?? workspace.getLeaf('tab');
    if (!existing) await leaf.setViewState({ type: CORE_WORKSPACE_VIEW, active: true });
    await workspace.revealLeaf(leaf);
  }

  private registerShellCommand(command: Command): void {
    const registeredCommand = this.addCommand(command);
    this.shellCommands.set(command.id, registeredCommand ?? command);
  }

  refreshShellTranslations(): void {
    if (this.ribbonIconEl) {
      setTooltip(this.ribbonIconEl, t('plugin.openRibbon'));
    }

    const updateCommandName = (id: string, name: string): void => {
      const command = this.shellCommands.get(id);
      if (command) {
        command.name = name;
      }
    };

    updateCommandName('open-view', t('plugin.openChatView'));
    updateCommandName('inline-edit', t('plugin.inlineEdit'));
    updateCommandName('new-tab', t('plugin.newTab'));
    updateCommandName('new-session', t('plugin.newSession'));
    updateCommandName('close-current-tab', t('plugin.closeCurrentTab'));
    updateCommandName('manage-context', t('plugin.manageContext'));
    for (let index = 1; index <= 9; index++) {
      updateCommandName(`switch-to-tab-${index}`, t('plugin.switchToTab', { index }));
    }
  }

  /**
   * Obsidian runs this before it closes the plugin's views, and `onunload` only
   * after them, so this is where the plugin first knows that a view closing is
   * the plugin stopping rather than the user closing that view.
   */
  /** This vault's Grimoire Core, where it has one. Never stopped by an unload. */
  coreProcess: CoreProcess | null = null;
  private unloadStarted = false;

  /** Set from the start of an unload, while the views are still being closed. */
  isUnloadingPlugin(): boolean {
    return this.unloadStarted;
  }

  unload(): void {
    this.unloadStarted = true;
    this.keepTabsWhileUnloading();
    super.unload();
  }

  private keepTabsWhileUnloading(): void {
    this.tabsKeptWhileUnloading ??= [];
  }

  onunload(): void {
    // Recorded before anything else, and synchronously. `onload` is async and
    // this is not withheld until it finishes, so unload can land while settings
    // are still loading — before the kernel exists to be told. Without this the
    // load that follows would open an acceptance gate for a plugin instance
    // that is gone, and the next reload would put a second registry on the same
    // control store: the dual ownership the host exists to prevent.
    this.unloading = true;
    this.keepTabsWhileUnloading();
    this.inboxDelivery?.dispose();
    void this.grimoireMcpServer?.dispose();
    this.inbox?.dispose?.();
    this.recordDebugLog({
      event: 'unload',
      level: 'info',
      scope: 'plugin',
    });
    // Not awaited, because `onunload` returns void. The kernel's contract is
    // built for exactly that: the acceptance gate closes synchronously, so
    // nothing is admitted from here on, and the bounded cancellation and
    // cleanup that follow record a checkpoint the next startup recovers from.
    // Before the kernel, because it takes down whatever prompt is on screen and
    // releases the scratch directories a turn was holding; the kernel's own
    // shutdown then cancels what is still running.
    // Before the compositions, because a workspace holds vault-facing services
    // a composition may still be reading from. Not awaited, for the same reason
    // the kernel's shutdown is not: `onunload` returns void.
    void this.providerWorkspaces?.disposeAll();
    this.providerWorkspaces = null;
    // One call, and the order inside it is the runtime's: providers release the
    // scratch a turn was holding, the chat surface detaches what is watching
    // runs, and the kernel decides last what happens to the runs themselves.
    this.applicationRuntime?.dispose();
    this.applicationRuntime = null;
    void this.persistOpenTabStates();
  }

  /**
   * The chat execution path this plugin instance owns.
   *
   * One per load, for the reason the kernel is: a reload replaces it rather
   * than sharing one with the instance it replaced. One for every tab, because
   * a conversation's projection belongs to the conversation and two tabs open
   * on one chat must see one turn rather than two.
   */
  followCoreConversation(
    providerId: ProviderId,
    conversationId: string,
    hooks: CoreFollowerHooks,
  ): (() => void) | null {
    return this.applicationRuntime?.followCoreConversation(providerId, conversationId, hooks) ?? null;
  }

  getChatExecution(): ChatExecutionComposition {
    if (!this.applicationRuntime) {
      throw new Error('Chat execution is not available before plugin load.');
    }
    return this.applicationRuntime.chat;
  }

  /**
   * The execution kernel this plugin instance owns.
   *
   * One per load, held here rather than in a module singleton: a singleton
   * outlives the instance a reload replaces, and two registries over one
   * control store would each believe they own every run in it.
   */
  /**
   * Everything this load composed, or `null` before it has.
   *
   * The `null` is the point: a tab can be built while `loadSettings` is still
   * running, and a caller that only wants to record something in passing should
   * skip it rather than throw. The getters below that must have it still throw.
   */
  /**
   * What reads the child agents of a conversation, or null where its provider
   * keeps no record of them. A tab with no conversation yet reads an empty list.
   *
   * `liveSessionId` is the runtime's session, used where the conversation names
   * none: a chat's first turn stores its session only once it has ended.
   */
  async resolveSubagentReader(
    providerId: ProviderId,
    conversationId: string | null,
    liveSessionId?: string | null,
  ): Promise<(() => Promise<ProviderSubagentListing>) | null> {
    const transcripts = (
      await this.getApplicationRuntimeOrNull()?.workspaceFor(providerId)
    )?.transcripts;
    const listSubagents = transcripts?.listSubagents?.bind(transcripts);
    if (!listSubagents) return null;
    return async () => {
      const conversation = conversationId ? this.getConversationSync(conversationId) : null;
      return conversation
        ? listSubagents(
          conversation.sessionId || !liveSessionId
            ? conversation
            : { ...conversation, sessionId: liveSessionId },
          getVaultPath(this.app),
        )
        : { records: [], unreadable: 0 };
    };
  }

  getApplicationRuntimeOrNull(): ApplicationRuntime | null {
    return this.applicationRuntime;
  }

  getExecutionKernel(): ExecutionKernelHost {
    if (!this.applicationRuntime) {
      throw new Error('Execution kernel is not available before plugin load.');
    }
    return this.applicationRuntime.kernel;
  }

  /**
   * Antigravity's chat execution, held here for the duration of one load.
   *
   * A provider name on the plugin surface is not where this belongs, and it
   * does not stay: `ApplicationRuntime` becomes the composition root at M5 and
   * takes this with it. Until then the registration needs one object per load — the
   * request store the backend and every tab runtime must share — and this is
   * the only place with that lifetime.
   */
  getAntigravityExecution(): AntigravityExecution {
    if (!this.applicationRuntime) {
      throw new Error('Antigravity execution is not available before plugin load.');
    }
    return this.applicationRuntime.antigravity;
  }

  /** The Codex execution this plugin instance owns; see the note above. */
  getCodexExecution(): CodexExecution {
    if (!this.applicationRuntime) {
      throw new Error('Codex execution is not available before plugin load.');
    }
    return this.applicationRuntime.codex;
  }

  /** The Claude execution this plugin instance owns; see the note above. */
  getClaudeExecution(): ClaudeExecution {
    if (!this.applicationRuntime) {
      throw new Error('Claude execution is not available before plugin load.');
    }
    return this.applicationRuntime.claude;
  }

  /** The OpenCode execution this plugin instance owns; see the note above. */
  getOpencodeExecution(): OpencodeExecution {
    if (!this.applicationRuntime) {
      throw new Error('OpenCode execution is not available before plugin load.');
    }
    return this.applicationRuntime.opencode;
  }

  /** The Grok execution this plugin instance owns; see the note above. */
  getGrokExecution(): GrokExecution {
    if (!this.applicationRuntime) {
      throw new Error('Grok execution is not available before plugin load.');
    }
    return this.applicationRuntime.grok;
  }

  /** The MiMoCode execution this plugin instance owns; see the note above. */
  getMimocodeExecution(): MimocodeExecution {
    if (!this.applicationRuntime) {
      throw new Error('MiMoCode execution is not available before plugin load.');
    }
    return this.applicationRuntime.mimocode;
  }

  /** The Kimi Code execution this plugin instance owns; see the note above. */
  getKimicodeExecution(): KimicodeExecution {
    if (!this.applicationRuntime) {
      throw new Error('Kimi Code execution is not available before plugin load.');
    }
    return this.applicationRuntime.kimicode;
  }

  /** The Gemini execution this plugin instance owns; see the note above. */
  getGeminiExecution(): GeminiExecution {
    if (!this.applicationRuntime) {
      throw new Error('Gemini execution is not available before plugin load.');
    }
    return this.applicationRuntime.gemini;
  }

  /** The Devin execution this plugin instance owns; see the note above. */
  getDevinExecution(): DevinExecution {
    if (!this.applicationRuntime) {
      throw new Error('Devin execution is not available before plugin load.');
    }
    return this.applicationRuntime.devin;
  }

  /** The Reasonix execution this plugin instance owns; see the note above. */
  getReasonixExecution(): ReasonixExecution {
    if (!this.applicationRuntime) {
      throw new Error('Reasonix execution is not available before plugin load.');
    }
    return this.applicationRuntime.reasonix;
  }

  /** The Qwen execution this plugin instance owns; see the note above. */
  getQwenExecution(): QwenExecution {
    if (!this.applicationRuntime) {
      throw new Error('Qwen execution is not available before plugin load.');
    }
    return this.applicationRuntime.qwen;
  }

  /**
   * Owns provider initialization without doing provider I/O at startup.
   * A first workspace request initializes just that provider; failures remain
   * isolated and retryable through the same manager.
   */
  private startProviderWorkspaces(): void {
    if (this.unloading) {
      return;
    }
    const manager = new ProviderWorkspaceManager<ProviderWorkspaceServices>({
      contribution: providerId => ({
        // The context is assembled here because it is plugin-shaped, and the
        // builder is looked up in the providers' own table rather than through
        // a registry: what a registration held, after its capability map was
        // deleted as a duplicate, was this one function.
        initialize: () => builtInWorkspaceInitializers[providerId]({
          plugin: this,
          storage: this.storage,
          vaultAdapter: this.storage.getAdapter(),
          homeAdapter: new HomeFileAdapter(),
        }),
        // Legacy workspace services hold no process, watcher or timer — the
        // half is declared because a provider that grows one needs somewhere to
        // release it, and because init without dispose is what the first
        // attempt shipped.
        dispose: async () => {},
      }),
      publish: (providerId, services) => {
        // Into the composition root, which is what holds a provider's services
        // now: every consumer of them has a plugin, so the static that used to
        // stand in for one is gone.
        this.applicationRuntime?.publishWorkspaceServices(providerId, services ?? undefined);
      },
      reportFailure: ({ providerId, phase, error }) => {
        this.recordDebugLog({
          data: { phase, providerId },
          error,
          event: 'provider.workspace.failed',
          level: 'warn',
          scope: 'plugin',
        });
      },
    });
    this.providerWorkspaces = manager;
  }

  /** Shared by settings, history and chat; concurrent first uses join one build. */
  async ensureProviderWorkspace(providerId: ProviderId): Promise<void> {
    if (this.unloading || !await this.providerWorkspaces?.initialize(providerId)) {
      throw new Error(`Provider workspace "${providerId}" is not available.`);
    }
  }

  private async startExecutionKernel(): Promise<void> {
    if (this.unloading) {
      // Unload won the race with settings loading. A runtime built now would
      // open a gate that the shutdown which already ran can no longer close.
      return;
    }
    const coreConnection = await this.coreConnectionReader();
    this.applicationRuntime = new ApplicationRuntime({
      ...(coreConnection ? { coreConnection } : {}),
      plugin: this,
      adapter: this.storage.getAdapter(),
      sessions: this.storage.sessions,
      defaultProviderId: DEFAULT_CHAT_PROVIDER_ID,
      report: event => this.recordDebugLog(event),
      // Read per title rather than captured: the model that decides which
      // provider writes a title is a setting the user can change with tabs
      // already open.
      resolveTitleProviderId: () => resolveTitleGenerationProviderId(this.settings),
    });
    await this.applicationRuntime.start();
    const startupFailure = this.getExecutionKernel().registry.getStartupFailure();
    if (startupFailure) {
      new Notice(startupFailure.message, 0);
    }
  }

  async writeDebugLog(event: DebugLogEvent): Promise<void> {
    await this.debugLogService?.write(event);
  }

  recordDebugLog(event: DebugLogEvent): void {
    void this.writeDebugLog(event);
  }

  getPendingWhatsNewRelease(): ChangelogRelease | null {
    return this.pendingWhatsNewRelease;
  }

  async acknowledgePendingWhatsNew(): Promise<void> {
    if (!this.pendingWhatsNewRelease || !this.pendingWhatsNewVersion) {
      return;
    }

    const version = this.pendingWhatsNewVersion;
    this.pendingWhatsNewRelease = null;
    this.pendingWhatsNewVersion = '';
    this.settings.lastSeenChangelogVersion = version;
    await this.saveSettings();
  }

  private async maybeShowWhatsNew(): Promise<void> {
    const currentVersion = this.manifest.version?.trim() ?? '';
    if (!shouldShowWhatsNew({
      currentVersion,
      lastSeenVersion: this.settings.lastSeenChangelogVersion,
    })) {
      return;
    }

    const markdown = await readBundledChangelog(this.app.vault, this.manifest);
    if (!markdown) {
      return;
    }

    const release = parseChangelogRelease(markdown, currentVersion);
    if (!release) {
      return;
    }

    this.pendingWhatsNewRelease = release;
    this.pendingWhatsNewVersion = currentVersion;
    for (const view of this.getAllViews()) {
      view.showPendingWhatsNew();
    }
  }

  private async persistOpenTabStates(): Promise<void> {
    // Ensures state is saved even if Obsidian quits without calling onClose()
    for (const view of this.getAllViews()) {
      const tabManager = view.getTabManager();
      if (tabManager) {
        const state = tabManager.getPersistedState();
        await this.persistTabManagerState(state);
      }
    }
  }

  async activateView() {
    const { workspace } = this.app;
    let leaf = workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE)[0];

    if (!leaf) {
      const newLeaf = this.getLeafForPlacement(this.settings.chatViewPlacement);
      if (newLeaf) {
        await newLeaf.setViewState({
          type: VIEW_TYPE_GRIMOIRE,
          active: true,
        });
        leaf = newLeaf;
      }
    }

    if (leaf) {
      await revealWorkspaceLeaf(workspace, leaf);
      await this.whenStartupViewRestored();
    }
  }

  /** Opens the list of every chat, in the right sidebar unless it is already open. */
  async activateThreadsView(): Promise<void> {
    const { workspace } = this.app;
    let leaf = workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE_THREADS)[0];
    if (!leaf) {
      const newLeaf = workspace.getRightLeaf(false);
      if (newLeaf) {
        await newLeaf.setViewState({ type: VIEW_TYPE_GRIMOIRE_THREADS, active: true });
        leaf = newLeaf;
      }
    }
    if (leaf) await revealWorkspaceLeaf(workspace, leaf);
  }

  /** Opens the person's inbox, in the right sidebar unless it is already open (§5.1). */
  async activateInboxView(): Promise<void> {
    const { workspace } = this.app;
    let leaf = workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE_INBOX)[0];
    if (!leaf) {
      const newLeaf = workspace.getRightLeaf(false);
      if (newLeaf) {
        await newLeaf.setViewState({ type: VIEW_TYPE_GRIMOIRE_INBOX, active: true });
        leaf = newLeaf;
      }
    }
    if (leaf) await revealWorkspaceLeaf(workspace, leaf);
  }

  /** Redraws the inbox wherever it shows: its own view and each chat header's count. */
  refreshInboxViews(): void {
    for (const leaf of this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE_INBOX)) {
      if (isInboxView(leaf.view)) leaf.view.refresh();
    }
    for (const view of this.getAllViews()) view.refreshInboxCount();
  }

  /**
   * Sends an answered or dismissed item to the thread that asked, reopening it
   * if its tab is closed. Its outcome is on the item, where the row reads it.
   */
  deliverInboxItem(id: string): Promise<void> {
    const delivery = this.inboxDelivery;
    if (!delivery) return Promise.resolve();
    return delivery.deliver(id).then(() => undefined, (error: unknown) => {
      this.recordDebugLog({ error, event: 'inbox.deliveryFailed', level: 'warn', scope: 'plugin' });
    });
  }

  /**
   * Sends the person's question about an open item to its thread, now and
   * alone (§6.7). The item stays open. Never rejects: a failure is an outcome.
   */
  askBackInboxItem(id: string, question: string): Promise<InboxAskBackOutcome> {
    const delivery = this.inboxDelivery;
    if (!delivery) return Promise.resolve({ ok: false, reason: 'not-open' });
    return delivery.askBack(id, question).catch((error: unknown): InboxAskBackOutcome => {
      this.recordDebugLog({ error, event: 'inbox.askBackFailed', level: 'warn', scope: 'plugin' });
      return { ok: false, reason: 'no-input' };
    });
  }

  /** Sends every answer held for the thread as one message (§6.6). */
  sendHeldInboxAnswers(conversationId: string): Promise<void> {
    const delivery = this.inboxDelivery;
    if (!delivery) return Promise.resolve();
    return delivery.sendHeld(conversationId).catch((error: unknown) => {
      this.recordDebugLog({ error, event: 'inbox.deliveryFailed', level: 'warn', scope: 'plugin' });
    });
  }

  /**
   * Sends what is held for the thread once nothing of it is open any more: its
   * last item was answered, dismissed or withdrawn (§6.6).
   */
  sendHeldInboxAnswersIfAllAnswered(conversationId: string, excludingItemId?: string): Promise<void> {
    const delivery = this.inboxDelivery;
    if (!delivery) return Promise.resolve();
    return delivery.sendHeldIfAllAnswered(conversationId, excludingItemId).catch((error: unknown) => {
      this.recordDebugLog({ error, event: 'inbox.deliveryFailed', level: 'warn', scope: 'plugin' });
    });
  }

  private async deliverWaitingInboxAnswers(): Promise<void> {
    try {
      await this.whenChatViewsReady();
      await this.inboxDelivery?.deliverWaiting();
    } catch (error) {
      this.recordDebugLog({ error, event: 'inbox.deliveryFailed', level: 'warn', scope: 'plugin' });
    }
  }

  /** Resolves once every open chat view has brought back the tabs it had. */
  async whenChatViewsReady(): Promise<void> {
    await Promise.all(this.getAllViews().map(view => view.whenRestored()));
  }

  /**
   * Loads each chat view Obsidian deferred, without showing it, and waits for
   * every chat view to bring back its tabs. A view in the background stays
   * deferred until it is shown, and until then its tabs are not open anywhere:
   * inbox delivery loads them before it resumes a conversation, which may be
   * one of them (`docs/inbox-design.md` §2, §6.2).
   */
  async loadChatViews(): Promise<void> {
    const leaves = this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE);
    await Promise.all(leaves.map(leaf => (leaf.isDeferred ? leaf.loadIfDeferred() : Promise.resolve())));
    await this.whenChatViewsReady();
  }

  private isInboxViewVisible(): boolean {
    return this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE_INBOX)
      .some(leaf => leaf.view.containerEl.isShown());
  }

  private inboxDeliveryHost(): InboxDeliveryHost {
    const inbox = (): InboxBackend | null => this.inbox;
    return {
      get inbox() { return inbox(); },
      getAllViews: () => this.getAllViews(),
      findConversationAcrossViews: id => this.findConversationAcrossViews(id),
      getConversationById: id => this.getConversationById(id),
      getHistoryHydration: id => this.getHistoryHydration(id),
      activateView: () => this.activateView(),
      whenChatViewsReady: () => this.whenChatViewsReady(),
      loadChatViews: () => this.loadChatViews(),
      isProviderEnabled: providerId => providerCatalog().isEnabled(this.settings, providerId),
      reportError: (id, kind, error) => {
        this.recordDebugLog({ data: { id, kind }, error, event: 'inbox.deliveryError', level: 'warn', scope: 'plugin' });
      },
      onPausedQueueChange: () => this.refreshInboxViews(),
    };
  }

  /** The person has read the report of set-aside and unreadable inbox files. */
  dismissInboxProblems(): void {
    this.inboxProblems = [];
    this.refreshInboxViews();
  }

  private readonly backgroundWork = new Map<string, BackgroundWork>();

  /** How much work a conversation still has going after its turn ended; a count of 0 where none. */
  getBackgroundWork(conversationId: string | null | undefined): BackgroundWork {
    return (conversationId ? this.backgroundWork.get(conversationId) : undefined) ?? NO_BACKGROUND_WORK;
  }

  /** `answering`: part of the count is a turn the agent is writing on its own (see `reportBackgroundWork`). */
  setBackgroundWork(conversationId: string, count: number, answering = false): void {
    if (count > 0) this.backgroundWork.set(conversationId, { count, answering });
    else this.backgroundWork.delete(conversationId);
    for (const view of this.getAllViews()) {
      view.getTabManager()?.backgroundWorkChanged(conversationId, count, answering);
    }
  }

  /** A conversation was given an answer by a turn nobody sent; its tab, if open, has finished. */
  backgroundTurnSaved(conversationId: string): void {
    for (const view of this.getAllViews()) {
      view.getTabManager()?.backgroundTurnSaved(conversationId);
    }
  }

  /** Redraws the list of chats wherever it is open. */
  refreshThreadsViews(): void {
    for (const leaf of this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE_THREADS)) {
      if (isThreadsView(leaf.view)) leaf.view.refresh();
    }
    // A tab that took another conversation may now be waiting on the person, or
    // no longer: the waiting line follows the same signal the list of threads does.
    for (const view of this.getAllViews()) view.refreshInboxCount();
  }

  private getLeafForPlacement(placement: ChatViewPlacement): WorkspaceLeaf | null {
    const { workspace } = this.app;
    switch (placement) {
      case 'main-tab':
        return workspace.getLeaf('tab');
      case 'left-sidebar':
        return workspace.getLeftLeaf(false);
      case 'right-sidebar':
        return workspace.getRightLeaf(false);
    }
  }

  private canCreateNewTab(): boolean {
    const hasGrimoireLeaf = this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE).length > 0;
    const view = this.getView();
    const tabManager = view?.getTabManager();

    if (tabManager) {
      return tabManager.canCreateTab();
    }

    if (hasGrimoireLeaf) {
      return false;
    }

    return this.getLastKnownSelectedScopeTabCount() < this.getMaxTabsLimit();
  }

  private async ensureViewOpen(): Promise<GrimoireView | null> {
    const existingView = this.getView();
    if (existingView) {
      return existingView;
    }

    await this.activateView();
    return this.getView();
  }

  private async openNewTab(): Promise<void> {
    if (this.pendingStartup()) await this.whenStartupViewRestored();
    const existingView = this.getView();
    if (existingView) {
      await existingView.createNewTab();
      return;
    }

    const restoredTabCount = this.getLastKnownOpenTabCount();
    const view = await this.ensureViewOpen();
    if (!view) {
      return;
    }

    // A cold-open view creates its initial tab during restore. Avoid stacking
    // an extra blank tab on top when there was no prior layout to restore.
    if (restoredTabCount === 0) {
      return;
    }

    await view.createNewTab();
  }

  async loadSettings() {
    this.storage = new SharedStorageService(this);
    const { grimoire } = await this.storage.initialize();
    this.lastKnownTabManagerState = await this.storage.getTabManagerState();

    this.settings = {
      ...DEFAULT_GRIMOIRE_SETTINGS,
      ...grimoire,
    };
    await this.hydrateClaudeCodeProjectSettingsSnapshot();
    this.debugLogService = new DebugLogService(
      this.storage.getAdapter(),
      () => this.settings?.debugLoggingEnabled === true,
    );
    this.recordDebugLog({
      data: {
        debugLoggingEnabled: this.settings.debugLoggingEnabled === true,
      },
      event: 'settings.loaded',
      level: 'info',
      scope: 'plugin',
    });

    // Plan mode is ephemeral — normalize back to normal on load so the app
    // doesn't start stuck in plan mode after a restart (prePlanPermissionMode is lost)
    if (this.settings.permissionMode === 'plan') {
      this.settings.permissionMode = 'normal';
    }
    if (
      this.settings.savedProviderPermissionMode
      && typeof this.settings.savedProviderPermissionMode === 'object'
      && !Array.isArray(this.settings.savedProviderPermissionMode)
    ) {
      for (const [providerId, mode] of Object.entries(this.settings.savedProviderPermissionMode)) {
        if (mode === 'plan') {
          this.settings.savedProviderPermissionMode[providerId] = 'normal';
        }
      }
    }
    const opencodeConfig = this.settings.providerConfigs?.opencode;
    if (
      opencodeConfig
      && typeof opencodeConfig === 'object'
      && !Array.isArray(opencodeConfig)
      && opencodeConfig.selectedMode === OPENCODE_PLAN_MODE_ID
    ) {
      opencodeConfig.selectedMode = OPENCODE_SAFE_MODE_ID;
    }

    const didNormalizeProviderSelection = ProviderSettingsCoordinator.normalizeProviderSelection(
      this.settings,
    );
    const didNormalizeModelVariants = this.normalizeModelVariantSettings();

    const openConversationIds = new Set(
      this.lastKnownTabManagerState?.openTabs.flatMap(tab => tab.conversationId ? [tab.conversationId] : []) ?? [],
    );
    const listing = await this.storage.sessions.listConversations(openConversationIds);
    this.unloadedConversations = listing.unloaded ?? new Map<string, ConversationMeta>();
    this.unreadableConversations = listing.unreadable;
    // The same projection the execution path applies to the one conversation a
    // turn is running on. Two copies of it means a conversation means one thing
    // to a tab and another to the turn inside it.
    this.conversations = listing.metadata.map(meta => (
      this.storage.sessions.toConversation(meta, DEFAULT_CHAT_PROVIDER_ID)
    )).sort(
      (a, b) => (b.lastResponseAt ?? this.unloadedConversations.get(b.id)?.lastResponseAt ?? b.updatedAt)
        - (a.lastResponseAt ?? this.unloadedConversations.get(a.id)?.lastResponseAt ?? a.updatedAt)
    );
    setLocale(this.settings.locale as Locale);

    const backfilledConversations = this.backfillConversationResponseTimestamps();

    const { changed, invalidatedConversations } = this.reconcileModelWithEnvironment();

    ProviderSettingsCoordinator.projectActiveProviderState(
      this.settings,
    );

    if (changed || didNormalizeModelVariants || didNormalizeProviderSelection) {
      await this.saveSettings();
    }

    // Two different repairs, and each writes only what it repaired: the backfill
    // sets a timestamp, and an invalidation clears the session binding. A whole
    // conversation written here would take a message appended in another window
    // with it.
    for (const conv of backfilledConversations) {
      await this.storage.sessions.updateMetadata(conv, ['lastResponseAt']);
    }
    for (const conv of invalidatedConversations) {
      await this.storage.sessions.updateMetadata(conv, SESSION_INVALIDATION_FIELDS);
    }
  }

  private async hydrateClaudeCodeProjectSettingsSnapshot(): Promise<void> {
    try {
      updateClaudeProviderSettings(
        this.settings,
        {
          projectSettingsSnapshot: await readClaudeCodeSettingsSnapshot(
            this.settings, this.storage.getAdapter(), getVaultPath(this.app),
          ),
        },
      );
    } catch {
      updateClaudeProviderSettings(
        this.settings,
        { projectSettingsSnapshot: snapshotClaudeCodeSettings({ includeUserSettings: false }) },
      );
    }
  }

  private backfillConversationResponseTimestamps(conversations: readonly Conversation[] = this.conversations): Conversation[] {
    const updated: Conversation[] = [];
    for (const conv of conversations) {
      if (conv.lastResponseAt != null) continue;
      if (!conv.messages || conv.messages.length === 0) continue;

      for (let i = conv.messages.length - 1; i >= 0; i--) {
        const msg = conv.messages[i];
        if (msg.role === 'assistant') {
          conv.lastResponseAt = msg.timestamp;
          updated.push(conv);
          break;
        }
      }
    }
    return updated;
  }

  normalizeModelVariantSettings(): boolean {
    return ProviderSettingsCoordinator.normalizeAllModelVariants(
      this.settings,
    );
  }

  private savedContextLimits = '';

  async saveSettings() {
    ProviderSettingsCoordinator.normalizeProviderSelection(
      this.settings,
    );
    ProviderSettingsCoordinator.persistProjectedProviderState(
      this.settings,
    );

    await this.storage.saveGrimoireSettings(this.settings);
    const contextLimits = JSON.stringify(this.settings.customContextLimits ?? {});
    if (contextLimits !== this.savedContextLimits) {
      this.savedContextLimits = contextLimits;
      await Promise.all(this.getAllViews().map(view => view.refreshContextUsage()));
    }
    this.recordDebugLog({
      data: {
        debugLoggingEnabled: this.settings.debugLoggingEnabled === true,
        settingsProvider: this.settings.settingsProvider,
      },
      event: 'settings.saved',
      level: 'debug',
      scope: 'settings',
    });
  }

  /** Updates and persists environment variables, restarting processes to apply changes. */
  async applyEnvironmentVariables(scope: EnvironmentScope, envText: string): Promise<void> {
    await this.applyEnvironmentVariablesBatch([{ scope, envText }]);
  }

  async applyEnvironmentVariablesBatch(
    updates: Array<{ scope: EnvironmentScope; envText: string }>,
  ): Promise<void> {
    const settingsBag = this.settings as unknown as Record<string, unknown>;
    const nextEnvironmentByScope = new Map<EnvironmentScope, string>();
    for (const update of updates) {
      nextEnvironmentByScope.set(update.scope, update.envText);
    }

    const changedScopes: EnvironmentScope[] = [];
    for (const [scope, envText] of nextEnvironmentByScope) {
      const currentValue = getScopedEnvironmentVariables(settingsBag, scope);
      if (currentValue !== envText) {
        changedScopes.push(scope);
      }
      setEnvironmentVariablesForScope(settingsBag, scope, envText);
    }

    if (changedScopes.length === 0) {
      await this.saveSettings();
      return;
    }

    const affectedProviderIds = this.getAffectedEnvironmentProviders(changedScopes);
    ProviderSettingsCoordinator.handleEnvironmentChange(settingsBag, affectedProviderIds);
    const { changed, invalidatedConversations } = this.reconcileModelWithEnvironment(affectedProviderIds);
    await this.saveSettings();

    if (invalidatedConversations.length > 0) {
      for (const conv of invalidatedConversations) {
        await this.storage.sessions.updateMetadata(conv, SESSION_INVALIDATION_FIELDS);
      }
    }

    const view = this.getView();
    const tabManager = view?.getTabManager();

    if (tabManager) {
      const affectedTabs = tabManager.getAllTabs().filter((tab) => (
        affectedProviderIds.includes(tab.providerId ?? DEFAULT_CHAT_PROVIDER_ID)
      ));
      const syncTabRuntimeState = (tab: (typeof affectedTabs)[number]): void => {
        if (!tab.service || !tab.serviceInitialized) {
          return;
        }

        const conversation = tab.conversationId
          ? this.getConversationSync(tab.conversationId)
          : null;

        tab.service.syncConversationState(conversation);
      };

      for (const tab of affectedTabs) {
        if (tab.state.isStreaming) {
          tab.controllers.inputController?.cancelStreaming();
        }
      }

      let failedTabs = 0;
      if (changed) {
        for (const tab of affectedTabs) {
          if (!tab.service || !tab.serviceInitialized) {
            continue;
          }
          try {
            syncTabRuntimeState(tab);
            tab.service.resetSession();
            await tab.service.ensureReady();
          } catch {
            failedTabs++;
          }
        }
      } else {
        for (const tab of affectedTabs) {
          if (!tab.service || !tab.serviceInitialized) {
            continue;
          }
          try {
            syncTabRuntimeState(tab);
            await tab.service.ensureReady({ force: true });
          } catch {
            failedTabs++;
          }
        }
      }
      if (failedTabs > 0) {
        new Notice(t('plugin.environmentRestartFailed', { count: failedTabs }));
      }
    }

    for (const openView of this.getAllViews()) {
      openView.invalidateProviderCommandCaches(affectedProviderIds);
      openView.refreshModelSelector();
    }

    const noticeText = changed
      ? t('plugin.environmentAppliedRebuild')
      : t('plugin.environmentApplied');
    new Notice(noticeText);
  }

  /** Returns the runtime environment variables (fixed at plugin load). */
  getActiveEnvironmentVariables(
    providerId: ProviderId = resolveSettingsProviderId(
      this.settings,
    ),
  ): string {
    if (providerId === 'claude') {
      return getClaudeRuntimeEnvironmentText(
        this.settings,
      );
    }

    return getRuntimeEnvironmentText(
      this.settings,
      providerId,
    );
  }

  getEnvironmentVariablesForScope(scope: EnvironmentScope): string {
    return getScopedEnvironmentVariables(
      this.settings,
      scope,
    );
  }

  /**
   * Runs one shell command on the kernel.
   *
   * The bang-bash surface's only way to reach a process. It used to hold its
   * own `child_process` handle inside the chat feature, which meant a command
   * still running at unload had nobody to stop it.
   */
  async runShellCommand(invocation: LocalShellInvocation): Promise<LocalShellCommandOutcome> {
    const shell = this.applicationRuntime?.localShell;
    if (!shell) {
      throw new Error('Shell execution is not available.');
    }
    return shell.run(invocation);
  }

  getResolvedProviderCliPath(providerId: ProviderId): string | null {
    // A declaration, not a workspace service: the CLI path is what a workspace
    // is created *with*, so it has to be answerable before one exists — which
    // is exactly when this is asked, at launch.
    return providerCatalog().declarations(providerId).cli?.resolve(this.settings) ?? null;
  }

  private reconcileModelWithEnvironment(
    providerIds: readonly ProviderId[] = providerCatalog().ids(),
  ): {
    changed: boolean;
    invalidatedConversations: Conversation[];
  } {
    return ProviderSettingsCoordinator.reconcileProviders(
      this.settings,
      this.conversations,
      providerIds,
    );
  }

  private getAffectedEnvironmentProviders(scopes: EnvironmentScope[]): ProviderId[] {
    const registeredProviderIds = new Set(providerCatalog().ids());
    const affectedProviderIds = new Set<ProviderId>();

    for (const scope of scopes) {
      if (scope === 'shared') {
        for (const providerId of registeredProviderIds) {
          affectedProviderIds.add(providerId);
        }
        continue;
      }

      const providerId = scope.slice('provider:'.length);
      if (registeredProviderIds.has(providerId)) {
        affectedProviderIds.add(providerId);
      }
    }

    return Array.from(affectedProviderIds);
  }

  private generateConversationId(): string {
    return `conv-${Date.now()}-${Math.random().toString(36).substring(2, 11)}`;
  }

  private generateDefaultTitle(): string {
    const now = new Date();
    return now.toLocaleString(undefined, {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  }

  private getConversationPreview(conv: Conversation): string {
    const firstUserMsg = conv.messages.find(m => m.role === 'user');
    if (!firstUserMsg) {
      return 'New conversation';
    }
    return firstUserMsg.content.substring(0, 50) + (firstUserMsg.content.length > 50 ? '...' : '');
  }

  private async loadSdkMessagesForConversation(conversation: Conversation): Promise<void> {
    const transcripts = (
      await this.getApplicationRuntimeOrNull()?.workspaceFor(conversation.providerId)
    )?.transcripts;
    // `absent`, not an error: a provider whose workspace this build does not
    // compose has no transcript to load, which reads the same as a conversation
    // whose provider never stored one.
    const hydration = await transcripts?.hydrate(conversation, getVaultPath(this.app))
      ?? { outcome: 'absent' as const };
    // Kept per conversation rather than returned, because the callers that open
    // one — `switchConversation`, `getConversationById` — hand back the
    // conversation itself and the surface asks separately. What it is for is a
    // conversation whose transcript could not be loaded: without this it looks
    // exactly like a conversation with nothing in it.
    this.historyHydration.set(conversation.id, hydration);
    // Attachment bytes are left out of metadata, so they come back here rather
    // than for every conversation in the vault at startup.
    await hydrateImageAttachments(conversation.messages, this.storage.attachments);
    applyVaultSearchContextsToMessages(
      conversation.messages,
      conversation.vaultSearchContexts,
    );
    applyAssistantResponseMetadataToMessages(
      conversation.messages,
      conversation.assistantResponseMetadata,
    );
  }

  async createConversation(options?: {
    /** The id a chat must have, where something outside names it. Taken, the chat gets another. */
    id?: string;
    providerId?: ProviderId;
    sessionId?: string;
    model?: string;
    reasoning?: string;
    /** Omitted: the selected project. `null`: no project. */
    projectId?: string | null;
  }): Promise<Conversation> {
    const providerId = options?.providerId ?? DEFAULT_CHAT_PROVIDER_ID;
    const sessionId = options?.sessionId;
    const projectId = options?.projectId !== undefined
      ? options.projectId
      : getActiveProject(this.settings.contextEngine)?.id;
    const build = (id: string): Conversation => ({
      id,
      providerId,
      ...(projectId ? { projectId } : {}),
      title: this.generateDefaultTitle(),
      createdAt: Date.now(),
      updatedAt: Date.now(),
      sessionId: sessionId ?? null,
      model: options?.model,
      ...(options?.reasoning ? { reasoning: options.reasoning } : {}),
      messages: [],
    });

    /*
     * A conversation created from a live session is keyed by that session id,
     * which is how its transcript is found again. When the vault already holds
     * one under that id, the new chat takes an id of its own and keeps the
     * session in its `sessionId` field, so resume still works and the existing
     * conversation is left alone. Written as a refusal and a retry rather than
     * a lookup first: the store serializes per id, and a check-then-write can
     * lose the race with another window.
     *
     * A conversation can also hold that session without being *named* by it -
     * an id of its own in `id`, the session in `sessionId` - and the refusal
     * above cannot see that, because no record under that id exists. That is
     * how one Codex chat came to be stored twice, ten messages and all, one
     * millisecond after its own turn ended. The claim is checked here, against
     * the list in memory: the id it produces is new, so nothing is read back
     * and there is no race to lose.
     */
    const claimedByAnother = isSessionClaimed(this.conversations, sessionId);
    if (claimedByAnother) {
      this.recordDebugLog({
        data: { providerId, sessionId },
        event: 'conversation.create.sessionClaimed',
        level: 'warn',
        scope: 'plugin',
      });
    }
    let conversation = build(
      options?.id ?? (sessionId && !claimedByAnother ? sessionId : this.generateConversationId()),
    );
    try {
      await this.storage.sessions.createMetadata(
        this.storage.sessions.toSessionMetadata(conversation)
      );
    } catch (error) {
      if (!(error instanceof ConversationAlreadyExistsError)) {
        throw error;
      }
      this.recordDebugLog({
        data: { conversationId: conversation.id },
        event: 'conversation.create.collision',
        level: 'warn',
        scope: 'plugin',
      });
      conversation = build(this.generateConversationId());
      await this.storage.sessions.createMetadata(
        this.storage.sessions.toSessionMetadata(conversation)
      );
    }

    // After the write, so a refused id never reaches the in-memory list.
    this.conversations.unshift(conversation);

    return conversation;
  }

  async switchConversation(id: string): Promise<Conversation | null> {
    return this.getConversationById(id);
  }

  async deleteConversation(id: string): Promise<void> {
    await this.loadStoredConversation(id);
    const index = this.conversations.findIndex(c => c.id === id);
    if (index === -1) return;

    const conversation = this.conversations[index];
    this.conversations.splice(index, 1);
    this.unloadedConversations.delete(id);

    const transcripts = (
      await this.getApplicationRuntimeOrNull()?.workspaceFor(conversation.providerId)
    )?.transcripts;
    await transcripts?.deleteSession(conversation, getVaultPath(this.app));

    await this.storage.sessions.deleteMetadata(id);
    this.historyHydration.delete(id);
    // Shared attachment bytes may still belong to a draft, a queued turn, or a
    // conversation this build cannot read. Deletion has no complete root set
    // for garbage collection, so retain the bytes rather than risk data loss.

    for (const view of this.getAllViews()) {
      const tabManager = view.getTabManager();
      if (!tabManager) continue;

      for (const tab of tabManager.getAllTabs()) {
        if (tab.conversationId === id) {
          tab.controllers.inputController?.cancelStreaming();
          await tab.controllers.conversationController?.createNew({ force: true });
        }
      }
    }

    await this.orphanInboxItems(id);
    await this.deleteConversationControlRecords(id);
    if (this.hasCore()) {
      void this.retiredCoreThreads.retire(coreThreadId({ kind: 'conversation', ownerId: id }));
    }
  }

  private readonly retiredCoreThreads = new RetiredCoreThreads({
    files: () => this.storage.getAdapter(),
    tellCore: async threadId => (await this.connectCore()).retireThread(threadId, 'deleted'),
  });

  /**
   * Resolves the wordstation adapter token from Obsidian SecretStorage (with
   * `WORDSTATION_ADAPTER_TOKEN` env fallback). Never stored in vault settings.
   */
  getWordstationToken(): string {
    return this.createWordstationTokenStore().getToken();
  }

  /** Whether the person has paired this device with the configured server. */
  isWordstationPaired(): boolean {
    return this.createWordstationHumanSessionStore().getToken(this.wordstationBaseUrl()) !== '';
  }

  /** Exchanges a one-time connection code for this device's credentials. */
  pairWordstation(code: string): Promise<WordstationPairResult> {
    return this.createWordstationHumanSessionStore()
      .pair(this.wordstationBaseUrl(), code, `Grimoire (${this.app.vault.getName()})`);
  }

  unpairWordstation(): Promise<void> {
    return this.createWordstationHumanSessionStore().unpair();
  }

  private wordstationBaseUrl(): string {
    return this.settings.wordstationUrl || DEFAULT_WORDSTATION_URL;
  }

  private createWordstationHumanSessionStore(): WordstationHumanSessionStore {
    return new WordstationHumanSessionStore(this.app.secretStorage ?? null);
  }

  private createWordstationTokenStore(): WordstationTokenStore {
    return new WordstationTokenStore({
      secretStorage: this.app.secretStorage ?? null,
    });
  }

  /**
   * Tests connectivity and authentication against the configured wordstation server.
   * Does not modify settings or switch backends.
   */
  async testWordstationConnection(overrides?: {
    readonly baseUrl?: string;
    readonly token?: string;
  }): Promise<WordstationConnectionTestResult> {
    const baseUrl = (overrides?.baseUrl ?? this.settings.wordstationUrl ?? DEFAULT_WORDSTATION_URL).trim()
      || DEFAULT_WORDSTATION_URL;
    const token = overrides?.token ?? this.getWordstationToken();
    return testWordstationConnection({ baseUrl, token });
  }

  /**
   * Explicitly switches the human inbox backend back to the built-in local store.
   * Only called from user-initiated actions; never triggered automatically on disconnect.
   */
  async switchInboxBackendToLocal(): Promise<void> {
    this.settings.inboxBackend = 'local';
    await this.saveSettings();
    await this.reloadHumanInbox();
  }

  /**
   * Reloads the human inbox backend after settings change (e.g. switching
   * between `'local'` and `'wordstation'`, or updating server URL/token).
   */
  async reloadHumanInbox(): Promise<void> {
    this.inboxReloadGeneration += 1;
    const generation = this.inboxReloadGeneration;
    this.inboxDelivery?.dispose();
    this.inboxDelivery = null;
    this.inbox?.dispose?.();
    this.inbox = null;
    this.inboxProblems = [];
    await this.startHumanInbox(generation);
    if (generation === this.inboxReloadGeneration) {
      this.refreshInboxViews();
      void this.syncCoreWordstation();
    }
  }

  /**
   * Starts the configured human inbox backend (`'local'` vault files or
   * `'wordstation'` remote server). Reported, never thrown: the plugin works
   * without it.
   */
  private async startHumanInbox(generation = this.inboxReloadGeneration): Promise<void> {
    const adapter = this.storage.getAdapter();
    const durableStorage = new VaultDurableStorage(adapter);
    const useWordstation = this.settings.inboxBackend === 'wordstation';
    const hadCredential = useWordstation && !!this.getWordstationToken();
    const store: InboxBackend = useWordstation
      ? new WordstationInboxStore(durableStorage, {
        baseUrl: this.settings.wordstationUrl || DEFAULT_WORDSTATION_URL,
        token: this.getWordstationToken(),
        getHumanToken: () => this.createWordstationHumanSessionStore().getToken(this.wordstationBaseUrl()),
        vaultName: this.app.vault.getName(),
        vaultId: inboxVaultId(this.app),
        // Core names a thread by an id made from its conversation's.
        conversationIds: () => new Set(this.getConversationList().flatMap(({ id }) =>
          [id, coreThreadId({ kind: 'conversation', ownerId: id })])),
      })
      : new InboxStore(durableStorage);
    if (generation !== this.inboxReloadGeneration) {
      store.dispose?.();
      return;
    }
    this.inbox = store;
    let refused = false;
    store.onChange(() => {
      if (this.inbox !== store) return;
      // Seen once just after pairing and not reproduced: keep what tells the causes apart.
      const status = store.connectionStatus?.();
      if (status?.errorCode === 'UNAUTHORIZED' && !refused) {
        this.recordDebugLog({
          data: {
            credentialAtStart: hadCredential,
            credentialNow: !!this.getWordstationToken(),
            paired: !!this.isWordstationPaired?.(),
            reload: generation,
          },
          event: 'inbox.unauthorized',
          level: 'warn',
          scope: 'plugin',
        });
      }
      refused = status?.errorCode === 'UNAUTHORIZED';
      this.refreshInboxViews();
    });
    store.onRegistered(item => {
      if (this.inbox !== store) return;
      noticeNewInboxItem({
        settings: this.settings,
        isInboxViewVisible: () => this.isInboxViewVisible(),
        notify: text => { new Notice(text); },
      }, item);
    });
    this.inboxDelivery = new InboxDeliverer(this.inboxDeliveryHost());
    store.onDeliveryReady?.(itemId => {
      if (this.inbox === store) {
        void this.deliverInboxItem(itemId);
      }
    });
    try {
      if (!useWordstation) {
        const quarantined = await quarantineEmptyInboxRecords(adapter);
        if (generation !== this.inboxReloadGeneration) {
          store.dispose?.();
          return;
        }
        this.inboxProblems = quarantined.map(path => ({ path, reason: 'quarantined' as const }));
        if (quarantined.length > 0) {
          this.recordDebugLog({
            data: { count: quarantined.length },
            event: 'inbox.quarantined',
            level: 'warn',
            scope: 'plugin',
          });
        }
      } else {
        this.inboxProblems = [];
      }
      await store.load();
      if (generation !== this.inboxReloadGeneration) {
        store.dispose?.();
        return;
      }
      const removed = await store.sweep();
      if (generation !== this.inboxReloadGeneration) {
        store.dispose?.();
        return;
      }
      const unreadable = store.unreadable();
      this.inboxProblems = [
        ...this.inboxProblems,
        ...unreadable.map(record => ({ path: record.path, reason: record.reason })),
      ];
      if (removed.length > 0 || unreadable.length > 0) {
        this.recordDebugLog({
          data: { removed: removed.length, unreadable: unreadable.map(record => record.path) },
          event: 'inbox.loaded',
          level: unreadable.length > 0 ? 'warn' : 'info',
          scope: 'plugin',
        });
      }
    } catch (error) {
      this.recordDebugLog({ error, event: 'inbox.loadFailed', level: 'warn', scope: 'plugin' });
    }
  }

  /** A deleted conversation's open inbox items can no longer be answered to it (§3.6). */
  private async orphanInboxItems(conversationId: string): Promise<void> {
    try {
      await this.inbox?.orphanConversation(conversationId);
    } catch (error) {
      this.recordDebugLog({ error, event: 'inbox.orphanFailed', level: 'warn', scope: 'plugin' });
    }
  }

  /**
   * Removes what the execution kernel recorded about a conversation (D4).
   *
   * Last, and after the tabs holding it have been moved off it. The waiting is
   * the registry's: cancelling a tab's turn is fire-and-forget and its disposal
   * is a void call on a queue, so a caller can only ask — `deleteOwnedRecords`
   * cancels and disposes what the conversation owns before removing anything.
   * Retention is tied to the conversation's lifetime and to nothing else — no
   * clock expires a run record — so this is the only thing that removes one.
   *
   * Reported rather than thrown: a conversation the user deleted is gone from
   * the vault either way, and a failure here must not leave them looking at a
   * chat that would not delete.
   */
  private async deleteConversationControlRecords(id: string): Promise<void> {
    if (!this.applicationRuntime) {
      return;
    }
    const owner = { kind: 'conversation' as const, ownerId: id };
    try {
      await this.applicationRuntime.kernel.registry.deleteOwnedRecords(owner);
    } catch (error) {
      this.recordDebugLog({
        error,
        event: 'execution.control.deleteFailed',
        level: 'warn',
        scope: 'plugin',
      });
    }
    // **Its own call, because the two stores are two domains.** The registry
    // removes sessions, runs, interactions and reconciliations and knows
    // nothing about agents, which is right; D3 keeps an agent's records until
    // its owning conversation is deleted, and this is the deletion. Attempted
    // even when the first failed: they are separate stores, and leaving one
    // full because the other would not empty helps nobody.
    try {
      await this.applicationRuntime.agents.deleteOwnedRecords(
        owner,
        `tx-${randomUUID().replaceAll('-', '')}`,
      );
    } catch (error) {
      this.recordDebugLog({
        error,
        event: 'agents.control.deleteFailed',
        level: 'warn',
        scope: 'plugin',
      });
    }
  }

  /**
   * @param titleSource Who wrote this title. Omitted leaves the recorded source
   * alone, which is what a rename with nothing to say about provenance means —
   * a fork, a duplicate, a restore.
   */
  async renameConversation(id: string, title: string, titleSource?: TitleSource): Promise<void> {
    const conversation = await this.loadStoredConversation(id);
    if (!conversation) return;

    conversation.title = title.trim() || this.generateDefaultTitle();
    conversation.updatedAt = Date.now();
    if (titleSource) conversation.titleSource = titleSource;

    // The title and nothing else. A rename that landed mid-stream used to write
    // the whole conversation this window was holding, which put back the
    // messages it had before the stream started.
    await this.storage.sessions.updateMetadata(
      conversation,
      titleSource ? ['title', 'titleSource'] : ['title'],
    );

    for (const view of this.getAllViews()) {
      view.getTabManager()?.notifyConversationRenamed?.(id, conversation.title);
    }
  }

  /**
   * Takes into memory a provider session a turn has just stored. A conversation
   * not loaded yet reads it from the vault when it is.
   */
  adoptSessionBinding(
    id: string,
    binding: Pick<Conversation, 'sessionId' | 'providerState'>,
  ): void {
    const conversation = this.getConversationSync(id);
    if (conversation) Object.assign(conversation, binding);
  }

  async updateConversation(id: string, updates: Partial<Conversation>): Promise<void> {
    const conversation = await this.loadStoredConversation(id);
    if (!conversation) return;

    // providerId is immutable — strip it from updates to prevent accidental mutation
    const safeUpdates = { ...updates };
    delete safeUpdates.providerId;
    delete safeUpdates.projectId;
    Object.assign(conversation, safeUpdates, { updatedAt: Date.now() });
    conversation.vaultSearchContexts = collectVaultSearchContexts(conversation.messages);
    conversation.assistantResponseMetadata = collectAssistantResponseMetadata(conversation.messages);

    // **What this caller actually set**, not everything it happens to hold. The
    // callers already speak in deltas — a status, a model, a message list — and
    // this is where that was being thrown away.
    await this.storage.sessions.updateMetadata(
      conversation,
      conversationMetadataFields(safeUpdates),
    );
  }

  /**
   * What happened the last time this conversation's history was loaded.
   *
   * `undefined` before it has been opened. The surface reads this to say why a
   * transcript is short or empty, which the provider knew and nobody carried.
   */
  getHistoryHydration(conversationId: string): ProviderHistoryHydration | undefined {
    return this.historyHydration.get(conversationId);
  }

  async getConversationById(id: string): Promise<Conversation | null> {
    const conversation = await this.loadStoredConversation(id);

    if (conversation) {
      await this.loadSdkMessagesForConversation(conversation);
    }

    return conversation;
  }

  private async loadStoredConversation(id: string): Promise<Conversation | null> {
    const conversation = this.conversations.find(c => c.id === id) ?? null;
    if (!conversation || !this.unloadedConversations.has(id)) return conversation;
    const existing = this.conversationLoads.get(id);
    if (existing) return existing;
    const pending = (async () => {
      const record = await this.storage.sessions.records.read(id);
      if (record.kind !== 'present') return null;
      const loaded = this.storage.sessions.toConversation(record.metadata, DEFAULT_CHAT_PROVIDER_ID);
      this.backfillConversationResponseTimestamps([loaded]);
      Object.assign(conversation, loaded);
      this.unloadedConversations.delete(id);
      return conversation;
    })();
    this.conversationLoads.set(id, pending);
    try {
      return await pending;
    } finally {
      this.conversationLoads.delete(id);
    }
  }

  getConversationSync(id: string): Conversation | null {
    if (this.unloadedConversations.has(id)) return null;
    return this.conversations.find(c => c.id === id) || null;
  }

  hasConversationUserMessage(id: string): boolean {
    return this.unloadedConversations.get(id)?.hasUserMessage
      ?? this.getConversationSync(id)?.messages.some(message => message.role === 'user')
      ?? false;
  }

  findEmptyConversation(): Conversation | null {
    return this.conversations.find(c => !this.unloadedConversations.has(c.id) && c.messages.length === 0) || null;
  }

  /**
   * Conversations the vault holds and this build cannot read.
   *
   * Answered separately from `getConversationList`, because they have no title,
   * no messages and no provider: folding them into that list would make every
   * consumer of it — tab titles, search, delete-all — guard against a
   * conversation that cannot be opened.
   */
  getUnreadableConversations(): readonly UnreadableConversation[] {
    return this.unreadableConversations;
  }

  getConversationList(): ConversationMeta[] {
    return this.conversations.map(c => ({
      id: c.id,
      providerId: c.providerId,
      projectId: c.projectId,
      title: c.title,
      createdAt: c.createdAt,
      updatedAt: c.updatedAt,
      lastResponseAt: c.lastResponseAt ?? this.unloadedConversations.get(c.id)?.lastResponseAt,
      messageCount: this.unloadedConversations.get(c.id)?.messageCount ?? c.messages.length,
      hasUserMessage: this.unloadedConversations.get(c.id)?.hasUserMessage ?? c.messages.some(message => message.role === 'user'),
      preview: this.unloadedConversations.get(c.id)?.preview ?? this.getConversationPreview(c),
      modelLabel: this.getConversationModelLabel(c),
      sourceCount: this.unloadedConversations.get(c.id)?.sourceCount ?? this.getConversationSourceCount(c),
      usagePercentage: c.usage?.percentage,
      titleGenerationStatus: c.titleGenerationStatus,
      titleSource: c.titleSource,
    }));
  }

  /**
   * Titles only. Callers that just need uniqueness would otherwise pay for the
   * preview, model label and source count of every conversation.
   */
  getConversationTitles(): string[] {
    return this.conversations.map(c => c.title);
  }

  /**
   * Saves the tab state every chat view restores from. There is one, so it
   * keeps the tabs of the other open views as well: a view that restored after
   * another left out the conversations that one holds (a conversation is
   * mounted once, `docs/inbox-design.md` §2), and saving only its own tabs
   * would drop them at the next start.
   *
   * While the plugin unloads it also keeps the tabs of views that already
   * closed: their close is the plugin stopping, and the next start restores
   * them. A view the user closes while the plugin runs drops its tabs.
   */
  async persistTabManagerState(state: AppTabManagerState): Promise<void> {
    const merged = this.withTabsOfOtherViews(state);
    if (this.tabsKeptWhileUnloading) this.tabsKeptWhileUnloading = merged.openTabs;
    this.lastKnownTabManagerState = merged;
    await this.storage.setTabManagerState(merged);
  }

  private withTabsOfOtherViews(state: AppTabManagerState): AppTabManagerState {
    const tabIds = new Set(state.openTabs.map(tab => tab.tabId));
    const conversationIds = new Set(state.openTabs.flatMap(tab => tab.conversationId ? [tab.conversationId] : []));
    const others: AppTabManagerState['openTabs'] = [];
    const candidates = [
      ...this.getAllViews().flatMap(view => view.getTabManager()?.getPersistedState().openTabs ?? []),
      ...(this.tabsKeptWhileUnloading ?? []),
    ];
    for (const tab of candidates) {
      if (tabIds.has(tab.tabId) || (tab.conversationId && conversationIds.has(tab.conversationId))) continue;
      tabIds.add(tab.tabId);
      if (tab.conversationId) conversationIds.add(tab.conversationId);
      others.push(tab);
    }
    return others.length > 0 ? { ...state, openTabs: [...state.openTabs, ...others] } : state;
  }

  getView(): GrimoireView | null {
    const leaves = this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE);
    return leaves.map(leaf => leaf.view).find(isGrimoireView) ?? null;
  }

  getAllViews(): GrimoireView[] {
    const leaves = this.app.workspace.getLeavesOfType(VIEW_TYPE_GRIMOIRE);
    return leaves.map(leaf => leaf.view).filter(isGrimoireView);
  }

  /** The selection and the project list are global, so every view catches up. */
  refreshProjects(): void {
    for (const view of this.getAllViews()) {
      view.refreshProjects();
    }
  }

  findConversationAcrossViews(conversationId: string): { view: GrimoireView; tabId: string } | null {
    for (const view of this.getAllViews()) {
      const tabManager = view.getTabManager();
      if (!tabManager) continue;

      // Read as `TabManager.holdsConversation` reads it: the conversation the
      // tab's chat state holds, or the id a tab restored and not yet bound holds.
      // A tab still being mounted has no id to give; `TabManager.openConversation`
      // waits for it through `holdsConversation` and `whenMounted`.
      const tab = tabManager.getAllTabs().find(candidate => (
        (candidate.state.currentConversationId ?? candidate.conversationId) === conversationId
      ));
      if (tab) return { view, tabId: tab.id };
    }
    return null;
  }

  private getLastKnownOpenTabCount(): number {
    return this.lastKnownTabManagerState?.openTabs.length ?? 0;
  }

  /** The tab limit is per scope, and a view reopens on the selected one. */
  private getLastKnownSelectedScopeTabCount(): number {
    const settings = this.settings.contextEngine;
    const selected = getActiveProject(settings)?.id ?? null;
    return (this.lastKnownTabManagerState?.openTabs ?? []).filter(tab => {
      const projectId = tab.conversationId
        ? this.getConversationSync(tab.conversationId)?.projectId
        : tab.projectId;
      return resolveProjectScope(settings, projectId) === selected;
    }).length;
  }

  private getMaxTabsLimit(): number {
    return normalizeMaxTabs(this.settings.maxTabs);
  }

  private getConversationModelLabel(conversation: Conversation): string | undefined {
    const model = conversation.usage?.model?.trim();
    if (!model) {
      return providerCatalog().displayName(conversation.providerId);
    }

    const modelInfo = providerCatalog().declarations(conversation.providerId)
      .chatUI.models.options(this.settings)
      .find(option => option.value === model);
    return modelInfo?.label ?? formatHistoryModelFallbackLabel(model);
  }

  private getConversationSourceCount(conversation: Conversation): number | undefined {
    const sources = new Set<string>();

    if (conversation.currentNote) {
      sources.add(conversation.currentNote);
    }

    for (const path of conversation.externalContextPaths ?? []) {
      sources.add(path);
    }

    for (const message of conversation.messages) {
      const context = message.vaultSearchContext;
      if (!context) continue;
      for (const snippet of context.snippets) {
        sources.add(snippet.source.path);
      }
    }

    for (const entry of conversation.vaultSearchContexts ?? []) {
      for (const snippet of entry.context.snippets) {
        sources.add(snippet.source.path);
      }
    }

    return sources.size > 0 ? sources.size : undefined;
  }

}

/**
 * What an environment change clears when it invalidates a conversation.
 *
 * The reconcilers set exactly these two: the session is no longer resumable and
 * the provider's own state described a session that is gone. Everything else
 * the conversation holds is untouched, so nothing else is written.
 */
const SESSION_INVALIDATION_FIELDS: readonly ConversationMetadataField[] = [
  'sessionId',
  'providerState',
];

/**
 * The metadata fields an update actually set.
 *
 * Callers already pass deltas — `{ titleGenerationStatus }`, `{ model }`, the
 * stream's message list — and this is what keeps them deltas all the way to the
 * file. A key that is not a metadata field, or one this build does not persist,
 * is dropped rather than written.
 */
function conversationMetadataFields(
  updates: Partial<Conversation>,
): ConversationMetadataField[] {
  return CONVERSATION_METADATA_FIELDS.filter(field => field in updates);
}
