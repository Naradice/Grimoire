import { createMockEl } from '@test/helpers/mockElement';

import { ProjectBar } from '@/features/chat/projects/ProjectBar';
import type { ProjectBarItem } from '@/features/chat/tabs/types';
import { setLocale } from '@/i18n/i18n';

const item = (overrides: Partial<ProjectBarItem>): ProjectBarItem => ({
  id: null,
  label: 'Whole vault',
  folder: '',
  isActive: false,
  isStreaming: false,
  needsAttention: false,
  ...overrides,
});

describe('ProjectBar', () => {
  const callbacks = { onSelect: jest.fn(), onAdd: jest.fn(), onActions: jest.fn() };
  const press = (element: any) => element._eventListeners.get('click')![0]({ stopPropagation: jest.fn() });

  beforeEach(() => {
    setLocale('en');
    jest.clearAllMocks();
  });

  function draw(items: ProjectBarItem[]) {
    const container = createMockEl();
    const bar = new ProjectBar(container, callbacks);
    bar.update(items);
    return { container, bar, tabs: () => container.querySelectorAll('.grimoire-project-tab') };
  }

  it('draws a tab per scope, and the same list as a menu', () => {
    const { container, tabs } = draw([
      item({ isActive: true }),
      item({ id: 'a', label: 'Alpha', folder: 'Projects/A', isStreaming: true }),
      item({ id: 'b', label: 'Beta', needsAttention: true }),
    ]);

    expect(tabs()).toHaveLength(3);
    expect(tabs()[0].getAttribute('aria-current')).toBe('true');
    expect(tabs()[1].getAttribute('aria-label')).toBe('Alpha, working');
    expect(tabs()[2].getAttribute('aria-label')).toBe('Beta, waiting for you');
    expect(container.querySelector('.grimoire-project-menu').children).toHaveLength(3);
  });

  it('selects the whole vault or a project from its tab', () => {
    const { tabs } = draw([item({ isActive: true }), item({ id: 'a', label: 'Alpha' })]);

    press(tabs()[1]);
    press(tabs()[0]);

    expect(callbacks.onSelect.mock.calls).toEqual([['a'], [null]]);
  });

  it('offers project actions only while a project is shown', () => {
    expect(draw([item({ isActive: true })]).container.querySelectorAll('.grimoire-project-control')).toHaveLength(1);

    const { container } = draw([item({}), item({ id: 'a', label: 'Alpha', isActive: true })]);
    const controls = container.querySelectorAll('.grimoire-project-control');
    press(controls[1]);

    expect(callbacks.onActions).toHaveBeenCalledWith('a', controls[1]);
  });

  it('leaves the strip alone while nothing in it changes', () => {
    const items = [item({ isActive: true })];
    const { bar, tabs } = draw(items);
    const first = tabs()[0];

    bar.update([item({ isActive: true })]);

    expect(tabs()[0]).toBe(first);
  });
});
