import { createMockEl } from '@test/helpers/mockElement';

import { clonePersistedMessages } from '@/core/bootstrap/SessionStorage';
import type { ExternalAgentReport, ExternalAgentTask } from '@/core/types';
import { renderExternalReports } from '@/features/chat/rendering/ExternalReportCard';

const report: ExternalAgentReport = {
  taskId: 'task-1',
  agent: 'reviewer',
  state: 'TASK_STATE_COMPLETED',
  asked: 'Review the plan',
  messageId: 'm1',
  said: '![img](https://example.com/x.png) start',
  truncated: true,
  artifacts: 1,
};

const whole: ExternalAgentTask = {
  status: { state: 'TASK_STATE_COMPLETED', message: { messageId: 'm1', parts: [{ text: 'the whole answer' }] } },
  artifacts: [{
    artifactId: 'report',
    name: 'report.md',
    parts: [{ text: '<b>body</b>' }, { url: 'https://example.com/f' }],
  }],
};

const texts = (element: any, cls: string): string[] => element.querySelectorAll(`.${cls}`).map((found: any) => found.textContent);
const buttons = (element: any): any[] => {
  const found = element.tagName === 'BUTTON' ? [element] : [];
  return [...found, ...element.children.flatMap(buttons)];
};
const settle = () => new Promise(resolve => setImmediate(resolve));

describe('external agent report card', () => {
  it('shows what an outside agent said as plain text, with what the agent here was given folded away', () => {
    const container = createMockEl();
    renderExternalReports(container, [report], '[Grimoire task task-1] You were woken.', null);

    expect(texts(container, 'grimoire-external-report-text')).toEqual([
      '![img](https://example.com/x.png) start',
      '[Grimoire task task-1] You were woken.',
    ]);
    expect(texts(container, 'grimoire-external-report-title')[0]).toContain('reviewer');
    // Without Core there is nothing more to offer than what was kept.
    expect(buttons(container)).toHaveLength(1);
  });

  it('reads the whole answer and the artifacts from Core when asked', async () => {
    const container = createMockEl();
    const read = jest.fn().mockResolvedValue(whole);
    renderExternalReports(container, [report], 'given', read);
    expect(read).not.toHaveBeenCalled();

    buttons(container)[0].click();
    await settle();

    expect(read).toHaveBeenCalledWith('task-1');
    expect(texts(container, 'grimoire-external-report-text')).toEqual(
      ['the whole answer', '<b>body</b>', 'https://example.com/f', 'given'],
    );
  });

  it('keeps a question card as it was once the task has moved on', async () => {
    const container = createMockEl();
    const question = { ...report, state: 'TASK_STATE_INPUT_REQUIRED', said: 'which colour' };
    renderExternalReports(container, [{ ...question, messageId: 'asked' }], 'given', jest.fn().mockResolvedValue(whole));

    buttons(container)[0].click();
    await settle();

    expect(texts(container, 'grimoire-external-report-text')[0]).toBe('which colour');
  });

  it('does not take a later question in the same state for its own', async () => {
    const container = createMockEl();
    const first = { ...report, state: 'TASK_STATE_INPUT_REQUIRED', said: 'question A' };
    const later: ExternalAgentTask = {
      status: { state: 'TASK_STATE_INPUT_REQUIRED', message: { messageId: 'm2', parts: [{ text: 'question B' }] } },
    };
    renderExternalReports(container, [first], 'given', jest.fn().mockResolvedValue(later));

    buttons(container)[0].click();
    await settle();

    expect(texts(container, 'grimoire-external-report-text')).toEqual(['question A', 'question B', 'given']);
    expect(texts(container, 'grimoire-external-report-label').join(' ')).toContain('The task now');
  });

  it('keeps the snapshot where the report does not say which message it was', async () => {
    const container = createMockEl();
    const { messageId: _, ...unnamed } = report;
    renderExternalReports(container, [unnamed], 'given', jest.fn().mockResolvedValue(whole));

    buttons(container)[0].click();
    await settle();

    expect(texts(container, 'grimoire-external-report-text')[0]).toBe(report.said);
  });

  it('says so and can be asked again when Core cannot be read', async () => {
    const container = createMockEl();
    const read = jest.fn().mockRejectedValue(new Error('down'));
    renderExternalReports(container, [report], 'given', read);

    const more = buttons(container)[0];
    more.click();
    await settle();

    expect(more.disabled).toBe(false);
    expect(texts(container, 'grimoire-external-report-note').join(' ')).toContain('Could not read');
  });

  it('is kept with the message it was drawn for', () => {
    const [kept] = clonePersistedMessages([
      { id: 'core-run-1', role: 'user', content: 'given', timestamp: 1, externalReports: [report] },
    ]);

    expect(kept.externalReports).toEqual([report]);
  });
});
