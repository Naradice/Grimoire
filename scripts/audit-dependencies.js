const { spawnSync } = require('node:child_process');

// Every finding fails, development-only ones included. A malformed or failed
// report fails too, so an audit that did not run is never read as a clean one.
function evaluateAudit(report) {
  if (report?.auditReportVersion !== 2 || report.error || !report.vulnerabilities
    || typeof report.vulnerabilities !== 'object'
    || Array.isArray(report.vulnerabilities)
    || report.metadata?.vulnerabilities?.total !== Object.keys(report.vulnerabilities).length) {
    throw new Error('Invalid npm audit report.');
  }
  const findings = Object.keys(report.vulnerabilities).sort();
  if (findings.length) throw new Error(`Unaccepted npm audit findings: ${findings.join(', ')}.`);
}

if (require.main === module) {
  try {
    if (!process.env.npm_execpath) throw new Error('Run with npm run audit:deps.');
    const result = spawnSync(process.execPath, [process.env.npm_execpath, 'audit', '--json', '--include=dev'], {
      encoding: 'utf8', maxBuffer: 10 * 1024 * 1024,
    });
    if (result.error) throw result.error;
    process.stdout.write(result.stdout);
    // The report names the findings, but only npm's own success passes the gate.
    if (result.status !== 0) {
      process.stderr.write(`npm audit exited ${result.status}: ${result.stderr}\n`);
      process.exitCode = 1;
    }
    evaluateAudit(JSON.parse(result.stdout));
  } catch (error) {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  }
}

module.exports = { evaluateAudit };
