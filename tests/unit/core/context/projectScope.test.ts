import {
  getActiveProject,
  getOpenProjects,
  getProjectLabel,
  isInProjectScope,
  openProjectForFolder,
  renameWorkingFolders,
  resolveProjectScope,
  resolveTurnWorkspace,
  selectProjectScope,
} from '@/core/context/projectScope';
import { ProjectWorkspaceStore } from '@/core/context/ProjectWorkspaceStore';
import { normalizeWorkingFolder } from '@/core/context/workingFolder';

const workspace = (id: string, workingFolder?: string) => ProjectWorkspaceStore.normalizeWorkspace({
  id,
  name: id,
  workingFolder,
});

const settings = (activeProjectWorkspaceId: string) => ({
  projectWorkspaces: [workspace('a', 'Projects/A'), workspace('b', 'Projects/B'), workspace('notes')],
  activeProjectWorkspaceId,
});

describe('normalizeWorkingFolder', () => {
  it.each([
    [' Projects/A/ ', 'Projects/A'],
    ['/Projects//A', 'Projects/A'],
    ['Projects\\A', 'Projects/A'],
    ['資料 メモ/企画', '資料 メモ/企画'],
    ['', ''],
    ['/', ''],
    ['../outside', ''],
    ['Projects/../..', ''],
    ['./Projects', ''],
    ['C:\\work', ''],
    [undefined, ''],
  ])('reads %j as %j', (input, expected) => {
    expect(normalizeWorkingFolder(input)).toBe(expected);
  });

  it('is applied to a stored workspace, and an empty folder is not stored', () => {
    expect(workspace('a', '/Projects/A/').workingFolder).toBe('Projects/A');
    expect(workspace('a', '../x')).not.toHaveProperty('workingFolder');
  });
});

describe('getActiveProject', () => {
  it('is the selected workspace only when it names a folder', () => {
    expect(getActiveProject(settings('a'))?.id).toBe('a');
    expect(getActiveProject(settings('notes'))).toBeNull();
    expect(getActiveProject(settings(''))).toBeNull();
    expect(getActiveProject(undefined)).toBeNull();
  });
});

describe('isInProjectScope', () => {
  it('shows a project its own conversations', () => {
    expect(isInProjectScope({ projectId: 'a' }, 'a')).toBe(true);
    expect(isInProjectScope({ projectId: 'b' }, 'a')).toBe(false);
    expect(isInProjectScope({}, 'a')).toBe(false);
  });

  it('shows the whole-vault scope the conversations that belong to no project', () => {
    expect(isInProjectScope({}, null)).toBe(true);
    expect(isInProjectScope({ projectId: 'a' }, null)).toBe(false);
  });
});

describe('resolveTurnWorkspace', () => {
  it('follows the selection before a conversation exists', () => {
    expect(resolveTurnWorkspace(settings('b'), null)?.id).toBe('b');
  });

  it('keeps a conversation on its own project whatever is selected', () => {
    expect(resolveTurnWorkspace(settings('b'), { projectId: 'a' })?.id).toBe('a');
    expect(resolveTurnWorkspace(settings(''), { projectId: 'a' })?.id).toBe('a');
  });

  it('does not pull a conversation without a project into the selected one', () => {
    expect(resolveTurnWorkspace(settings('b'), {})).toBeNull();
    expect(resolveTurnWorkspace(settings('b'), { projectId: 'gone' })).toBeNull();
  });

  it('leaves a workspace without a folder behaving as it did', () => {
    expect(resolveTurnWorkspace(settings('notes'), {})?.id).toBe('notes');
  });
});

describe('renameWorkingFolders', () => {
  it('moves the folder itself and folders under a renamed parent', () => {
    const list = [workspace('a', 'Projects/A'), workspace('b', 'Projects/AB'), workspace('c', 'Other')];

    expect(renameWorkingFolders(list, 'Projects/A', 'Work/A')).toBe(true);
    expect(list.map(entry => entry.workingFolder)).toEqual(['Work/A', 'Projects/AB', 'Other']);

    expect(renameWorkingFolders(list, 'Projects', 'Archive')).toBe(true);
    expect(list.map(entry => entry.workingFolder)).toEqual(['Work/A', 'Archive/AB', 'Other']);
  });

  it('reports that nothing moved', () => {
    expect(renameWorkingFolders([workspace('a', 'Projects/A')], 'note.md', 'other.md')).toBe(false);
  });
});

describe('project tabs', () => {
  const withClosed = (active: string) => ({
    projectWorkspaces: [
      workspace('a', 'Projects/A'),
      { ...workspace('b', 'Projects/B'), closed: true },
      workspace('notes'),
    ],
    activeProjectWorkspaceId: active,
  });

  it('keeps a closed project stored but without a tab or the selection', () => {
    const state = withClosed('b');

    expect(ProjectWorkspaceStore.normalizeWorkspaceList(state.projectWorkspaces)[1].closed).toBe(true);
    expect(getOpenProjects(state).map(project => project.id)).toEqual(['a']);
    expect(getActiveProject(state)).toBeNull();
  });

  it('files what belongs to a closed or missing project under the whole vault', () => {
    expect(resolveProjectScope(withClosed(''), 'a')).toBe('a');
    expect(resolveProjectScope(withClosed(''), 'b')).toBeNull();
    expect(resolveProjectScope(withClosed(''), 'gone')).toBeNull();
    expect(resolveProjectScope(withClosed(''), undefined)).toBeNull();
  });

  it('moves the selection, keeping a plain workspace when going to the vault', () => {
    const state = withClosed('notes');
    expect(selectProjectScope(state, null)).toBe(false);
    expect(state.activeProjectWorkspaceId).toBe('notes');

    expect(selectProjectScope(state, 'a')).toBe(true);
    expect(selectProjectScope(state, null)).toBe(true);
    expect(state.activeProjectWorkspaceId).toBe('');
  });

  it('reopens the project a folder already has instead of adding another', () => {
    const state = withClosed('');

    expect(openProjectForFolder(state, 'Projects/B/')).toBe('b');
    expect(getOpenProjects(state).map(project => project.id)).toEqual(['a', 'b']);

    const added = openProjectForFolder(state, 'Projects/C');
    expect(state.projectWorkspaces).toHaveLength(4);
    expect(getProjectLabel(getOpenProjects(state).find(project => project.id === added)!)).toBe('C');
    expect(openProjectForFolder(state, '/')).toBeNull();
  });
});
