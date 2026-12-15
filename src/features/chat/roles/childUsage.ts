import { providerCatalog } from '../../../core/providers/ProviderCatalog';
import type { ProviderUsageSnapshot } from '../../../core/providers/ProviderModule';
import type { ProviderId } from '../../../core/providers/types';
import { describeUsage } from '../../../core/threads/threadUsage';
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

/** Every enabled provider's usage, for the thread choosing where to start one. */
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
