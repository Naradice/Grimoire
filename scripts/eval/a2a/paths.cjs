// Where the evaluation keeps everything it makes. Nothing here points into a real vault or Core.
const os = require('node:os');
const path = require('node:path');

const HOME = path.resolve(process.env.GRIMOIRE_EVAL_HOME || path.join(os.tmpdir(), 'grimoire-a2a-eval'));
module.exports = {
  HOME,
  REPO: path.resolve(__dirname, '..', '..', '..'),
  VAULT: path.join(HOME, 'vault'),
  CORE_PORT: 49399,
  DEBUG_PORT: 9333,
};
