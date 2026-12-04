import { ProjectLaunchRefusedError } from '../../shared/projectFolder';

/**
 * A Claude turn Grimoire will not start because the vault root's permission
 * rules cannot be applied. The message is written for the person; any other
 * dispatch error stays in the sanitized debug log.
 */
export class ClaudeLaunchRefusedError extends ProjectLaunchRefusedError {}
