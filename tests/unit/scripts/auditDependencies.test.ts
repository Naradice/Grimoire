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
