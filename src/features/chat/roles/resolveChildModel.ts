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

  const options = getBlankTabModelOptions(settings)
    .filter(option => option.providerId === providerId);
  const listed = options.map(option => option.value);
  // A blank tab takes its provider from its model, so a model that routes to
  // another provider would open the thread there.
  const runsHere = (model: string) => getEnabledProviderForModel(model, settings) === providerId;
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

  // A project that fixes a provider or model reroutes or refuses the turns of
  // its threads, so a different choice would not survive the first one.
  const project = plugin.settings.contextEngine.projectWorkspaces
    ?.find(candidate => candidate.id === request.projectId);
  const fixedProvider = project?.providerId?.trim();
  const fixedModel = project?.model?.trim();
  if ((fixedProvider && fixedProvider !== providerId) || (fixedModel && fixedModel !== model)) {
    const fixed = [fixedProvider && `provider "${fixedProvider}"`, fixedModel && `model "${fixedModel}"`]
      .filter(Boolean).join(' and ');
    return refuse(`The project of the new thread fixes its ${fixed}. Leave provider and model out.`);
  }

  const snapshot = ProviderSettingsCoordinator.getProviderSettingsSnapshot(settings, providerId);
  if (snapshot.model !== model) {
    snapshot.model = model;
    catalog.declarations(providerId).chatUI.models.applyDefaults(model, snapshot);
  }
  const reasoning = request.reasoning?.trim().toLowerCase();
  if (reasoning) {
    // Only Core's Claude and Codex runs carry a level to the CLI for one thread.
    const carried = (providerId === 'claude' || providerId === 'codex')
      && plugin.getApplicationRuntimeOrNull()?.runsOnCore(providerId) === true;
    if (!carried) {
      return refuse('A reasoning level can only be set for Claude and Codex threads run by Grimoire Core.');
    }
    const control = catalog.declarations(providerId).chatUI.reasoning;
    const levels = control?.isTiered(model, snapshot)
      ? control.options(model, snapshot).map(option => option.value)
      : [];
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
