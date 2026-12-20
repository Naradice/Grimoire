import { getEnabledProviderForModel } from '../../../core/providers/modelRouting';
import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import { ProviderSettingsCoordinator } from '../../../core/providers/ProviderSettingsCoordinator';
import type { ProviderId } from '../../../core/providers/types';
import type GrimoirePlugin from '../../../main';
import {
  createDraftSettingsSnapshot,
  getBlankTabModelOptions,
  resolveBlankTabModel,
} from '../tabs/tabSettings';

/**
 * What a child thread runs on, when the thread starting it says.
 *
 * The choice is the child's alone: it travels as the tab's draft, and the
 * person's saved provider and model stay as they were.
 */
export type ChildModelChoice =
  | {
    readonly ok: true;
    readonly providerId: ProviderId;
    readonly draftModel: string;
    readonly draftSettings: Record<string, unknown>;
    readonly reasoning?: string;
  }
  | { readonly ok: false; readonly message: string };

export interface ChildModelRequest {
  readonly parentProviderId: ProviderId;
  /** The project the child is filed under, whose settings may fix its model. */
  readonly projectId: string | null;
  readonly provider?: string;
  readonly model?: string;
  readonly reasoning?: string;
}

function refuse(message: string): ChildModelChoice {
  return { ok: false, message };
}

/** The models of a provider that a new tab would actually open on it. */
function modelsOf(settings: Record<string, unknown>, providerId: ProviderId) {
  const options = getBlankTabModelOptions(settings)
    .filter(option => option.providerId === providerId);
  const listed = options.map(option => option.value);
  // A blank tab takes its provider from its model, so a model that routes to
  // another provider would open the thread there.
  const runsHere = (model: string) => getEnabledProviderForModel(model, settings) === providerId;
  return { options, listed, runsHere };
}

/** The provider's settings as a tab on this model would have them. */
function snapshotFor(settings: Record<string, unknown>, providerId: ProviderId, model: string) {
  const snapshot = ProviderSettingsCoordinator.getProviderSettingsSnapshot(settings, providerId);
  if (snapshot.model !== model) {
    snapshot.model = model;
    providerCatalog().declarations(providerId).chatUI.models.applyDefaults(model, snapshot);
  }
  return snapshot;
}

/** Only Core's Claude and Codex runs carry a level to the CLI for one thread. */
function carriesReasoning(plugin: GrimoirePlugin, providerId: ProviderId): boolean {
  return (providerId === 'claude' || providerId === 'codex')
    && plugin.getApplicationRuntimeOrNull()?.runsOnCore(providerId) === true;
}

function reasoningLevels(
  providerId: ProviderId,
  model: string,
  snapshot: Record<string, unknown>,
): string[] {
  const control = providerCatalog().declarations(providerId).chatUI.reasoning;
  return control?.isTiered(model, snapshot)
    ? control.options(model, snapshot).map(option => option.value)
    : [];
}

/** A project that fixes a provider or model reroutes or refuses the turns of its threads. */
function fixedByProject(plugin: GrimoirePlugin, projectId: string | null) {
  const project = plugin.settings.contextEngine.projectWorkspaces
    ?.find(candidate => candidate.id === projectId);
  const provider = project?.providerId?.trim();
  const model = project?.model?.trim();
  const described = [provider && `provider "${provider}"`, model && `model "${model}"`]
    .filter(Boolean).join(' and ');
  return { provider, model, described };
}

/** What `start_thread` accepts, for the thread that is about to start one. */
export function describeChildModels(
  plugin: GrimoirePlugin,
  parent: { readonly providerId: ProviderId; readonly projectId: string | null },
  usage?: ReadonlyMap<ProviderId, string>,
): string {
  const settings = plugin.settings as unknown as Record<string, unknown>;
  const catalog = providerCatalog();
  const sections = catalog.enabledIds(settings).map(providerId => {
    const { options, runsHere } = modelsOf(settings, providerId);
    const usual = resolveBlankTabModel(plugin, providerId);
    const lines = options.filter(option => runsHere(option.value)).map(option => {
      const id = option.resolvedModel ? ` (${option.resolvedModel})` : '';
      const mark = option.value === usual ? ' [default]' : '';
      const levels = carriesReasoning(plugin, providerId)
        ? reasoningLevels(providerId, option.value, snapshotFor(settings, providerId, option.value))
        : [];
      return `- ${option.value}${id}${mark}${levels.length ? `; reasoning: ${levels.join(', ')}` : ''}`;
    });
    const own = providerId === parent.providerId ? ', this thread\'s' : '';
    return [
      `provider "${providerId}" (${catalog.displayName(providerId)}${own}):`,
      ...(usage ? [`plan usage: ${usage.get(providerId) ?? 'unknown'}`] : []),
      ...(lines.length ? lines : ['- no models listed']),
    ].join('\n');
  });
  const fixed = fixedByProject(plugin, parent.projectId).described;
  if (fixed) {
    sections.push(`This thread's project fixes the ${fixed} for threads started in it.`);
  }
  return sections.join('\n\n') || 'No provider is enabled.';
}

export interface DelegateModelChoices {
  readonly providerId: ProviderId;
  readonly models: readonly {
    readonly id: string;
    readonly alias?: string;
    readonly reasoning: readonly string[];
    readonly usual: boolean;
  }[];
}

/**
 * What a delegation from a thread of this project may name: what `resolveChildModel` would accept,
 * as a list, for Core to check where the plugin is not asked.
 */
export function delegateModelChoices(plugin: GrimoirePlugin, projectId: string | null): DelegateModelChoices[] {
  const settings = plugin.settings as unknown as Record<string, unknown>;
  const fixed = fixedByProject(plugin, projectId);
  return providerCatalog().enabledIds(settings)
    .filter(providerId => !fixed.provider || fixed.provider === providerId)
    .map(providerId => {
      const { options, runsHere } = modelsOf(settings, providerId);
      const usual = resolveBlankTabModel(plugin, providerId);
      return {
        providerId,
        models: options
          .filter(option => runsHere(option.value) && (!fixed.model || fixed.model === option.value))
          .map(option => ({
            id: option.value,
            ...(option.resolvedModel ? { alias: option.resolvedModel } : {}),
            reasoning: carriesReasoning(plugin, providerId)
              ? reasoningLevels(providerId, option.value, snapshotFor(settings, providerId, option.value))
              : [],
            usual: option.value === usual,
          })),
      };
    });
}

export function resolveChildModel(plugin: GrimoirePlugin, request: ChildModelRequest): ChildModelChoice {
  const settings = plugin.settings as unknown as Record<string, unknown>;
  const catalog = providerCatalog();
  const enabled = catalog.enabledIds(settings);
  const wanted = request.provider?.trim().toLowerCase() || request.parentProviderId;
  const providerId = enabled.find(id => id === wanted);
  if (!providerId) {
    return refuse(`The provider "${wanted}" is not enabled. Enabled providers: ${enabled.join(', ')}.`);
  }
  const name = catalog.displayName(providerId);

  const { options, listed, runsHere } = modelsOf(settings, providerId);
  const named = request.model?.trim();
  // A listed name, or the id one of them stands for.
  const asked = named && !listed.includes(named)
    ? options.find(option => option.resolvedModel === named)?.value ?? named
    : named;
  let model = asked || resolveBlankTabModel(plugin, providerId);
  if (asked && (!listed.includes(asked) || !runsHere(asked))) {
    return refuse(`${name} has no model "${asked}". Its models: ${options
      .map(option => option.resolvedModel ? `${option.value} (${option.resolvedModel})` : option.value)
      .join(', ') || 'none'}.`);
  }
  if (!runsHere(model)) {
    const fallback = listed.find(runsHere);
    if (!fallback) return refuse(`${name} has no model to start a thread with.`);
    model = fallback;
  }

  // A different choice would not survive the project's first turn.
  const fixed = fixedByProject(plugin, request.projectId);
  if ((fixed.provider && fixed.provider !== providerId) || (fixed.model && fixed.model !== model)) {
    return refuse(`The project of the new thread fixes its ${fixed.described}. Leave provider and model out.`);
  }

  const snapshot = snapshotFor(settings, providerId, model);
  const reasoning = request.reasoning?.trim().toLowerCase();
  if (reasoning) {
    if (!carriesReasoning(plugin, providerId)) {
      return refuse('A reasoning level can only be set for Claude and Codex threads run by Grimoire Core.');
    }
    const levels = reasoningLevels(providerId, model, snapshot);
    if (!levels.includes(reasoning)) {
      return refuse(`"${model}" has no reasoning level "${reasoning}". Its levels: ${levels.join(', ') || 'none'}.`);
    }
    snapshot.effortLevel = reasoning;
  }
  return {
    ok: true,
    providerId,
    draftModel: model,
    draftSettings: createDraftSettingsSnapshot(snapshot),
    ...(reasoning ? { reasoning } : {}),
  };
}
