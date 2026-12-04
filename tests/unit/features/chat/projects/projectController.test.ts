import { addProject, closeProject } from '@/features/chat/projects/projectController';

describe('project controller', () => {
  function setup(busy = false) {
    const manager = {
      isProjectBusy: jest.fn().mockReturnValue(busy),
      releaseProject: jest.fn().mockResolvedValue(undefined),
      selectProject: jest.fn().mockResolvedValue(undefined),
    };
    const plugin: any = {
      settings: {
        contextEngine: {
          activeProjectWorkspaceId: 'a',
          projectWorkspaces: [{ id: 'a', name: 'Alpha', workingFolder: 'Projects/A' }],
        },
      },
      saveSettings: jest.fn().mockResolvedValue(undefined),
      refreshProjects: jest.fn(),
      getAllViews: () => [{ getTabManager: () => manager }],
    };
    return { manager, plugin };
  }

  it('adds a project for a folder and goes to it', async () => {
    const { manager, plugin } = setup();

    await addProject(plugin, manager as any, 'Projects/B');

    const added = plugin.settings.contextEngine.projectWorkspaces[1];
    expect(added.workingFolder).toBe('Projects/B');
    expect(manager.selectProject).toHaveBeenCalledWith(added.id);
    expect(plugin.saveSettings).toHaveBeenCalled();
  });

  it('closes a project without forgetting it', async () => {
    const { manager, plugin } = setup();

    await expect(closeProject(plugin, 'a')).resolves.toBe(true);

    expect(manager.releaseProject).toHaveBeenCalledWith('a');
    expect(plugin.settings.contextEngine.projectWorkspaces[0]).toEqual(
      expect.objectContaining({ closed: true, workingFolder: 'Projects/A' }),
    );
    expect(plugin.settings.contextEngine.activeProjectWorkspaceId).toBe('');
  });

  it('refuses to close a project that is working', async () => {
    const { manager, plugin } = setup(true);

    await expect(closeProject(plugin, 'a')).resolves.toBe(false);

    expect(manager.releaseProject).not.toHaveBeenCalled();
    expect(plugin.settings.contextEngine.projectWorkspaces[0].closed).toBeUndefined();
  });
});
