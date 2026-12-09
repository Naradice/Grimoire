import { autoApprovesPermissions, describeAutoApproval } from '@/core/security/autoApproval';

describe('autoApprovesPermissions', () => {
  it('is on only in Auto-approve with the opt-in on', () => {
    expect(autoApprovesPermissions({ autoApprovePermissions: true }, 'full_access')).toBe(true);
    expect(autoApprovesPermissions({ autoApprovePermissions: false }, 'full_access')).toBe(false);
    expect(autoApprovesPermissions({}, 'full_access')).toBe(false);
    expect(autoApprovesPermissions({ autoApprovePermissions: true }, 'normal')).toBe(false);
    expect(autoApprovesPermissions({ autoApprovePermissions: true }, 'plan')).toBe(false);
    expect(autoApprovesPermissions({ autoApprovePermissions: true }, undefined)).toBe(false);
    // Only a real `true`: a value read from a hand-edited file is not consent.
    expect(autoApprovesPermissions({ autoApprovePermissions: 'true' }, 'full_access')).toBe(false);
  });
});

describe('describeAutoApproval', () => {
  it('names the tool and what it was given, as code', () => {
    expect(describeAutoApproval('Bash', 'Run command: rm -rf *_old'))
      .toBe('Auto-approved `Bash`: `Run command: rm -rf *_old`');
    expect(describeAutoApproval('mcp__x__y')).toBe('Auto-approved `mcp__x__y`');
  });

  it('keeps a command with backticks readable', () => {
    expect(describeAutoApproval('Bash', 'echo `date`'))
      .toBe('Auto-approved `Bash`: `` echo `date` ``');
  });

  it('cuts a long or multi-line detail short', () => {
    const line = describeAutoApproval('Bash', `first\nsecond ${'x'.repeat(300)}`);
    expect(line).not.toContain('\n');
    expect(line.length).toBeLessThan(160);
    expect(line).toContain('first second');
    expect(line).toContain('…');
  });
});
