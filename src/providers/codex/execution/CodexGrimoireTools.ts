import { randomUUID } from 'node:crypto';

import type { GrimoireMcpServer } from '@/core/mcp/GrimoireMcpServer';
import { GRIMOIRE_TOOL_SERVER_NAME, type GrimoireToolCapabilities } from '@/core/mcp/grimoireToolDefinitions';

export async function registerCodexGrimoireTools(
  server: GrimoireMcpServer | undefined,
  capabilities: GrimoireToolCapabilities | undefined,
  loaded: boolean,
  existingKey?: string,
) {
  if (!server || !capabilities || (loaded && !existingKey)) return undefined;
  try {
    await server.start();
    const key = existingKey ?? randomUUID();
    const { url, token } = server.getStreamableHttpConfig(key);
    const release = server.registerSession(key, capabilities);
    const mcpServers = {
      [GRIMOIRE_TOOL_SERVER_NAME]: {
        url,
        http_headers: { Authorization: `Bearer ${token}` },
      },
    };
    return {
      key,
      configure<T extends { config?: Record<string, unknown> }>(params: T): T {
        return { ...params, config: { ...params.config, mcp_servers: mcpServers } };
      },
      release: () => release({ now: true }),
    };
  } catch {
    // If the local server cannot start, the chat can still run.
    return undefined;
  }
}
