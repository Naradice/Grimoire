import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

import { evaluateAudit } from '../../../scripts/audit-dependencies.js';

function report(vulnerabilities: Record<string, unknown>) {
  return {
    auditReportVersion: 2,
    metadata: { vulnerabilities: { total: Object.keys(vulnerabilities).length } },
    vulnerabilities,
  };
}

describe('npm audit gate', () => {
  it('accepts a report without findings', () => {
    expect(() => evaluateAudit(report({}))).not.toThrow();
  });

  it('rejects every finding, whatever its severity, and names it', () => {
    expect(() => evaluateAudit(report({
      'jest-config': { name: 'jest-config', severity: 'low', nodes: ['node_modules/jest-config'], via: ['deepmerge'] },
      deepmerge: { name: 'deepmerge', severity: 'low', nodes: ['node_modules/deepmerge'], via: [{
        url: 'https://github.com/advisories/GHSA-gcqx-w48m-w2h4', dependency: 'deepmerge', severity: 'low',
      }] },
    }))).toThrow('Unaccepted npm audit findings: deepmerge, jest-config.');
  });

  it.each([{}, { error: 'network failed' }, { auditReportVersion: 2, vulnerabilities: {} },
    { ...report({}), error: 'network failed' },
    { ...report({}), metadata: { vulnerabilities: { total: 1 } } },
    { auditReportVersion: 2, vulnerabilities: 1, metadata: { vulnerabilities: { total: 0 } } }])('rejects incomplete audit output: %j', incomplete => {
      expect(() => evaluateAudit(incomplete)).toThrow('Invalid npm audit report');
    });
});

describe('npm audit gate command', () => {
  let directory: string;

  beforeEach(() => { directory = mkdtempSync(join(tmpdir(), 'grimoire-audit-')); });
  afterEach(() => { rmSync(directory, { recursive: true, force: true }); });

  // Stands in for npm: the script runs whatever `npm_execpath` names.
  function runGate(status: number, stdout: string) {
    const npm = join(directory, 'npm.cjs');
    writeFileSync(npm, `process.stdout.write(${JSON.stringify(stdout)}); process.exitCode = ${status};`);
    return spawnSync(process.execPath, [resolve(__dirname, '../../../scripts/audit-dependencies.js')], {
      encoding: 'utf8', env: { ...process.env, npm_execpath: npm },
    });
  }

  it('passes when npm succeeds with a clean report', () => {
    const clean = JSON.stringify(report({}));
    expect(runGate(0, clean)).toMatchObject({ status: 0, stdout: clean, stderr: '' });
  });

  it.each([1, 2])('fails when npm exits %i with a clean report', status => {
    const clean = JSON.stringify(report({}));
    const result = runGate(status, clean);
    expect(result).toMatchObject({ status: 1, stdout: clean });
    expect(result.stderr).toContain(`npm audit exited ${status}`);
  });

  it('prints the report and names the findings when npm reports some', () => {
    const findings = JSON.stringify(report({ ws: { name: 'ws', severity: 'high' } }));
    const result = runGate(1, findings);
    expect(result).toMatchObject({ status: 1, stdout: findings });
    expect(result.stderr).toContain('Unaccepted npm audit findings: ws.');
  });

  it('fails when npm prints no report', () => {
    expect(runGate(1, '').status).toBe(1);
  });
});
