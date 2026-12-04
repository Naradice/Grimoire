/**
 * A turn Grimoire will not start, for a reason the person can act on. The
 * message is written for them, so it may reach the chat; any other dispatch
 * error stays in the sanitized debug log.
 */
export class ClaudeLaunchRefusedError extends Error {}
