import { ProviderSettingsCoordinator } from '@/core/providers/ProviderSettingsCoordinator';
import { threadWithoutApprovalsRefusal } from '@/features/chat/roles/spawnChildThread';
import type GrimoirePlugin from '@/main';

const plugin = (threadsAllowWithoutApprovals: boolean) => (
  { settings: { threadsAllowWithoutApprovals } } as unknown as GrimoirePlugin
);

const inMode = (permissionMode: string) => jest
  .spyOn(ProviderSettingsCoordinator, 'getProviderSettingsSnapshot')
  .mockReturnValue({ permissionMode });

describe('threadWithoutApprovalsRefusal', () => {
  afterEach(() => jest.restoreAllMocks());

  it('refuses a thread that would run without approvals where that is not allowed', () => {
    inMode('full_access');

    expect(threadWithoutApprovalsRefusal(plugin(false), 'claude')).toMatchObject({ reason: 'not-allowed' });
    expect(threadWithoutApprovalsRefusal(plugin(true), 'claude')).toBeNull();
  });

  it('says nothing where the thread asks before acting', () => {
    inMode('normal');

    expect(threadWithoutApprovalsRefusal(plugin(false), 'claude')).toBeNull();
  });
});
