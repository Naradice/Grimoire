import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import type { ProviderUsageSnapshot } from '../../../core/providers/ProviderModule';
import type { ProviderId } from '../../../core/providers/types';
import { describeCorePlan, describeUsage, describeUsageLeft } from '../../../core/threads/threadUsage';
import type GrimoirePlugin from '../../../main';

/** The provider's plan usage as of now, or null where it cannot be told. */
export async function readProviderUsage(
  plugin: GrimoirePlugin,
  providerId: ProviderId,
): Promise<ProviderUsageSnapshot | null> {
  try {
    const usage = (await plugin.getApplicationRuntimeOrNull()?.workspaceFor(providerId))?.usage;
    return await usage?.refresh() ?? null;
  } catch {
    // A meter that cannot be read must not stop a thread from starting.
    return null;
  }
}

/** Every enabled provider's usage, for a thread whose start was refused. */
export async function readEnabledUsage(plugin: GrimoirePlugin): Promise<Map<ProviderId, string>> {
  const settings = plugin.settings as unknown as Record<string, unknown>;
  const entries = await Promise.all(providerCatalog().enabledIds(settings).map(async providerId => (
    [providerId, describeUsage(await readProviderUsage(plugin, providerId), Date.now())] as const
  )));
  return new Map(entries);
}

export async function describeProviderUsage(plugin: GrimoirePlugin): Promise<string> {
  return [...await readEnabledUsage(plugin)]
    .map(([providerId, used]) => `${providerId}: ${used}`)
    .join('\n');
}

/**
 * What is left of every enabled provider's plan, for the thread choosing where to start another.
 * Core judges a start by it, not this.
 */
export async function readEnabledPlans(plugin: GrimoirePlugin): Promise<Map<ProviderId, string>> {
  const runtime = plugin.getApplicationRuntimeOrNull();
  const settings = plugin.settings as unknown as Record<string, unknown>;
  const enabled = providerCatalog().enabledIds(settings);
  const onCore = (providerId: ProviderId) => runtime?.runsOnCore(providerId) === true;
  const core = enabled.some(onCore) ? await runtime?.corePlanUsage() ?? null : null;
  if (core?.mode === 'off') return readEnabledUsage(plugin);
  const problem = core?.settingsProblem
    ? `; floors may be missing (${core.settingsProblem}); nothing is refused or warned about until it is put right`
    : '';
  const held = core?.mode === 'refuse' ? '; new work below a floor is refused'
    : core?.mode === 'warn' ? '; new work below a floor is warned about' : '';

  return new Map(await Promise.all(enabled.map(async (providerId) => {
    if (onCore(providerId) && !core?.plans) {
      return [providerId, 'left unknown (Grimoire Core did not say; it may be stopped or older than this plugin)'] as const;
    }
    const plan = onCore(providerId) ? core?.plans?.[providerId] : undefined;
    if (plan?.windows.length) return [providerId, describeCorePlan(plan, Date.now()) + held + problem] as const;
    const usage = await readProviderUsage(plugin, providerId);
    return [providerId, plan && !usage?.windows?.length
      ? describeCorePlan(plan, Date.now()) + held + problem
      : describeUsageLeft(usage, Date.now())] as const;
  })));
}
