// Bundles the grimoire tool server that Core gives to the runs it owns.
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

import * as esbuild from 'esbuild';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');

await esbuild.build({
  entryPoints: [path.join(root, 'src', 'coreTools', 'main.ts')],
  outfile: path.join(root, 'dist', 'core-tools', 'grimoire-tools.cjs'),
  bundle: true,
  platform: 'node',
  format: 'cjs',
  target: 'node20',
  logLevel: 'warning',
});
