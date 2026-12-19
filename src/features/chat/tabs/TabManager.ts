import { Notice } from 'obsidian';

import {
  getActiveProject,
  getOpenProjects,
  getProjectLabel,
  resolveProjectScope,
  selectProjectScope,
} from '../../../core/context/projectScope';
import { getThreadRoleName, type ThreadRole } from '../../../core/context/threadRole';
import { truncateTitleOnWordBoundary } from '../../../core/prompt/titleLength';
import { getOpaqueProviderState } from '../../../core/providers/getOpaqueProviderState';
import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import type { ProviderCommandsPort } from '../../../core/providers/ProviderModule';
import type { ProviderWarmupMode } from '../../../core/providers/ProviderModule';
import { ProviderSettingsCoordinator } from '../../../core/providers/ProviderSettingsCoordinator';
import type {
  ProviderId,
} from '../../../core/providers/types';
import type { ExecutionChatRuntimeAdapter } from '../../../core/runtime/execution/ExecutionChatRuntimeAdapter';
import type { ChatMessage, Conversation, SlashCommand, TitleSource } from '../../../core/types';
import { t } from '../../../i18n/i18n';
import type GrimoirePlugin from '../../../main';
import type { BackgroundWork } from '../../../main';
import { chooseForkTarget } from '../../../shared/modals/ForkTargetModal';
import { revealWorkspaceLeaf } from '../../../utils/obsidianCompat';
import { notifyAfterTurnEnded, notifyParentOfFinishedChild } from '../roles/notifyParentThread';
import type { ThreadListItem } from '../ui/ThreadsPanel';
import { bindTabToConversation } from './bindTabToConversation';
import { getTabProviderId } from './providerResolution';
import {
  activateTab,
  createTab,
  deactivateTab,
  destroyTab,
  type ForkContext,
  getTabTitle,
  initializeTabControllers,
  initializeTabService,
  initializeTabUI,
  refreshRuntimeContextUI,
  setupServiceCallbacks,
  wireTabInputEvents,
} from './Tab';
import { resolveTabProjectionExecution } from './tabProjectionExecution';
import {
  type ClosedTabSnapshot,
  MAX_TAB_TITLE_LENGTH,
  normalizeMaxTabs,
  type PersistedTabManagerState,
  type PersistedTabState,
  type ProjectBarItem,
  type TabBarItem,
  type TabData,
  type TabId,
  type TabLifecycleState,
  type TabManagerCallbacks,
  type TabManagerInterface,
  type TabManagerViewHost,
} from './types';
import { WarmRuntimeLru } from './WarmRuntimeLru';

function isTabManagerViewHost(value: unknown): value is TabManagerViewHost {
  return !!value
    && typeof value === 'object'
    && 'getTabManager' in (value as Record<string, unknown>);
}

type CreateTabOptions = {
  activate?: boolean;
  bypassTabLimit?: boolean;
  draftModel?: string;
  draftSettings?: Record<string, unknown>;
  orchestratorMode?: boolean;
  /** For a blank tab. */
  role?: ThreadRole;
  /** For a blank tab. Omitted: the selected project. `null`: the whole vault. */
  projectId?: string | null;
  providerId?: ProviderId;
  titleOverride?: string | null;
  /**
   * Restore only: build the tab from the conversation's heading and leave its
   * projection unopened until the tab is bound (`TabData.projectionDeferred`).
   */
  deferProjection?: boolean;
  /** The draft is the tab's alone and is not saved as the person's choice. */
  keepSavedSettings?: boolean;
  /** Reasoning level of this thread alone, as the thread that started it asked. */
  reasoning?: string;
};

/** How a saved tab is mounted again: not shown, and kept whatever the tab limit now is. */
function restoredTabOptions(tabState: PersistedTabState, deferProjection: boolean): CreateTabOptions {
  return {
    activate: false,
    ...(deferProjection ? { deferProjection: true } : {}),
    // These tabs were all open, so a limit lowered since must not drop any.
    bypassTabLimit: true,
    ...(typeof tabState.draftModel === 'string' ? { draftModel: tabState.draftModel } : {}),
    ...(tabState.draftSettings ? { draftSettings: tabState.draftSettings } : {}),
    ...(tabState.titleOverride ? { titleOverride: tabState.titleOverride } : {}),
    ...(tabState.orchestratorMode === true ? { orchestratorMode: true } : {}),
    ...(tabState.role ? { role: tabState.role } : {}),
    projectId: tabState.projectId ?? null,
  };
}

function cloneValue<T>(value: T): T {
  if (typeof structuredClone === 'function') return structuredClone(value);
  return JSON.parse(JSON.stringify(value)) as T;
}

type OpenConversationOptions = {
  preferNewTab?: boolean;
  activate?: boolean;
};

type ProviderCommandCacheEntry = {
  commands: SlashCommand[];
  key: string;
};

type ProviderWarmupContext = {
  conversation: Conversation | null;
  externalContextPaths: string[];
  runtime: ExecutionChatRuntimeAdapter | null;
  /**
   * The tab, as the warm-up path reads it.
   *
   * Declared here now rather than borrowed from a provider contribution's
   * context type: that context was built for a policy nobody consulted, and
   * this is the only shape still using any of it.
   */
  tab: {
    conversationId: string | null;
    draftModel: string | null;
    lifecycleState: TabLifecycleState;
    providerId: ProviderId;
  };
  warmupMode: ProviderWarmupMode;
};

type ProviderCommandContext = ProviderWarmupContext & {
  cacheKey: string;
};

type ProviderCommandWarmupEntry = {
  key: string;
  promise: Promise<SlashCommand[]>;
};

export const MAX_WARM_PROVIDER_RUNTIMES = 5;

/**
 * TabManager coordinates multiple chat tabs.
 */
/**
 * How long a thread whose background work ended waits for the CLI to call it
 * back. The recall is a whole new model turn, so its first word can take well
 * over a few seconds; this is only the limit for one that never comes.
 */
const RECALL_WAIT_MS = 60_000;
/** After the reply it was called back for, how long nothing more has to start before the thread counts as finished. */
const REPLY_SETTLE_MS = 4000;

/** What a thread whose turn ended with work in the background has been seen doing since. */
interface BackgroundWait {
  /** The last count its session reported, the reply it is writing included. */
  count: number;
  /** It is writing a turn the CLI began by itself. */
  answering: boolean;
  /** Some work ended and the reply that work calls for has not begun. */
  recallDue: boolean;
}

/**
 * How long opening a conversation waits for another opening of it — here or in
 * another view — before it gives up and says so. The same limit a parent's
 * notice gives its loading (`notifyParentThread`). Not opening it is safer than
 * opening it twice (§2).
 */
const OPEN_WAIT_MS = 60_000;

/**
 * The opening under way for each conversation, per plugin, so that it is shared
 * by every view: a second `openConversation` of it waits for the first and then
 * shows the tab the first opened. Only the call that opens records it and takes
 * it away, when that opening ends; a call that only waits does neither, so one
 * that gave up waiting does not let a later one open it beside the first (§2).
 * `done` never rejects.
 */
const openings = new WeakMap<object, Map<string, { readonly done: Promise<void> }>>();

function openingsOf(plugin: object): Map<string, { readonly done: Promise<void> }> {
  let byConversation = openings.get(plugin);
  if (!byConversation) {
    byConversation = new Map();
    openings.set(plugin, byConversation);
  }
  return byConversation;
}

/**
 * The restores that may still bring a conversation's tab back, per plugin, so
 * `whenOpeningEnds` waits for them: one that has yet to reach the conversation
 * among the saved tabs (T-120), and one that left it out for an opening under
 * way and will look at it again when that ends (T-116). Each is taken away once
 * the restore has looked at it (brought it back, left it, kept it out, or
 * failed), or has thrown or its view closed. `done` never rejects.
 */
const bringingBackAfterOpening = new WeakMap<object, Map<string, Set<Promise<void>>>>();

/** Records a restore that will look at the conversation again; the returned function says it has. */
function markBringingBackAfterOpening(plugin: object, conversationId: string): () => void {
  let byConversation = bringingBackAfterOpening.get(plugin);
  if (!byConversation) {
    byConversation = new Map();
    bringingBackAfterOpening.set(plugin, byConversation);
  }
  let ended: () => void = () => undefined;
  const done = new Promise<void>(resolve => { ended = resolve; });
  const pending = byConversation.get(conversationId) ?? new Set<Promise<void>>();
  pending.add(done);
  byConversation.set(conversationId, pending);
  return () => {
    pending.delete(done);
    if (pending.size === 0 && byConversation.get(conversationId) === pending) byConversation.delete(conversationId);
    ended();
  };
}

/** When each conversation was last said to be still opening, per plugin. */
const stillOpeningSaid = new WeakMap<object, Map<string, number>>();

/**
 * How long the still-opening Notice stays, and how long after it another
 * giving up on the same conversation shares it rather than adding its own.
 */
const STILL_OPENING_NOTICE_MS = 5_000;

/**
 * Says the conversation is still opening, unless that is on screen already
 * (said within `STILL_OPENING_NOTICE_MS`): waiting for a mounting and waiting
 * for the opening that waits for it give up at about the same time, and one
 * Notice is enough. A click that gives up later is told again.
 */
function sayStillOpening(plugin: object, conversationId: string): void {
  let said = stillOpeningSaid.get(plugin);
  if (!said) {
    said = new Map();
    stillOpeningSaid.set(plugin, said);
  }
  const now = Date.now();
  const last = said.get(conversationId);
  if (last !== undefined && now - last < STILL_OPENING_NOTICE_MS) return;
  said.set(conversationId, now);
  new Notice(t('chat.ui.tabs.openStillLoading'), STILL_OPENING_NOTICE_MS);
}

const TIMED_OUT = Symbol('timedOut');
/** A tab here or in another view holds the conversation, or is mounting it. */
const HELD = Symbol('held');

/** The value, or `TIMED_OUT` when it has not come within `waitMs`. */
async function within<T>(value: Promise<T>, waitMs: number): Promise<T | typeof TIMED_OUT> {
  let timer: number | undefined;
  const limit = new Promise<typeof TIMED_OUT>(resolve => {
    timer = window.setTimeout(() => resolve(TIMED_OUT), waitMs);
  });
  try {
    return await Promise.race([value, limit]);
  } finally {
    window.clearTimeout(timer);
  }
}

/** The first of the mounts to give a tab; `null` when none does, a failed one counting as none. */
function firstTabOf(mounts: readonly Promise<TabData | null>[]): Promise<TabData | null> {
  return new Promise(resolve => {
    let left = mounts.length;
    const none = () => {
      left -= 1;
      if (left === 0) resolve(null);
    };
    for (const mount of mounts) {
      mount.then(tab => (tab ? resolve(tab) : none()), none);
    }
  });
}

/** The first of the values that is not `null`; `null` when none is. */
function firstOf<T>(values: readonly Promise<T | null>[]): Promise<T | null> {
  return new Promise(resolve => {
    let left = values.length;
    for (const value of values) {
      void value.then(found => {
        if (found) resolve(found);
        else if (--left === 0) resolve(null);
      });
    }
  });
}

/** A tab a restore left out for an opening under way; `lookedAt` once it has been looked at again. */
interface LeftForOpening {
  tabIndex: number;
  tabState: PersistedTabState;
  lookedAt: () => void;
}

/** A manager holding a conversation, and its view when that is another view. */
interface TabHolder {
  manager: TabManager;
  view: TabManagerViewHost | null;
}

export class TabManager implements TabManagerInterface {
  private plugin: GrimoirePlugin;
  private containerEl: HTMLElement;
  private view: TabManagerViewHost;

  private tabs: Map<TabId, TabData> = new Map();
  /**
   * Conversations a `createTab` here is reading before its tab exists. Another
   * view restoring at the same moment must see them as held (§2: a
   * conversation is mounted once).
   */
  private readonly mounting = new Map<string, number>();
  /** Those `createTab` calls, per conversation, for an opening that waits for its tab. */
  private readonly mounts = new Map<string, Set<Promise<TabData | null>>>();
  /** Tabs that have started working, so only a turn ending is told to the parent. */
  private readonly streamedTabs = new Set<TabId>();
  /** Tabs whose turn ended while work they started in the background was still going. */
  private readonly awaitingBackground = new Map<TabId, BackgroundWait>();
  /** Tabs whose background work is gone, waiting to be called back or for that reply to settle. */
  private readonly recallTimers = new Map<TabId, number>();
  private activeTabId: TabId | null = null;
  private callbacks: TabManagerCallbacks;
  private providerCommandWarmups = new Map<TabId, ProviderCommandWarmupEntry>();
  private providerCommandCache = new Map<TabId, ProviderCommandCacheEntry>();
  private warmRuntimes = new WarmRuntimeLru<ExecutionChatRuntimeAdapter>(MAX_WARM_PROVIDER_RUNTIMES);
  private isRestoringState = false;
  /** The tab last read in each scope; `''` is the whole vault. */
  private lastTabByScope = new Map<string, TabId>();
  private scopeChanges: Promise<unknown> = Promise.resolve();

  /** Guard to prevent concurrent tab switches. */
  private isSwitchingTab = false;

  /** Set when the view closes: nothing is restored into it after that. */
  private destroyed = false;

  private recordRestoreEvent(
    event: string,
    data: Record<string, unknown>,
    level: 'debug' | 'info' | 'warn' | 'error' = 'debug',
    error?: unknown,
  ): void {
    this.plugin.recordDebugLog?.({
      data,
      event,
      level,
      scope: 'tabs.restore',
      ...(error ? { error } : {}),
    });
  }

  /**
   * Gets the current max tabs limit from settings.
   * Clamps to the configured chat tab bounds.
   */
  private getMaxTabs(): number {
    return normalizeMaxTabs(this.plugin.settings.maxTabs);
  }

  /** The limit is per scope, so one project's tabs never use up another's. */
  private hasRoomForTab(scope: string | null): boolean {
    return this.getTabsInScope(scope).length < this.getMaxTabs();
  }

  private hasStartedConversation(conversation: Conversation | null | undefined): conversation is Conversation {
    if (!conversation) {
      return false;
    }
    if (conversation.messages.length > 0) {
      return true;
    }
    try {
      return !!providerCatalog().declarations(conversation.providerId)
        .conversationState?.resolveSessionId(conversation);
    } catch {
      return !!conversation.sessionId;
    }
  }

  constructor(
    plugin: GrimoirePlugin,
    containerEl: HTMLElement,
    view: TabManagerViewHost,
    callbacks?: TabManagerCallbacks,
  );
  constructor(
    plugin: GrimoirePlugin,
    legacyArg: unknown,
    containerEl: HTMLElement,
    view: TabManagerViewHost,
    callbacks?: TabManagerCallbacks,
  );
  constructor(
    plugin: GrimoirePlugin,
    arg2: unknown,
    arg3: HTMLElement | TabManagerViewHost,
    arg4?: TabManagerViewHost | TabManagerCallbacks,
    arg5: TabManagerCallbacks = {},
  ) {
    this.plugin = plugin;

    if (isTabManagerViewHost(arg3)) {
      this.containerEl = arg2 as HTMLElement;
      this.view = arg3;
      this.callbacks = (arg4 as TabManagerCallbacks | undefined) ?? {};
      return;
    }

    this.containerEl = arg3;
    this.view = arg4 as TabManagerViewHost;
    this.callbacks = arg5;
  }

  // ============================================
  // Tab Lifecycle
  // ============================================

  /**
   * Creates a new tab.
   * @param conversationId Optional conversation to load into the tab.
   * @param tabId Optional tab ID (for restoration).
   * @param options Controls whether the new tab becomes active immediately.
   * @returns The created tab, or null if max tabs reached.
   */
  async createTab(
    conversationId?: string | null,
    tabId?: TabId,
    options: CreateTabOptions = {},
  ): Promise<TabData | null> {
    if (conversationId) this.mounting.set(conversationId, (this.mounting.get(conversationId) ?? 0) + 1);
    const mount = this.mountTab(conversationId, tabId, options);
    if (conversationId) {
      const started = this.mounts.get(conversationId) ?? new Set<Promise<TabData | null>>();
      started.add(mount);
      this.mounts.set(conversationId, started);
    }
    try {
      return await mount;
    } finally {
      if (conversationId) {
        const left = (this.mounting.get(conversationId) ?? 1) - 1;
        if (left > 0) this.mounting.set(conversationId, left);
        else this.mounting.delete(conversationId);
        const started = this.mounts.get(conversationId);
        started?.delete(mount);
        if (started?.size === 0) this.mounts.delete(conversationId);
      }
    }
  }

  private async mountTab(
    conversationId: string | null | undefined,
    tabId: TabId | undefined,
    options: CreateTabOptions,
  ): Promise<TabData | null> {
    const {
      activate = true,
      draftModel,
      draftSettings,
      keepSavedSettings,
      reasoning,
      orchestratorMode,
      role,
      providerId,
      titleOverride,
    } = options;

    const deferProjection = options.deferProjection === true && !!conversationId;
    // A deferred tab needs the heading only — title, provider, project, role —
    // which settings loading has already read. `getConversationById` would read
    // the provider's transcript as well, and that is what binding does later.
    const conversation = conversationId
      ? (deferProjection ? this.plugin.getConversationSync(conversationId) : null)
        ?? await this.plugin.getConversationById(conversationId)
      : undefined;
    // The view closed while the conversation was read: `destroy` tore down the
    // tabs it had then, and a tab mounted now would stay in the closed view,
    // unseen, holding its conversation. Checked before anything is built, and
    // nothing is awaited from here until the tab is in `tabs`, so a `destroy`
    // begun later finds it there. Every path that mounts a tab comes here.
    if (this.destroyed) return null;
    const projectId = conversation
      ? conversation.projectId ?? null
      : options.projectId !== undefined ? options.projectId : this.getSelectedScope();
    const scope = resolveProjectScope(this.plugin.settings.contextEngine, projectId);
    if (!options.bypassTabLimit && !this.hasRoomForTab(scope)) {
      return null;
    }

    // Inherit the active tab's provider so the new blank tab picks up its model
    const activeTab = this.getActiveTab();
    const defaultProviderId = conversation
      ? undefined
      : (providerId ?? (activeTab ? getTabProviderId(activeTab, this.plugin) : undefined));

    const tab = createTab({
      plugin: this.plugin,
      containerEl: this.containerEl,
      conversation: conversation ?? undefined,
      tabId,
      ...(typeof draftModel === 'string' ? { draftModel } : {}),
      ...(draftSettings && typeof draftSettings === 'object' ? { draftSettings } : {}),
      ...(orchestratorMode === true ? { orchestratorMode } : {}),
      ...(role ? { role } : {}),
      ...(keepSavedSettings ? { keepSavedSettings } : {}),
      ...(reasoning ? { reasoning } : {}),
      defaultProviderId,
      onStreamingChanged: (isStreaming) => {
        this.callbacks.onTabStreamingChanged?.(tab.id, isStreaming);
        this.touchWarmRuntime(tab);
        if (isStreaming) {
          this.streamedTabs.add(tab.id);
          this.awaitingBackground.delete(tab.id);
          this.cancelRecallWait(tab.id);
        } else if (this.streamedTabs.delete(tab.id)) {
          const work = this.backgroundWorkOf(tab);
          if (work.count > 0) {
            // Its tests are still running: it has not finished, and is told of
            // when the work ends (`backgroundWorkChanged`). The reply it is called
            // back for may already have begun, reported before this turn ended.
            this.awaitingBackground.set(tab.id, { count: work.count, answering: work.answering, recallDue: false });
          } else {
            this.finishedTurn(tab);
          }
        }
        this.refreshThreadsPanel();
      },
      onTitleChanged: (title) => {
        this.callbacks.onTabTitleChanged?.(tab.id, title);
        this.refreshThreadsPanel();
      },
      onAttentionChanged: (needsAttention) => {
        this.callbacks.onTabAttentionChanged?.(tab.id, needsAttention);
        this.refreshThreadsPanel();
      },
      onConversationIdChanged: (conversationId) => {
        // Bound now — shown, or loaded by an inbox answer or a child's notice —
        // so the projection it deferred is opened below.
        tab.projectionDeferred = false;
        // Sync tab.conversationId when conversation is lazily created
        tab.conversationId = conversationId;
        this.fileTabUnderConversation(tab, conversationId);
        // The tab is showing a different conversation now, so its projection is
        // a different conversation's. Detaching first is what stops the old
        // one's turn being drawn into the new one's column.
        const execution = resolveTabProjectionExecution(tab, this.plugin);
        if (conversationId) {
          void execution?.open(conversationId);
        } else {
          execution?.detach();
        }
        this.callbacks.onTabConversationChanged?.(tab.id, conversationId);
      },
    });
    tab.titleOverride = titleOverride ?? null;
    if (deferProjection) tab.projectionDeferred = true;
    this.refreshThreadsPanel();
    tab.projectId = projectId;

    // Initialize UI components with provider catalog
    initializeTabUI(tab, this.plugin, {
      getProviderCatalogConfig: () => this.getProviderCatalogConfig(tab),
      onUsageChanged: (usage) => {
        this.callbacks.onTabUsageChanged?.(tab.id, usage);
      },
      onProviderChanged: (providerId) => {
        this.callbacks.onTabProviderChanged?.(tab.id, providerId);
        void this.prewarmProviderTab(tab).catch(() => {
          // Keep provider switching non-blocking even if command warmup fails.
        });
      },
      onDraftSettingsChanged: (providerId, settings) => {
        this.callbacks.onTabDraftSettingsChanged?.(tab.id, providerId, settings);
      },
      onOrchestratorModeChanged: (enabled) => {
        this.callbacks.onTabOrchestratorModeChanged?.(tab.id, enabled);
      },
    });

    initializeTabControllers(
      tab,
      this.plugin,
      this.view,
      (forkContext) => this.handleForkRequest(forkContext),
      (conversationId) => this.openConversation(conversationId),
      () => this.getProviderCatalogConfig(tab),
    );

    // After the controllers, because a tab's binding reads its renderer and its
    // stream controller. `null` unless this tab's provider is on the projection
    // path, which is what keeps the flip to one provider at a time.
    resolveTabProjectionExecution(tab, this.plugin);

    // Wire input event handlers
    wireTabInputEvents(tab, this.plugin);

    this.tabs.set(tab.id, tab);
    this.callbacks.onTabCreated?.(tab);

    if (!this.isRestoringState && (activate || !this.activeTabId)) {
      await this.switchToTab(tab.id);
    } else if (!this.isRestoringState) {
      this.maybePrimeProviderRuntime(tab);
    }

    return tab;
  }

  /**
   * Switches to a different tab.
   * @param tabId The tab to switch to.
   */
  async switchToTab(tabId: TabId): Promise<void> {
    const tab = this.tabs.get(tabId);
    if (!tab) {
      return;
    }

    // Guard against concurrent tab switches
    if (this.isSwitchingTab) {
      return;
    }

    this.isSwitchingTab = true;
    const previousTabId = this.activeTabId;

    try {
      // Deactivate current tab
      if (previousTabId && previousTabId !== tabId) {
        const currentTab = this.tabs.get(previousTabId);
        if (currentTab) {
          deactivateTab(currentTab);
        }
      }

      // Activate new tab
      this.activeTabId = tabId;
      tab.hasUnread = false;
      this.refreshThreadsPanel();
      this.followTabScope(tab);
      activateTab(tab);
      refreshRuntimeContextUI(tab, this.plugin);

      // Bind by identity, not by whether projection hydration happened to draw
      // messages first. A restored tab opens its projection asynchronously; if
      // that reset wins this race, messages are already present while
      // ChatState still has no conversation id. Treating message presence as
      // proof of a binding leaves post-turn save to create a duplicate chat.
      if (
        tab.conversationId
        && tab.state.currentConversationId !== tab.conversationId
      ) {
        await tab.controllers.conversationController?.switchTo(tab.conversationId);
      } else if (
        tab.conversationId
        && tab.state.messages.length > 0
        && tab.service
        && !tab.state.isStreaming
        && !tab.state.hasPendingConversationSave
      ) {
        // Passive sync is only safe once local tab state has been persisted.
        const conversation = this.plugin.getConversationSync(tab.conversationId);
        if (conversation) {

          tab.service.syncConversationState(conversation);
        }
      } else if (!tab.conversationId && tab.state.messages.length === 0) {
        // New tab with no conversation - initialize welcome greeting
        tab.controllers.conversationController?.initializeWelcome();
      }

      this.callbacks.onTabSwitched?.(previousTabId, tabId);
      this.touchWarmRuntime(tab);
      this.maybePrimeProviderRuntime(tab);
    } finally {
      this.isSwitchingTab = false;
    }
  }

  /**
   * Closes a tab.
   * @param tabId The tab to close.
   * @param force If true, close even if streaming.
   * @param stillClosable Asked once more after the save, right before the tab
   *   goes. Work can start while the save is pending; a caller that refuses a
   *   working tab answers false here and the tab stays open (it is saved).
   * @returns True if the tab was closed.
   */
  async closeTab(tabId: TabId, force = false, stillClosable?: () => boolean): Promise<boolean> {
    const tab = this.tabs.get(tabId);
    if (!tab) {
      return false;
    }

    // Don't close if streaming unless forced
    if (tab.state.isStreaming && !force) {
      return false;
    }

    // Keep one tab open in each scope, matching browser-style tab controls.
    const scope = this.getTabScope(tab);
    if (this.getTabsInScope(scope).length <= 1) {
      return false;
    }

    // Save conversation before closing
    await tab.controllers.conversationController?.save();
    if (stillClosable && (!this.tabs.has(tabId) || !stillClosable())) {
      return false;
    }

    // Capture tab order BEFORE deletion for fallback calculation
    const tabIdsBefore = this.getTabsInScope(scope).map(candidate => candidate.id);
    const closingIndex = tabIdsBefore.indexOf(tabId);

    await this.removeTab(tab);

    // If we closed the active tab, switch to another
    if (this.activeTabId === tabId) {
      this.activeTabId = null;

      if (this.tabs.size > 0) {
        // Fallback strategy: prefer previous tab, except for first tab (go to next)
        const fallbackTabId = closingIndex === 0
          ? tabIdsBefore[1]  // First tab: go to next
          : tabIdsBefore[closingIndex - 1];  // Others: go to previous

        if (fallbackTabId && this.tabs.has(fallbackTabId)) {
          await this.switchToTab(fallbackTabId);
        }
      } else {
        // Create a replacement blank tab.
        await this.createTab();
      }
    }

    return true;
  }

  async closeTabForUndo(tabId: TabId): Promise<ClosedTabSnapshot | null> {
    const tab = this.tabs.get(tabId);
    if (!tab || this.getTabsInScope(this.getTabScope(tab)).length <= 1) return null;

    const tabIds = Array.from(this.tabs.keys());
    const snapshot: ClosedTabSnapshot = {
      tabId: tab.id,
      index: tabIds.indexOf(tab.id),
      title: getTabTitle(tab, this.plugin),
      wasActive: this.activeTabId === tab.id,
      conversationId: tab.conversationId,
      draftModel: tab.draftModel,
      draftSettings: tab.draftSettings ? cloneValue(tab.draftSettings) : null,
      titleOverride: tab.titleOverride ?? null,
      orchestratorMode: tab.orchestratorMode,
      ...(tab.role ? { role: tab.role } : {}),
      projectId: tab.projectId ?? null,
      inputValue: tab.dom.inputEl.value,
    };

    const closed = await this.closeTab(tab.id, tab.state.isStreaming);
    return closed ? snapshot : null;
  }

  async restoreClosedTabs(snapshots: ClosedTabSnapshot[]): Promise<TabData[]> {
    const restored: TabData[] = [];
    const heldElsewhere: ClosedTabSnapshot[] = [];
    const ordered = [...snapshots].sort((a, b) => a.index - b.index);

    for (const snapshot of ordered) {
      if (this.destroyed) return [];
      const tab = await this.bringBackClosedTab(snapshot);
      if (tab === HELD) heldElsewhere.push(snapshot);
      else if (tab) restored.push(tab);
    }
    if (this.destroyed) return [];

    const previouslyActive = ordered.find(snapshot => snapshot.wasActive);
    if (previouslyActive && this.tabs.has(previouslyActive.tabId)) {
      await this.switchToTab(previouslyActive.tabId);
    }
    this.callbacks.onTabOrderChanged?.();
    // What another view holds is shown there, as a click on it would (§2).
    for (const snapshot of heldElsewhere) {
      if (this.destroyed) return [];
      const tab = await this.showTabInAnotherView(snapshot);
      if (tab) restored.push(tab);
    }
    return restored.filter(tab => this.tabs.has(tab.id));
  }

  /**
   * Mounts a closed tab again, as an opening of its conversation; `HELD` when a
   * tab here or in another view holds it or is mounting it, and `null` when no
   * tab was mounted (said so when an opening under way did not end in time).
   */
  private async bringBackClosedTab(snapshot: ClosedTabSnapshot): Promise<TabData | null | typeof HELD> {
    let ended: (() => void) | null = null;
    if (snapshot.conversationId) {
      const begun = await this.beginBringingBack(snapshot.conversationId);
      if (begun === TIMED_OUT) {
        // The opening under way will give its tab; this one is not mounted beside it.
        sayStillOpening(this.plugin, snapshot.conversationId);
        return null;
      }
      if (begun === HELD) return HELD;
      ended = begun;
    }
    let tab: TabData | null;
    try {
      tab = await this.createTab(snapshot.conversationId, snapshot.tabId, {
        activate: false,
        bypassTabLimit: true,
        draftModel: snapshot.draftModel ?? undefined,
        draftSettings: snapshot.draftSettings ?? undefined,
        orchestratorMode: snapshot.orchestratorMode,
        role: snapshot.role,
        projectId: snapshot.projectId,
        titleOverride: snapshot.titleOverride,
      });
    } finally {
      ended?.();
    }
    if (!tab) return null;

    tab.dom.inputEl.value = snapshot.inputValue;
    this.moveTabToIndex(tab.id, snapshot.index);
    return tab;
  }

  /**
   * Shows the closed tab's conversation where another view holds it, waiting
   * for one being mounted there up to the opening's limit (`OPEN_WAIT_MS`);
   * says it is still opening when that has not given its tab by then. A tab in
   * this view is left as it is. When nothing holds it any more — that view
   * closed, or its mounting failed — it is brought back here, rather than left
   * in no view; the tab brought back is returned.
   */
  private async showTabInAnotherView(snapshot: ClosedTabSnapshot): Promise<TabData | null> {
    const conversationId = snapshot.conversationId as string;
    const held = await this.findTabHeldElsewhere(conversationId, Date.now() + OPEN_WAIT_MS);
    if (held === TIMED_OUT) {
      sayStillOpening(this.plugin, conversationId);
      return null;
    }
    if (held) {
      if (held.holder.view) await this.showHeldTab(held.holder, held.tab);
      return null;
    }
    if (this.destroyed) return null;
    // Held again by now means another view opened it meanwhile: that tab stays
    // the one, and it is not looked for a second time.
    const tab = await this.bringBackClosedTab(snapshot);
    if (tab === HELD || !tab) return null;
    if (snapshot.wasActive) await this.switchToTab(tab.id);
    this.callbacks.onTabOrderChanged?.();
    return tab;
  }

  /**
   * Begins bringing back a closed tab's conversation, as an opening of it: the
   * returned function ends that, and an opening begun meanwhile waits for it
   * and shows its tab. It is not to be mounted again here (§2) when an opening
   * of it under way did not end within its limit (`TIMED_OUT`), or a tab here
   * or in another view holds it or is mounting it (`HELD`).
   */
  private async beginBringingBack(
    conversationId: string,
  ): Promise<(() => void) | typeof TIMED_OUT | typeof HELD> {
    const underWay = openingsOf(this.plugin);
    const deadline = Date.now() + OPEN_WAIT_MS;
    for (let before = underWay.get(conversationId); before; before = underWay.get(conversationId)) {
      if (await within(before.done, Math.max(0, deadline - Date.now())) === TIMED_OUT) return TIMED_OUT;
    }
    if (this.holdersOf(conversationId).length > 0) return HELD;
    let ended: () => void = () => undefined;
    const opening = { done: new Promise<void>(resolve => { ended = resolve; }) };
    underWay.set(conversationId, opening);
    return () => {
      if (underWay.get(conversationId) === opening) underWay.delete(conversationId);
      ended();
    };
  }

  async renameTab(tabId: TabId, title: string): Promise<void> {
    const tab = this.tabs.get(tabId);
    if (!tab) return;
    const normalized = title.trim().slice(0, MAX_TAB_TITLE_LENGTH);
    if (!normalized) return;

    if (tab.conversationId) {
      // Everything that arrives through the rename dialog is the user's, including
      // a suggestion they accepted there: they read it and pressed save.
      await this.plugin.renameConversation(tab.conversationId, normalized, 'manual');
      return;
    }

    tab.titleOverride = normalized;
    this.callbacks.onTabTitleChanged?.(tab.id, getTabTitle(tab, this.plugin));
  }

  /** Gives a thread its role, or takes it away. The next message carries it. */
  async setTabRole(tabId: TabId, role: ThreadRole | undefined): Promise<void> {
    const tab = this.tabs.get(tabId);
    if (!tab) return;
    tab.role = role;
    if (tab.conversationId) {
      await this.plugin.updateConversation(tab.conversationId, { role });
    }
  }

  async duplicateTab(tabId: TabId): Promise<TabData | null> {
    const source = this.tabs.get(tabId);
    if (!source || !this.canCreateTab()) return null;
    const sourceIndex = Array.from(this.tabs.keys()).indexOf(tabId);

    if (!source.conversationId) {
      const duplicate = await this.createTab(null, undefined, {
        draftModel: source.draftModel ?? undefined,
        draftSettings: source.draftSettings ? cloneValue(source.draftSettings) : undefined,
        orchestratorMode: source.orchestratorMode,
        role: source.role,
        projectId: source.projectId ?? null,
        titleOverride: this.buildDuplicateTitle(getTabTitle(source, this.plugin)),
      });
      if (!duplicate) return null;
      duplicate.dom.inputEl.value = source.dom.inputEl.value;
      this.moveTabToIndex(duplicate.id, sourceIndex + 1);
      return duplicate;
    }

    // A tab restored and not shown has not read its conversation, so it holds no
    // messages to copy: duplicated as it is, the copy would be empty. Loaded
    // first, without showing it, as an inbox answer's tab is.
    //
    // A load that fails throws rather than answering `null`: the view reads
    // `null` as "no room for another tab" and says so, which here would be
    // untrue. Thrown, it says the duplicate failed.
    if (source.state.currentConversationId !== source.conversationId) {
      const bound = await bindTabToConversation(source, source.conversationId);
      if (!bound.ok) {
        throw new Error('Could not load the conversation to duplicate it.', {
          cause: bound.error,
        });
      }
    }
    await source.controllers.conversationController?.save();
    const original = this.plugin.getConversationSync(source.conversationId);
    // Thrown for the reason given above: `null` would read as the tab limit.
    if (!original) throw new Error('Could not find the conversation to duplicate it.');
    const duplicateConversation = await this.plugin.createConversation({
      providerId: original.providerId,
      model: original.model,
      projectId: original.projectId ?? null,
    });

    try {
      await this.plugin.updateConversation(duplicateConversation.id, {
        title: this.buildDuplicateTitle(getTabTitle(source, this.plugin)),
        messages: cloneValue<ChatMessage[]>(source.state.messages),
        currentNote: original.currentNote,
        externalContextPaths: original.externalContextPaths,
        usage: original.usage,
        enabledMcpServers: original.enabledMcpServers,
        orchestratorMode: original.orchestratorMode,
        role: original.role,
        model: original.model,
      });
      const duplicate = await this.createTab(duplicateConversation.id);
      if (!duplicate) {
        await this.plugin.deleteConversation(duplicateConversation.id);
        return null;
      }
      this.moveTabToIndex(duplicate.id, sourceIndex + 1);
      return duplicate;
    } catch (error) {
      await this.plugin.deleteConversation(duplicateConversation.id).catch(() => {});
      throw error;
    }
  }

  private buildDuplicateTitle(sourceTitle: string): string {
    const base = t('chat.ui.tabs.duplicateTitle', { title: sourceTitle });
    const existing = new Set(this.plugin.getConversationList().map(conversation => conversation.title));
    if (!existing.has(base)) return base;
    let suffix = 2;
    while (existing.has(`${base} ${suffix}`)) suffix++;
    return `${base} ${suffix}`;
  }

  private moveTabToIndex(tabId: TabId, index: number): void {
    const entries = Array.from(this.tabs.entries());
    const currentIndex = entries.findIndex(([id]) => id === tabId);
    if (currentIndex === -1) return;
    const [entry] = entries.splice(currentIndex, 1);
    entries.splice(Math.max(0, Math.min(index, entries.length)), 0, entry);
    this.tabs = new Map(entries);
    this.callbacks.onTabOrderChanged?.();
  }

  // ============================================
  // Tab Queries
  // ============================================

  /** Gets the currently active tab. */
  getActiveTab(): TabData | null {
    return this.activeTabId ? this.tabs.get(this.activeTabId) ?? null : null;
  }

  /** Gets the active tab ID. */
  getActiveTabId(): TabId | null {
    return this.activeTabId;
  }

  getTabIds(): TabId[] {
    return Array.from(this.tabs.keys());
  }

  /** Gets a tab by ID. */
  getTab(tabId: TabId): TabData | null {
    return this.tabs.get(tabId) ?? null;
  }

  /** Gets all tabs. */
  getAllTabs(): TabData[] {
    return Array.from(this.tabs.values());
  }

  /** Refreshes tab-bar titles for every tab displaying a renamed conversation. */
  notifyConversationRenamed(conversationId: string, title: string): void {
    for (const tab of this.tabs.values()) {
      if (tab.conversationId === conversationId) {
        this.callbacks.onTabTitleChanged?.(tab.id, title);
      }
    }
  }

  /** Gets the number of tabs. */
  getTabCount(): number {
    return this.tabs.size;
  }

  /** Checks if the shown scope has room for another tab. */
  canCreateTab(): boolean {
    return this.hasRoomForTab(this.getShownScope());
  }

  // ============================================
  // Tab Bar Data
  // ============================================

  /** Gets data for rendering the tab bar. */
  /**
   * Where this tab's displayed name came from, or nothing when it cannot be told.
   *
   * A tab-local name is the user's and outranks whatever the conversation
   * records: the override is what the bar is showing.
   */
  getTabTitleSource(tabId: TabId): TitleSource | undefined {
    const tab = this.tabs.get(tabId);
    if (!tab) return undefined;
    if (tab.titleOverride) return 'manual';
    if (!tab.conversationId) return undefined;
    return this.plugin.getConversationSync(tab.conversationId)?.titleSource;
  }

  private conversationOf(tab: TabData): string | null {
    return tab.state.currentConversationId ?? tab.conversationId;
  }

  private backgroundWorkOf(tab: TabData): BackgroundWork {
    return this.plugin.getBackgroundWork?.(this.conversationOf(tab)) ?? { count: 0, answering: false };
  }

  private cancelRecallWait(tabId: TabId): void {
    const timer = this.recallTimers.get(tabId);
    if (timer === undefined) return;
    window.clearTimeout(timer);
    this.recallTimers.delete(tabId);
  }

  /** A tab has finished: it is unread if nobody is looking, and the thread that started it is told. */
  private finishedTurn(tab: TabData): void {
    if (tab.id !== this.activeTabId) tab.hasUnread = true;
    notifyParentOfFinishedChild(this.plugin, tab);
    notifyAfterTurnEnded(this.plugin, tab);
  }

  /**
   * A conversation was answered by a turn the provider began itself, and the
   * answer is saved. That turn never streamed in the tab, so `finishedTurn`
   * would not otherwise run for it: a thread whose last turn had ended before
   * its background work did reported once, early, and then said nothing of the
   * answer that mattered.
   */
  backgroundTurnSaved(conversationId: string): void {
    const tab = this.getAllTabs().find(candidate => this.conversationOf(candidate) === conversationId);
    // A running turn ends through `onStreamingChanged`, which tells. A thread
    // still waiting on work, or on the reply to it, is told by
    // `backgroundWorkChanged` once that reply has ended.
    if (!tab || tab.state.isStreaming || this.awaitingBackground.has(tab.id)) return;
    if (this.backgroundWorkOf(tab).count > 0) return;
    this.cancelRecallWait(tab.id);
    this.finishedTurn(tab);
    this.refreshThreadsPanel();
  }

  /**
   * A conversation's session reports the work it still has going. A tab that was
   * waiting on it is finished once it is gone, and the list of threads redraws
   * either way.
   */
  backgroundWorkChanged(conversationId: string, count: number, answering = false): void {
    const tab = this.getAllTabs().find(candidate => this.conversationOf(candidate) === conversationId);
    if (!tab) return;
    const wait = this.awaitingBackground.get(tab.id);
    if (wait && !tab.state.isStreaming) {
      // The agent is called back to report on what ended, in a turn the CLI
      // begins by itself. That turn never makes the tab stream: it shows only as
      // the count rising again with `answering`. The child has not finished until
      // that reply has, or its parent reads a half-written report.
      const replyEnded = wait.answering && !answering;
      if (answering && !wait.answering) {
        // A new reply: how the turn before it ended is not how this one does.
        tab.state.turnFailure = null;
        wait.recallDue = false;
      } else if (count < wait.count - (replyEnded ? 1 : 0)) {
        // A command or sub agent ended, and calls for a reply of its own.
        wait.recallDue = true;
      }
      wait.count = count;
      wait.answering = answering;
      this.cancelRecallWait(tab.id);
      if (count === 0) {
        this.recallTimers.set(tab.id, window.setTimeout(() => {
          this.recallTimers.delete(tab.id);
          if (tab.state.isStreaming || !this.awaitingBackground.delete(tab.id)) return;
          this.finishedTurn(tab);
          this.refreshThreadsPanel();
        }, wait.recallDue ? RECALL_WAIT_MS : REPLY_SETTLE_MS));
      }
    }
    this.refreshThreadsPanel();
  }

  /**
   * Whether the tab's session still has background work, or is waiting to be
   * called back about work that ended: the thread is not finished yet.
   */
  isWorkingInBackground(tabId: TabId): boolean {
    const tab = this.tabs.get(tabId);
    if (!tab) return false;
    return this.backgroundWorkOf(tab).count > 0 || this.awaitingBackground.has(tab.id);
  }

  /** Every open chat, for the list of threads. */
  getThreadItems(): ThreadListItem[] {
    const tabs = this.getAllTabs();
    const ownerOfConversation = (conversationId: string): TabData | undefined => tabs.find(candidate => (
      (candidate.state.currentConversationId ?? candidate.conversationId) === conversationId
    ));
    return tabs.map(tab => {
      const parentId = tab.role?.parent?.conversationId;
      // Waiting to be called back, or for that reply to settle, is still work.
      const background = this.isWorkingInBackground(tab.id);
      const parentOwner = parentId ? ownerOfConversation(parentId) : undefined;
      const parentTitle = parentOwner ? getTabTitle(parentOwner, this.plugin) : undefined;
      const project = getOpenProjects(this.plugin.settings.contextEngine)
        .find(candidate => candidate.id === this.getTabScope(tab));
      return {
        id: tab.id,
        title: getTabTitle(tab, this.plugin),
        projectId: this.getTabScope(tab),
        canClose: !tab.state.isStreaming && !background && this.getTabsInScope(this.getTabScope(tab)).length > 1,
        ...(parentOwner ? { parentId: parentOwner.id } : {}),
        projectLabel: project ? getProjectLabel(project) : t('chat.ui.projects.vault'),
        state: tab.state.needsAttention ? 'attention'
          : tab.hasUnread ? 'unread'
            : tab.state.isStreaming || background ? 'working' : 'idle',
        ...(background && !tab.state.isStreaming ? { background: true } : {}),
        isActive: tab.id === this.activeTabId,
        ...(tab.role?.notePath ? { roleName: getThreadRoleName(tab.role) } : {}),
        ...(parentTitle ? { parentTitle } : {}),
      };
    });
  }

  /** Redraws the Threads view, which lists the chats of every view. */
  private refreshThreadsPanel(): void {
    this.plugin.refreshThreadsViews?.();
  }

  getTabBarItems(): TabBarItem[] {
    const items: TabBarItem[] = [];
    let index = 1;
    const tabs = this.getTabsInScope(this.getShownScope());

    for (const tab of tabs) {
      items.push({
        id: tab.id,
        index: index++,
        title: getTabTitle(tab, this.plugin),
        titleSource: this.getTabTitleSource(tab.id),
        providerId: getTabProviderId(tab, this.plugin),
        isActive: tab.id === this.activeTabId,
        isStreaming: tab.state.isStreaming,
        needsAttention: tab.state.needsAttention,
        canClose: tabs.length > 1,
        ...(tab.role?.notePath ? { roleName: getThreadRoleName(tab.role) } : {}),
      });
    }

    return items;
  }

  // ============================================
  // Projects
  // ============================================

  private getSelectedScope(): string | null {
    return getActiveProject(this.plugin.settings.contextEngine)?.id ?? null;
  }

  private getTabScope(tab: TabData): string | null {
    return resolveProjectScope(this.plugin.settings.contextEngine, tab.projectId);
  }

  /** The scope on screen: the active tab's, which the selection follows. */
  getShownScope(): string | null {
    const activeTab = this.getActiveTab();
    return activeTab ? this.getTabScope(activeTab) : this.getSelectedScope();
  }

  private getTabsInScope(scope: string | null): TabData[] {
    return this.getAllTabs().filter(tab => this.getTabScope(tab) === scope);
  }

  /** The tabs on the strip, in order. */
  getShownTabIds(): TabId[] {
    return this.getTabsInScope(this.getShownScope()).map(tab => tab.id);
  }

  getProjectBarItems(): ProjectBarItem[] {
    const shown = this.getShownScope();
    const toItem = (id: string | null, label: string, folder: string): ProjectBarItem => {
      const tabs = this.getTabsInScope(id);
      return {
        id,
        label,
        folder,
        isActive: id === shown,
        isStreaming: tabs.some(tab => tab.state.isStreaming),
        needsAttention: tabs.some(tab => tab.state.needsAttention),
      };
    };
    return [
      toItem(null, t('chat.ui.projects.vault'), ''),
      ...getOpenProjects(this.plugin.settings.contextEngine).map(project => (
        toItem(project.id, getProjectLabel(project), project.workingFolder ?? '')
      )),
    ];
  }

  /** Selects a project, or the whole vault, and shows its last-read tab. */
  selectProject(projectId: string | null): Promise<void> {
    return this.queueScopeChange(async () => {
      const settings = this.plugin.settings.contextEngine;
      if (!settings) return;
      if (selectProjectScope(settings, projectId)) {
        await this.plugin.saveSettings();
        this.plugin.refreshProjects();
      }
      await this.showScope(this.getSelectedScope());
    });
  }

  /** Catches up with a selection or project list changed from outside this manager. */
  syncProjectScope(): Promise<void> {
    return this.queueScopeChange(async () => {
      if (this.isRestoringState || !this.activeTabId) return;
      await this.showScope(this.getSelectedScope());
    });
  }

  isProjectBusy(projectId: string): boolean {
    return this.getAllTabs().some(tab => (
      tab.projectId === projectId && (tab.state.isStreaming || tab.state.needsAttention)
    ));
  }

  /** Leaves a project that is being closed and lets go of its tabs. */
  async releaseProject(projectId: string): Promise<void> {
    if (this.getActiveTab()?.projectId === projectId) {
      await this.selectProject(null);
    }
    for (const tab of this.getAllTabs()) {
      if (tab.projectId !== projectId || tab.id === this.activeTabId) continue;
      await tab.controllers.conversationController?.save();
      await this.removeTab(tab);
    }
    this.lastTabByScope.delete(projectId);
  }

  private queueScopeChange(change: () => Promise<void>): Promise<void> {
    const run = this.scopeChanges.then(change);
    this.scopeChanges = run.catch(() => {});
    return run;
  }

  private async showScope(scope: string | null): Promise<void> {
    const activeTab = this.getActiveTab();
    if (activeTab && this.getTabScope(activeTab) === scope) return;

    const candidates = this.getTabsInScope(scope);
    const lastTabId = this.lastTabByScope.get(scope ?? '');
    const next = candidates.find(tab => tab.id === lastTabId) ?? candidates[0];
    if (next) {
      await this.switchToTab(next.id);
      return;
    }
    // A scope has to have something to show, and it keeps this tab from then on.
    await this.createTab(null, undefined, { projectId: scope });
  }

  /** Brings the selection to the tab being shown, whatever asked for it. */
  private followTabScope(tab: TabData): void {
    const scope = this.getTabScope(tab);
    this.lastTabByScope.set(scope ?? '', tab.id);
    const settings = this.plugin.settings.contextEngine;
    if (!settings || !selectProjectScope(settings, scope)) return;
    void this.plugin.saveSettings();
    this.plugin.refreshProjects();
  }

  private fileTabUnderConversation(tab: TabData, conversationId: string | null): void {
    const conversation = conversationId ? this.plugin.getConversationSync(conversationId) : null;
    if (!conversation) return;
    tab.projectId = conversation.projectId ?? null;
    if (tab.id === this.activeTabId) this.followTabScope(tab);
  }

  private async removeTab(tab: TabData): Promise<void> {
    // Out of the map first, so nothing picks a tab that is being torn down.
    this.tabs.delete(tab.id);
    // A thread closed while it waited on its background work is not told to its
    // parent as finished later, after it is gone.
    this.awaitingBackground.delete(tab.id);
    this.cancelRecallWait(tab.id);
    this.warmRuntimes.remove(tab.id);
    this.providerCommandWarmups.delete(tab.id);
    this.providerCommandCache.delete(tab.id);
    await this.destroyKeepingTaskWork(tab);
    this.callbacks.onTabClosed?.(tab.id);
    this.refreshThreadsPanel();
  }

  /**
   * Closing a chat never cancels a Core task: a running turn of a chat that serves one goes on
   * without it. A chat reopened meanwhile does not draw that turn or offer to stop it.
   */
  private async destroyKeepingTaskWork(tab: TabData): Promise<void> {
    const conversationId = tab.state.currentConversationId ?? tab.conversationId;
    const keepTurn = tab.state.isStreaming && !!conversationId
      && await this.plugin.isCoreTaskThread?.(conversationId) === true;
    await destroyTab(tab, { keepTurn });
  }

  /**
   * Shows the project a conversation belongs to before it is opened, giving a
   * closed one its tab back.
   */
  private async showProjectOfConversation(conversationId: string): Promise<void> {
    const conversation = this.plugin.getConversationSync(conversationId);
    const settings = this.plugin.settings.contextEngine;
    if (!conversation || !settings) return;
    const project = settings.projectWorkspaces?.find(candidate => candidate.id === conversation.projectId);
    if (project?.closed) {
      delete project.closed;
      await this.plugin.saveSettings();
    }
    const scope = resolveProjectScope(settings, conversation.projectId);
    if (scope !== this.getShownScope()) {
      await this.selectProject(scope);
    }
  }

  // ============================================
  // Conversation Management
  // ============================================

  /**
   * Opens a conversation in a new tab or existing tab.
   * @param conversationId The conversation to open.
   * @param options Controls tab creation behavior (backward-compatible with boolean).
   */
  async openConversation(
    conversationId: string,
    options: boolean | OpenConversationOptions = false,
  ): Promise<void> {
    // Checking and opening is one step per conversation, across views: two
    // openings at once would both pass the checks and both mount it (§2).
    const underWay = openingsOf(this.plugin);
    const deadline = Date.now() + OPEN_WAIT_MS;
    // Waits for the opening under way, and for one begun by another caller that
    // waited with it, up to one limit in all.
    for (let before = underWay.get(conversationId); before; before = underWay.get(conversationId)) {
      if (await within(before.done, Math.max(0, deadline - Date.now())) === TIMED_OUT) {
        sayStillOpening(this.plugin, conversationId);
        return;
      }
    }
    let ended: () => void = () => undefined;
    const opening = { done: new Promise<void>(resolve => { ended = resolve; }) };
    underWay.set(conversationId, opening);
    try {
      await this.openConversationNow(conversationId, options, deadline);
    } finally {
      if (underWay.get(conversationId) === opening) underWay.delete(conversationId);
      ended();
    }
  }

  private async openConversationNow(
    conversationId: string,
    options: boolean | OpenConversationOptions,
    deadline: number,
  ): Promise<void> {
    const preferNewTab = typeof options === 'boolean'
      ? options
      : options.preferNewTab ?? false;
    const activate = typeof options === 'boolean'
      ? true
      : options.activate ?? true;

    // Check if conversation is already open in this view's tabs
    const open = this.findTabHolding(conversationId);
    if (open) {
      await this.switchToTab(open.id);
      return;
    }

    // Check if conversation is open in another view (split workspace scenario)
    // Compare view references directly (more robust than leaf comparison)
    const crossViewResult = this.plugin.findConversationAcrossViews(conversationId);
    const isSameView = crossViewResult?.view === this.view;
    if (crossViewResult && !isSameView) {
      // Focus the other view and switch to its tab instead of opening duplicate
      await revealWorkspaceLeaf(this.plugin.app.workspace, crossViewResult.view.leaf);
      await crossViewResult.view.getTabManager()?.switchToTab(crossViewResult.tabId);
      return;
    }

    // Held where the checks above do not look: a tab still being mounted, here
    // or in another view (restoring, or resumed by an inbox answer), or one
    // whose chat state holds the conversation before its id caught up. That
    // tab is shown when it is there, rather than a second one opened (§2).
    if (await this.showTabHeldElsewhere(conversationId, deadline)) return;

    if (activate) {
      await this.showProjectOfConversation(conversationId);
    }

    // A conversation may only be mounted once. Two tabs bound to the same
    // stored conversation can race while saving and overwrite newer messages.
    const projectId = this.plugin.getConversationSync(conversationId)?.projectId;
    if (preferNewTab && this.hasRoomForTab(resolveProjectScope(this.plugin.settings.contextEngine, projectId))) {
      await this.createTab(conversationId, undefined, { activate });
      return;
    }

    // Open in current tab or new tab
    // Open in current tab. Note: Don't set tab.conversationId here - the
    // onConversationIdChanged callback will sync it after successful switch.
    const activeTab = this.getActiveTab();
    if (activeTab) {
      await activeTab.controllers.conversationController?.switchTo(conversationId);
    }
  }

  /**
   * Creates a new conversation in the active tab.
   */
  async createNewConversation(): Promise<void> {
    const activeTab = this.getActiveTab();
    if (activeTab) {
      await activeTab.controllers.conversationController?.createNew();
      // Sync tab.conversationId with the newly created conversation
      activeTab.conversationId = activeTab.state.currentConversationId;
      this.maybePrimeProviderRuntime(activeTab);
    }
  }

  invalidateProviderCommandCaches(providerIds?: ProviderId | ProviderId[]): void {
    for (const tab of this.filterTabsByProvider(providerIds, (tab) => getTabProviderId(tab, this.plugin))) {
      this.providerCommandWarmups.delete(tab.id);
      this.providerCommandCache.delete(tab.id);
      tab.ui?.slashCommandDropdown?.resetSdkSkillsCache();
    }
  }

  primeProviderRuntime(providerIds?: ProviderId | ProviderId[]): void {
    for (const tab of this.filterTabsByProvider(providerIds, (tab) => tab.service?.providerId ?? tab.providerId)) {
      this.maybePrimeProviderRuntime(tab);
    }
  }

  private *filterTabsByProvider(
    providerIds: ProviderId | ProviderId[] | undefined,
    resolve: (tab: TabData) => ProviderId,
  ): Iterable<TabData> {
    const filter = providerIds
      ? new Set(Array.isArray(providerIds) ? providerIds : [providerIds])
      : null;

    for (const tab of this.tabs.values()) {
      if (filter && !filter.has(resolve(tab))) {
        continue;
      }
      yield tab;
    }
  }

  // ============================================
  // Fork
  // ============================================

  private async handleForkRequest(context: ForkContext): Promise<void> {
    const target = await chooseForkTarget(this.plugin.app);
    if (!target) return;

    if (target === 'new-tab') {
      const tab = await this.forkToNewTab(context);
      if (!tab) {
        const maxTabs = this.getMaxTabs();
        new Notice(t('chat.fork.maxTabsReached', { count: String(maxTabs) }));
        return;
      }
      new Notice(t('chat.fork.notice'));
    } else {
      const success = await this.forkInCurrentTab(context);
      if (!success) {
        new Notice(t('chat.fork.failed', { error: t('chat.fork.errorNoActiveTab') }));
        return;
      }
      new Notice(t('chat.fork.noticeCurrentTab'));
    }
  }

  async forkToNewTab(context: ForkContext): Promise<TabData | null> {
    // The fork stays in the project of the tab it was taken from.
    if (!this.canCreateTab()) {
      return null;
    }

    const conversationId = await this.createForkConversation(context);
    try {
      return await this.createTab(conversationId);
    } catch (error) {
      await this.plugin.deleteConversation(conversationId).catch(() => {});
      throw error;
    }
  }

  async forkInCurrentTab(context: ForkContext): Promise<boolean> {
    const activeTab = this.getActiveTab();
    if (!activeTab?.controllers.conversationController) return false;

    const conversationId = await this.createForkConversation(context);
    try {
      await activeTab.controllers.conversationController.switchTo(conversationId);
    } catch (error) {
      await this.plugin.deleteConversation(conversationId).catch(() => {});
      throw error;
    }
    return true;
  }

  private async createForkConversation(context: ForkContext): Promise<string> {
    const conversation = await this.plugin.createConversation({
      providerId: context.providerId,
      model: context.model,
      projectId: context.projectId ?? null,
    });

    const title = context.sourceTitle
      ? this.buildForkTitle(context.sourceTitle, context.forkAtUserMessage)
      : undefined;

    const forkProviderState = providerCatalog()
      .declarations(conversation.providerId).conversationState
      ?.forkState(
        context.sourceSessionId,
        context.resumeAt,
        context.sourceProviderState,
      ) ?? {};

    await this.plugin.updateConversation(conversation.id, {
      messages: context.messages,
      providerState: forkProviderState,
      ...(context.role && { role: context.role }),
      ...(title && { title }),
      ...(context.currentNote && { currentNote: context.currentNote }),
    });

    return conversation.id;
  }

  private buildForkTitle(sourceTitle: string, forkAtUserMessage?: number): string {
    const forkSuffix = forkAtUserMessage ? ` (#${forkAtUserMessage})` : '';
    const forkPrefix = 'Fork: ';
    const maxSourceLength = MAX_TAB_TITLE_LENGTH - forkPrefix.length - forkSuffix.length;
    const truncatedSource = truncateTitleOnWordBoundary(sourceTitle, maxSourceLength);
    let title = forkPrefix + truncatedSource + forkSuffix;

    const existingTitles = new Set(this.plugin.getConversationList().map(c => c.title));
    if (existingTitles.has(title)) {
      let n = 2;
      while (existingTitles.has(`${title} ${n}`)) n++;
      title = `${title} ${n}`;
    }

    return title;
  }

  // ============================================
  // Persistence
  // ============================================

  /** Gets the state to persist. */
  getPersistedState(): PersistedTabManagerState {
    const openTabs: PersistedTabState[] = [];

    for (const tab of this.tabs.values()) {
      openTabs.push({
        ...(tab.lifecycleState === 'blank' && tab.draftModel
          ? { draftModel: tab.draftModel }
          : {}),
        ...(tab.lifecycleState === 'blank' && tab.draftSettings
          ? { draftSettings: tab.draftSettings }
          : {}),
        ...(tab.titleOverride ? { titleOverride: tab.titleOverride } : {}),
        ...(tab.lifecycleState === 'blank' && tab.orchestratorMode
          ? { orchestratorMode: true }
          : {}),
        ...(!tab.conversationId && tab.role ? { role: tab.role } : {}),
        ...(!tab.conversationId && tab.projectId ? { projectId: tab.projectId } : {}),
        tabId: tab.id,
        conversationId: tab.conversationId,
      });
    }

    const persisted = new Set(openTabs.map(tab => tab.tabId));
    const lastTabs = [...this.lastTabByScope].filter(([, tabId]) => persisted.has(tabId));

    return {
      openTabs,
      activeTabId: this.activeTabId,
      ...(lastTabs.some(([scope]) => scope) ? { lastTabByProject: Object.fromEntries(lastTabs) } : {}),
    };
  }

  /** Whether a tab here has the conversation, or is opening it. */
  holdsConversation(conversationId: string): boolean {
    return this.mounting.has(conversationId) || this.findTabHolding(conversationId) !== null;
  }

  /** The tab here that has the conversation, read as `holdsConversation` reads it. */
  findTabHolding(conversationId: string): TabData | null {
    for (const tab of this.tabs.values()) {
      if ((tab.state.currentConversationId ?? tab.conversationId) === conversationId) return tab;
    }
    return null;
  }

  /** The tab a `createTab` here is mounting for the conversation, once it is there; `null` if none is. */
  whenMounted(conversationId: string): Promise<TabData | null> | null {
    const started = this.mounts.get(conversationId);
    return started && started.size > 0 ? firstTabOf([...started]) : null;
  }

  /**
   * Shows the tab that holds or is mounting the conversation, in this view or
   * another; `false` when none does, or every mounting gave no tab or failed.
   * A mounting that gave no tab does not end the wait while another view's
   * mounting of it is still going: all that hold it are looked at again (§2).
   * A mounting that has not given its tab by `deadline` (the opening's limit,
   * `OPEN_WAIT_MS`) is said so and counts as shown: a second tab is not opened
   * beside it.
   */
  private async showTabHeldElsewhere(conversationId: string, deadline: number): Promise<boolean> {
    const held = await this.findTabHeldElsewhere(conversationId, deadline);
    if (held === TIMED_OUT) {
      sayStillOpening(this.plugin, conversationId);
      return true;
    }
    if (!held) return false;
    await this.showHeldTab(held.holder, held.tab);
    return true;
  }

  /**
   * The tab that holds the conversation, in this view or another, waiting for
   * one being mounted; `null` when none does, or every mounting gave no tab or
   * failed (looked at again while another holds it), and `TIMED_OUT` when a
   * mounting has not given its tab by `deadline`.
   */
  private async findTabHeldElsewhere(
    conversationId: string,
    deadline: number,
  ): Promise<{ holder: TabHolder; tab: TabData } | null | typeof TIMED_OUT> {
    for (;;) {
      const holders = this.holdersOf(conversationId);
      if (holders.length === 0) return null;
      for (const holder of holders) {
        const tab = holder.manager.findTabHolding(conversationId);
        if (tab) return { holder, tab };
      }
      const mounts = holders.flatMap(holder => {
        const mounted = holder.manager.whenMounted(conversationId);
        return mounted ? [mounted.then(tab => (tab ? { holder, tab } : null))] : [];
      });
      if (mounts.length === 0) return null;
      const waited = await within(firstOf(mounts), Math.max(0, deadline - Date.now()));
      if (waited === TIMED_OUT) return TIMED_OUT;
      if (waited && waited.holder.manager.getTab(waited.tab.id)) return waited;
      // Each mounting looked at gave no tab and has ended: those that hold it
      // now, a mounting begun meanwhile among them, are looked at again.
    }
  }

  /**
   * The conversation's tab for an inbox answer (`docs/inbox-design.md` §6.2),
   * opened here when no view has it, without showing it. It is an opening of
   * the conversation like `openConversation`'s, sharing its mark (§2): it
   * waits for an opening under way and for a tab being mounted in any view,
   * and an opening or restore begun meanwhile waits for it. `null` when no tab
   * could be opened, or an opening or mounting of it has not ended within the
   * limit (`OPEN_WAIT_MS`): a second tab is not opened beside it.
   */
  async openForInbox(conversationId: string): Promise<TabData | null> {
    const underWay = openingsOf(this.plugin);
    const deadline = Date.now() + OPEN_WAIT_MS;
    for (let before = underWay.get(conversationId); before; before = underWay.get(conversationId)) {
      if (await within(before.done, Math.max(0, deadline - Date.now())) === TIMED_OUT) return null;
    }
    let ended: () => void = () => undefined;
    const opening = { done: new Promise<void>(resolve => { ended = resolve; }) };
    underWay.set(conversationId, opening);
    try {
      const held = await this.findTabHeldElsewhere(conversationId, deadline);
      if (held === TIMED_OUT) return null;
      if (held) return held.tab;
      return await this.createTab(conversationId, undefined, { activate: false, bypassTabLimit: true });
    } finally {
      if (underWay.get(conversationId) === opening) underWay.delete(conversationId);
      ended();
    }
  }

  /**
   * Resolves once no opening of the conversation is under way and no view is
   * mounting it, however long that takes, with whether a tab in any view holds
   * it then. Nothing is opened or shown. An inbox delivery that gave up at the
   * opening's limit (`openForInbox`) tries once more when this says a tab is
   * there (T-109). A restore that may bring the conversation's tab back is
   * waited for too: one that left it out for that opening (T-116), and one that
   * has not reached it yet among the saved tabs (T-120). That restore's reading
   * of the tabs before it has no limit of its own, so neither has this wait.
   */
  async whenOpeningEnds(conversationId: string): Promise<boolean> {
    for (;;) {
      const before = openingsOf(this.plugin).get(conversationId);
      if (before) {
        await before.done;
        continue;
      }
      // A restore that left it out for that opening, or has not reached it yet,
      // may bring its tab back (T-116, T-120).
      const restoring = bringingBackAfterOpening.get(this.plugin)?.get(conversationId);
      if (restoring && restoring.size > 0) {
        await Promise.all(restoring);
        continue;
      }
      const holders = this.holdersOf(conversationId);
      const mounts = holders.flatMap(holder => holder.manager.whenMounted(conversationId) ?? []);
      if (mounts.length === 0) return holders.some(holder => holder.manager.findTabHolding(conversationId) !== null);
      // Every mounting that was under way has ended: whatever began since is looked at again.
      await Promise.all(mounts);
    }
  }

  /** The managers holding the conversation, this one first. */
  private holdersOf(conversationId: string): TabHolder[] {
    const holders: TabHolder[] = [
      { manager: this, view: null },
      ...this.plugin.getAllViews()
        .filter(view => view !== this.view)
        .map(view => ({ manager: view.getTabManager(), view }))
        .filter((holder): holder is { manager: TabManager; view: typeof holder.view } => holder.manager !== null),
    ];
    return holders.filter(holder => holder.manager.holdsConversation(conversationId));
  }

  private async showHeldTab(holder: TabHolder, tab: TabData): Promise<void> {
    if (holder.view) await revealWorkspaceLeaf(this.plugin.app.workspace, holder.view.leaf);
    await holder.manager.switchToTab(tab.id);
  }

  private isHeldByAnotherView(conversationId: string): boolean {
    return this.plugin.getAllViews().some(view => (
      view !== this.view && (view.getTabManager()?.holdsConversation(conversationId) ?? false)
    ));
  }

  /**
   * Whether a restored tab nobody is looking at may leave its conversation
   * unopened. Not when the kernel is still doing a turn for it: that turn is
   * taken over only by opening the conversation, and left alone nothing would
   * draw it or finish saving it. Not when that cannot be asked yet either —
   * opened at once, as every restored tab was before.
   */
  private canDeferProjection(conversationId: string): boolean {
    try {
      const coordinator = this.plugin.getChatExecution().coordinator;
      if (typeof coordinator.hasUnfinishedWork !== 'function') return false;
      return !coordinator.hasUnfinishedWork(conversationId);
    } catch {
      return false;
    }
  }

  /** Restores state from persisted data. */
  async restoreState(state: PersistedTabManagerState): Promise<void> {
    this.recordRestoreEvent('restore.started', {
      hasActiveTab: !!state.activeTabId,
      tabCount: state.openTabs.length,
    });

    // Left out for an opening under way: looked at again when that has ended.
    // Each is marked until it has been looked at again, for `whenOpeningEnds` (T-116).
    const leftForOpening: LeftForOpening[] = [];
    // Every conversation it is to bring back is marked from the start, until the
    // restore has reached it: one whose opening ends while a tab saved before it
    // is still being read may yet be brought back (T-120).
    const toReach = state.openTabs.map(tabState => (
      tabState.conversationId ? markBringingBackAfterOpening(this.plugin, tabState.conversationId) : null
    ));
    try {
      await this.restoreTabs(state, leftForOpening, toReach);
    } catch (error) {
      for (const left of leftForOpening) left.lookedAt();
      throw error;
    } finally {
      for (const reached of toReach) reached?.();
    }
    if (leftForOpening.length === 0) return;
    // Closed while restoring: none is brought back into it.
    if (this.destroyed) {
      for (const left of leftForOpening) left.lookedAt();
      return;
    }
    void this.restoreAfterOpenings(state, leftForOpening);
  }

  /**
   * `toReach` holds, by index in `state.openTabs`, the mark of each conversation
   * not reached yet; each is taken away once its tab has been looked at.
   */
  private async restoreTabs(
    state: PersistedTabManagerState,
    leftForOpening: LeftForOpening[],
    toReach: Array<(() => void) | null>,
  ): Promise<void> {
    const reached = (tabIndex: number): void => {
      toReach[tabIndex]?.();
      toReach[tabIndex] = null;
    };
    let restoredTabCount = 0;
    let skippedTabCount = 0;
    let deferredTabCount = 0;
    // Only the tab that will be shown is loaded now; the rest keep their heading
    // and load when they are bound. If it is left out (another view holds it),
    // the tab shown instead loads when it is switched to.
    const visibleTabId = state.openTabs.some(tabState => tabState.tabId === state.activeTabId)
      ? state.activeTabId
      : state.openTabs[0]?.tabId ?? null;

    this.isRestoringState = true;
    try {
      // Create tabs from persisted state with error handling.
      for (const [tabIndex, tabState] of state.openTabs.entries()) {
        if (this.destroyed) break;
        // Every view restores from the one saved state. A conversation another
        // view already holds, or is opening now, stays there (§2); so does one
        // an opening under way is about to mount, here or there — until that
        // opening ends, as it may end with no tab.
        if (tabState.conversationId) {
          const heldElsewhere = this.isHeldByAnotherView(tabState.conversationId);
          if (heldElsewhere || openingsOf(this.plugin).has(tabState.conversationId)) {
            if (!heldElsewhere) {
              leftForOpening.push({
                tabIndex,
                tabState,
                lookedAt: markBringingBackAfterOpening(this.plugin, tabState.conversationId),
              });
            }
            reached(tabIndex);
            this.recordRestoreEvent('tab.skipped', {
              hasConversation: true,
              reason: heldElsewhere ? 'open_in_another_view' : 'opening_under_way',
              tabIndex,
            });
            continue;
          }
        }
        const deferProjection = !!tabState.conversationId
          && tabState.tabId !== visibleTabId
          && this.canDeferProjection(tabState.conversationId);
        try {
          const tab = await this.createTab(
            tabState.conversationId,
            tabState.tabId,
            restoredTabOptions(tabState, deferProjection),
          );
          if (tab) {
            restoredTabCount++;
            if (tab.projectionDeferred) deferredTabCount++;
          } else if (!this.destroyed) {
            skippedTabCount++;
            this.recordRestoreEvent('tab.skipped', {
              hasConversation: !!tabState.conversationId,
              reason: 'create_returned_null',
              tabIndex,
            }, 'warn');
          }
        } catch (error) {
          skippedTabCount++;
          this.recordRestoreEvent('tab.failed', {
            hasConversation: !!tabState.conversationId,
            reason: 'create_failed',
            tabIndex,
          }, 'warn', error);
          // Continue restoring other tabs
        } finally {
          reached(tabIndex);
        }
      }
    } finally {
      this.isRestoringState = false;
    }

    // Closed while restoring: `destroy` tore down what was restored, and no
    // tab — the blank one either — is to be opened in it now.
    if (this.destroyed) {
      this.recordRestoreEvent('restore.view_closed', { restoredTabCount, skippedTabCount });
      return;
    }

    const fallbackTabId = state.openTabs.find((tabState) => this.tabs.has(tabState.tabId))?.tabId
      ?? Array.from(this.tabs.keys())[0]
      ?? null;
    const targetTabId = state.activeTabId && this.tabs.has(state.activeTabId)
      ? state.activeTabId
      : fallbackTabId;

    this.lastTabByScope = new Map(Object.entries(state.lastTabByProject ?? {}));

    // Switch to the previously active tab after all tabs are restored so background
    // restore does not warm the first restored tab by accident.
    if (targetTabId) {
      try {
        await this.switchToTab(targetTabId);
      } catch (error) {
        this.recordRestoreEvent('switch.failed', {
          reason: 'switch_failed',
          restoredTabCount,
        }, 'warn', error);
        // Ignore switch errors
      }
    } else if (state.openTabs.length > 0) {
      this.recordRestoreEvent('switch.skipped', {
        reason: 'no_restored_target',
        restoredTabCount,
      }, 'warn');
    }

    // If no tabs were restored, create a default one
    if (this.tabs.size === 0) {
      try {
        await this.createTab();
        this.recordRestoreEvent('fallback.created', {
          reason: 'no_tabs_restored',
          skippedTabCount,
        }, 'warn');
      } catch (error) {
        this.recordRestoreEvent('fallback.failed', {
          reason: 'fallback_create_failed',
          skippedTabCount,
        }, 'error', error);
        throw error;
      }
    }

    this.recordRestoreEvent('restore.finished', {
      deferredTabCount,
      hasActiveTab: !!this.activeTabId,
      restoredTabCount,
      skippedTabCount,
      tabCount: this.tabs.size,
    }, skippedTabCount > 0 ? 'warn' : 'debug');
  }

  /**
   * Restores here, without showing them, the tabs left out for an opening under
   * way once that has ended, when it gave no tab and nothing else holds the
   * conversation (§2): an opening that fails, or finds no tab to open it in,
   * would otherwise leave it in no view. Brought back as a closed tab is, so an
   * opening begun meanwhile waits for it.
   */
  private async restoreAfterOpenings(
    state: PersistedTabManagerState,
    left: readonly LeftForOpening[],
  ): Promise<void> {
    await Promise.all(left.map(async ({ tabIndex, tabState, lookedAt }) => {
      const conversationId = tabState.conversationId as string;
      let ended: (() => void) | null = null;
      try {
        const begun = await this.beginBringingBack(conversationId);
        if (begun === TIMED_OUT || begun === HELD) {
          this.recordRestoreEvent('tab.skipped', {
            hasConversation: true,
            reason: begun === HELD ? 'opened_elsewhere' : 'opening_timed_out',
            tabIndex,
          });
          return;
        }
        ended = begun;
        if (this.destroyed) return;
        const tab = await this.createTab(
          conversationId,
          this.tabs.has(tabState.tabId) ? undefined : tabState.tabId,
          restoredTabOptions(tabState, this.canDeferProjection(conversationId)),
        );
        if (!tab) {
          if (this.destroyed) return;
          this.recordRestoreEvent('tab.skipped', {
            hasConversation: true,
            reason: 'create_returned_null',
            tabIndex,
          }, 'warn');
          return;
        }
        // Where it was among the tabs this view restored.
        const before = state.openTabs.slice(0, tabIndex).filter(saved => this.tabs.has(saved.tabId)).length;
        this.moveTabToIndex(tab.id, before);
        this.recordRestoreEvent('tab.restored_after_opening', { tabIndex });
      } catch (error) {
        this.recordRestoreEvent('tab.failed', {
          hasConversation: true,
          reason: 'create_failed',
          tabIndex,
        }, 'warn', error);
      } finally {
        ended?.();
        lookedAt();
      }
    }));
  }

  // ============================================
  // SDK Commands (Shared)
  // ============================================

  /**
   * Gets provider-scoped SDK supported commands for a tab.
   * Reuses a ready runtime from the same provider when available to avoid
   * leaking commands across providers in mixed-provider workspaces.
   * @returns Array of SDK commands, or empty array if no service is ready.
   */
  async getSdkCommands(tabId?: TabId): Promise<SlashCommand[]> {
    const targetTab = (tabId ? this.tabs.get(tabId) : this.getActiveTab()) ?? null;
    if (!targetTab) {
      return [];
    }

    const providerId = getTabProviderId(targetTab, this.plugin);
    const staticCapabilities = providerCatalog().capabilities(providerId);
    if (!staticCapabilities.supportsProviderCommands) {
      return [];
    }

    const runtimeCommandsPort = await this.runtimeCommandsPortFor(providerId);
    const runtimeCommandLoader = runtimeCommandsPort?.loadCommands ? runtimeCommandsPort : null;
    const context = await this.buildProviderWarmupContext(targetTab, providerId);
    // Read after the warm-up context, not before it: building the workspace is
    // asynchronous now, and an await placed ahead of the lifecycle checks lets
    // another tab's runtime finish becoming ready in between — which is a
    // different answer, not a slower one.
    const catalog = await this.commandsPortFor(providerId);
    if (
      targetTab.lifecycleState === 'blank'
      && runtimeCommandLoader
      && (context.warmupMode !== 'commands' || targetTab.id !== this.activeTabId)
    ) {
      catalog?.setRuntimeCommands([]);
      return [];
    }

    let sdkCommands: SlashCommand[] = [];

    const targetService = targetTab.service;
    if (targetService?.providerId === providerId && targetService.isReady()) {
      this.touchWarmRuntime(targetTab);
      sdkCommands = await targetService.getSupportedCommands();
    } else if (!runtimeCommandLoader) {
      for (const tab of this.tabs.values()) {
        if (tab.id === targetTab.id) {
          continue;
        }
        if (tab.service?.providerId === providerId && tab.service.isReady()) {
          sdkCommands = await tab.service.getSupportedCommands();
          break;
        }
      }
    }

    if (sdkCommands.length === 0) {
      sdkCommands = await this.ensureProviderCommandRuntime(targetTab, providerId, context);
    }

    catalog?.setRuntimeCommands(sdkCommands);

    return sdkCommands;
  }

  private async ensureProviderCommandRuntime(
    tab: TabData,
    providerId: ProviderId,
    warmupContext?: ProviderWarmupContext,
  ): Promise<SlashCommand[]> {
    if (!await this.isProviderCommandLoaderAvailable(providerId)) {
      return [];
    }

    const resolvedWarmupContext = warmupContext
      ?? await this.buildProviderWarmupContext(tab, providerId);
    const context = this.buildProviderCommandContext(
      tab,
      providerId,
      resolvedWarmupContext,
    );
    const cached = this.providerCommandCache.get(tab.id);
    if (
      (!context.runtime || !context.runtime.isReady())
      && cached
      && cached.key === context.cacheKey
    ) {
      return cached.commands.map((command) => ({ ...command }));
    }

    const existing = this.providerCommandWarmups.get(tab.id);
    if (existing?.key === context.cacheKey) {
      return await existing.promise;
    }
    this.providerCommandWarmups.delete(tab.id);

    const warmup = this.warmProviderCommandRuntime(tab, providerId, context).finally(() => {
      if (this.providerCommandWarmups.get(tab.id)?.promise === warmup) {
        this.providerCommandWarmups.delete(tab.id);
      }
      // Warmup is where a stale session is usually first found to be
      // unloadable, and it lands after the thread has already been rendered.
      tab.controllers.conversationController?.refreshSessionRestartNotice();
    });
    this.providerCommandWarmups.set(tab.id, {
      key: context.cacheKey,
      promise: warmup,
    });
    return await warmup;
  }

  private maybePrimeProviderRuntime(tab: TabData): void {
    void this.prewarmProviderTab(tab).catch(() => {});
  }

  private async isProviderCommandLoaderAvailable(providerId: ProviderId): Promise<boolean> {
    const port = await this.runtimeCommandsPortFor(providerId);
    return port?.isAvailable?.(this.plugin.settings) ?? false;
  }

  /**
   * This provider's runtime-command slot, through the application.
   *
   * The registry accessor this replaces was the host reaching into a provider's
   * workspace services by id. The slot carries the same two members, and the
   * policy they are called with is the host's — which is what let them move.
   */
  private async runtimeCommandsPortFor(providerId: ProviderId) {
    return (await this.plugin.getApplicationRuntimeOrNull()?.workspaceFor(providerId))
      ?.runtimeCommands;
  }

  private async prewarmProviderTab(tab: TabData): Promise<void> {
    const providerId = tab.service?.providerId ?? tab.providerId;
    const context = await this.buildProviderWarmupContext(tab, providerId);
    const hasReadyRuntime = tab.service?.providerId === providerId && tab.service.isReady();
    if (!hasReadyRuntime && tab.id !== this.activeTabId) {
      return;
    }

    switch (context.warmupMode) {
      case 'commands':
        await this.getSdkCommands(tab.id);
        return;
      case 'runtime':
        await this.ensureProviderTabRuntimeReady(tab, providerId, context);
        return;
      default:
        return;
    }
  }

  private async ensureProviderTabRuntimeReady(
    tab: TabData,
    providerId: ProviderId,
    context: ProviderWarmupContext,
  ): Promise<void> {
    if (!context.runtime || context.runtime.providerId !== providerId || !tab.serviceInitialized) {
      await initializeTabService(tab, this.plugin, {
        bindBlank: tab.lifecycleState !== 'blank',
        conversationOverride: context.conversation,
      });
      setupServiceCallbacks(tab, this.plugin);
    }

    const runtime = tab.service?.providerId === providerId ? tab.service : null;
    if (!runtime) {
      return;
    }

    runtime.syncConversationState(context.conversation);
    await runtime.ensureReady();
    this.touchWarmRuntime(tab);
    if (tab.lifecycleState === 'blank') {
      tab.ui.modelSelector?.updateDisplay();
      tab.ui.modelSelector?.renderOptions();
    }
    if (providerCatalog().capabilities(providerId).supportsProviderCommands) {
      await this.getSdkCommands(tab.id);
    }
  }

  private async buildProviderWarmupContext(
    tab: TabData,
    providerId: ProviderId,
  ): Promise<ProviderWarmupContext> {
    const conversation = tab.conversationId
      ? await this.plugin.getConversationById(tab.conversationId)
      : null;
    const hasConversationContext = this.hasStartedConversation(conversation);
    const externalContextPaths = tab.ui.externalContextSelector?.getExternalContexts()
      ?? (hasConversationContext
        ? conversation?.externalContextPaths ?? []
        : this.plugin.settings.persistentExternalContextPaths ?? []);
    const runtime = tab.service?.providerId === providerId ? tab.service : null;
    const warmupMode = this.resolveProviderTabWarmupMode(providerId);

    return {
      conversation,
      externalContextPaths,
      runtime,
      tab: {
        conversationId: tab.conversationId,
        draftModel: tab.draftModel,
        lifecycleState: tab.lifecycleState,
        providerId,
      },
      warmupMode,
    };
  }

  /**
   * How much of this tab's provider to prime before anything is sent.
   *
   * **Read from the catalog's declaration, not from a workspace service.** It
   * used to be a policy taking the conversation, the plugin, the runtime and
   * the tab's lifecycle state — and every provider that had one returned a
   * constant and read none of it. A declaration is what it always was.
   */
  private resolveProviderTabWarmupMode(providerId: ProviderId): ProviderWarmupMode {
    return providerCatalog().declarations(providerId).warmup;
  }

  private buildProviderCommandContext(
    tab: TabData,
    providerId: ProviderId,
    warmupContext: ProviderWarmupContext,
  ): ProviderCommandContext {
    const providerSettings = ProviderSettingsCoordinator.getProviderSettingsSnapshot(
      this.plugin.settings,
      providerId,
    );

    return {
      ...warmupContext,
      cacheKey: JSON.stringify({
        allowSessionCreation: warmupContext.warmupMode === 'commands'
          && tab.lifecycleState === 'blank'
          && tab.id === this.activeTabId,
        conversationId: warmupContext.conversation?.id ?? null,
        draftModel: tab.draftModel ?? null,
        externalContextPaths: warmupContext.externalContextPaths,
        lifecycleState: tab.lifecycleState,
        providerId,
        providerSettings,
        providerState: getOpaqueProviderState(warmupContext.conversation) ?? null,
        sessionId: warmupContext.conversation?.sessionId ?? null,
        warmupMode: warmupContext.warmupMode,
      }),
    };
  }

  private async warmProviderCommandRuntime(
    tab: TabData,
    providerId: ProviderId,
    context: ProviderCommandContext,
  ): Promise<SlashCommand[]> {
    const catalog = await this.commandsPortFor(providerId);
    const loader = await this.runtimeCommandsPortFor(providerId);
    if (!catalog || !loader?.loadCommands) {
      return [];
    }
    const commands = await loader.loadCommands({
      allowSessionCreation: context.warmupMode === 'commands'
        && tab.lifecycleState === 'blank'
        && tab.id === this.activeTabId,
      conversation: context.conversation,
      externalContextPaths: context.externalContextPaths,
      runtime: context.runtime,
    });

    if (!context.runtime || !context.runtime.isReady()) {
      this.providerCommandCache.set(tab.id, {
        key: context.cacheKey,
        commands: commands.map((command) => ({ ...command })),
      });
    } else {
      this.providerCommandCache.delete(tab.id);
    }
    catalog.setRuntimeCommands(commands);
    return commands;
  }

  private touchWarmRuntime(tab: TabData): void {
    const runtime = tab.service;
    if (!runtime || typeof runtime.isReady !== 'function' || !runtime.isReady()) {
      this.warmRuntimes.remove(tab.id);
      this.trimWarmRuntimes();
      return;
    }

    this.warmRuntimes.touch(tab.id, runtime);
    this.trimWarmRuntimes();
  }

  private trimWarmRuntimes(): void {
    this.warmRuntimes.trim({
      isLive: (tabId, runtime) => {
        const tab = this.tabs.get(tabId);
        return tab?.service === runtime
          && typeof runtime.isReady === 'function'
          && runtime.isReady();
      },
      isProtected: (tabId) => {
        const tab = this.tabs.get(tabId);
        return tabId === this.activeTabId || tab?.state.isStreaming === true;
      },
      onEvict: (tabId, runtime) => {
        const tab = this.tabs.get(tabId);
        if (!tab || tab.service !== runtime) {
          return;
        }

        void runtime.cleanup();
        tab.service = null;
        tab.serviceInitialized = false;
        if (tab.lifecycleState === 'bound_active') {
          tab.lifecycleState = 'bound_cold';
        }
        this.providerCommandWarmups.delete(tabId);
        this.plugin.recordDebugLog?.({
          data: {
            limit: MAX_WARM_PROVIDER_RUNTIMES,
            providerId: runtime.providerId,
            reason: 'lru_limit',
          },
          event: 'runtime.warm.evicted',
          level: 'debug',
          scope: 'tabs.runtime',
        });
      },
    });
  }

  // ============================================
  // Provider Command Catalog
  // ============================================

  /**
   * The provider's command catalog, built on demand.
   *
   * Every caller is already asynchronous. The one that was not —
   * `getProviderCatalogConfig` — needed only the dropdown's trigger characters
   * synchronously, and those are a declaration now.
   */
  private async commandsPortFor(providerId: ProviderId): Promise<ProviderCommandsPort | undefined> {
    return (await this.plugin.getApplicationRuntimeOrNull()?.workspaceFor(providerId))?.commands;
  }

  private getProviderCatalogConfig(tab: TabData) {
    const providerId = getTabProviderId(tab, this.plugin);
    const dropdown = providerCatalog().declarations(providerId).commandDropdown;
    if (!dropdown) return null;

    return {
      config: { providerId, ...dropdown },
      getEntries: async () => {
        await this.getSdkCommands(tab.id);
        return (await this.commandsPortFor(providerId))
          ?.listDropdownEntries({ includeBuiltIns: false }) ?? [];
      },
    };
  }

  // ============================================
  // Broadcast
  // ============================================

  /**
   * Broadcasts a function call to all initialized tab runtimes.
   * Used by settings managers to apply configuration changes to all tabs.
   * @param fn Function to call on each runtime.
   */
  async broadcastToAllTabs(fn: (service: ExecutionChatRuntimeAdapter) => Promise<void>): Promise<void> {
    await this.broadcastToTabs(this.tabs.values(), fn);
  }

  async broadcastToProviderTabs(
    providerIds: ProviderId | ProviderId[],
    fn: (service: ExecutionChatRuntimeAdapter) => Promise<void>,
  ): Promise<void> {
    await this.broadcastToTabs(
      this.filterTabsByProvider(providerIds, (tab) => tab.service?.providerId ?? tab.providerId),
      fn,
    );
  }

  private async broadcastToTabs(
    tabs: Iterable<TabData>,
    fn: (service: ExecutionChatRuntimeAdapter) => Promise<void>,
  ): Promise<void> {
    const promises: Promise<void>[] = [];

    for (const tab of tabs) {
      if (tab.service && tab.serviceInitialized) {
        promises.push(
          fn(tab.service).catch(() => {
            // Silently ignore broadcast errors
          })
        );
      }
    }

    await Promise.all(promises);
  }

  // ============================================
  // Cleanup
  // ============================================

  /** Destroys all tabs and cleans up resources. */
  async destroy(): Promise<void> {
    this.destroyed = true;
    // Save all conversations in parallel (independent per-tab)
    await Promise.all(
      Array.from(this.tabs.values()).map(
        tab => tab.controllers.conversationController?.save() ?? Promise.resolve()
      )
    );

    // Destroy all tabs in parallel (independent per-tab, must run after saves complete)
    await Promise.all(Array.from(this.tabs.values()).map(tab => this.destroyKeepingTaskWork(tab)));

    for (const timer of this.recallTimers.values()) window.clearTimeout(timer);
    this.recallTimers.clear();
    this.warmRuntimes.clear();
    this.tabs.clear();
    this.activeTabId = null;
  }
}
