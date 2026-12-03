import {
  getActiveProject,
  isInProjectScope,
  renameWorkingFolders,
  resolveTurnWorkspace,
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
