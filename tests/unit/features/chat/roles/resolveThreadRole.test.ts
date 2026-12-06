import { resolveThreadRole, ThreadRoleUnavailableError } from '@/features/chat/roles/resolveThreadRole';

describe('resolveThreadRole', () => {
  const app = (note: string | null) => ({
    vault: {
      getFileByPath: () => (note === null ? null : { path: 'Roles/PM.md' }),
      cachedRead: async () => note,
    },
  }) as never;

  it('reads the role note', async () => {
    await expect(resolveThreadRole(app('# PM'), { notePath: 'Roles/PM.md' }, false))
      .resolves.toMatchObject({ name: 'PM', body: '# PM' });
  });

  it('stops the turn where the note is gone', async () => {
    await expect(resolveThreadRole(app(null), { notePath: 'Roles/PM.md' }, false))
      .rejects.toThrow(ThreadRoleUnavailableError);
  });
});
