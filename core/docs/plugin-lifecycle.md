# How the plugin runs Core

## Start

- `scripts/next-dev-core.cjs --workspace` keeps its duties: the isolation preflight, provider
  sign-in checks, the token, health checks, and copying the plugin build into the development
  vault. It also writes `core-launch.json` (paths only) beside `core-connection.json`.
- The first run is made from a terminal, with the provider variables set. After it, the plugin
  (`src/app/core-process/CoreProcess.ts`) runs the same command itself at load, detached and
  without a console, logging to `core.log` in the plugin folder. All three files belong to one
  vault.
- A Core that already answers this vault's token is used as it is. A second launcher cannot
  bind the port or lock the database, so two starts give one Core.

## Unload

Nothing stops Core on unload. A cancellation made while the plugin unloads only stops watching
the run. Core run ids are kept in the vault's local storage until their end is seen, and the
next instance saves their answers.

## Versions

`GET /version` reports `apiVersion`. It must equal `CORE_API_VERSION` in the plugin; raise both
with a breaking change to the HTTP API. A Core of another version is left running, because it
may be running agents, and the person is asked to restart it.

## Starting the executable directly

`coreLaunchCommand` is the only place that knows about the launcher. Replacing it needs the
launcher's duties moved into the plugin or Core: the environment isolation, sign-in checks,
token, connection file and the Claude worker path.

## Known limits

- Grimoire's own tools (the local MCP server) stop with the plugin, so an agent still running
  after a reload cannot call them.
- An answer collected after a reload is added whole; text shown before the reload stays too.
- Rebuilding the Core executable needs Core stopped, since Windows locks it.
