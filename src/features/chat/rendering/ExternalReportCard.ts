import type { ExternalAgentReport, ExternalAgentTask, ExternalAgentTaskPart } from '../../../core/types';
import { t } from '../../../i18n/i18n';
import type { TranslationKey } from '../../../i18n/types';

/** Reads the whole of a task from Core: its latest words and its artifacts. */
export type ReadExternalTask = (taskId: string) => Promise<ExternalAgentTask | null>;

const STATES: Record<string, TranslationKey> = {
  TASK_STATE_SUBMITTED: 'chat.ui.externalReport.state.working',
  TASK_STATE_WORKING: 'chat.ui.externalReport.state.working',
  TASK_STATE_COMPLETED: 'chat.ui.externalReport.state.completed',
  TASK_STATE_INPUT_REQUIRED: 'chat.ui.externalReport.state.inputRequired',
  TASK_STATE_AUTH_REQUIRED: 'chat.ui.externalReport.state.authRequired',
  TASK_STATE_FAILED: 'chat.ui.externalReport.state.failed',
  TASK_STATE_CANCELED: 'chat.ui.externalReport.state.canceled',
  TASK_STATE_REJECTED: 'chat.ui.externalReport.state.rejected',
};

/**
 * What an external agent answered, for the person to read in place of the words the agent here was
 * given. Everything from outside is set as plain text: markdown would load its images, follow its
 * embeds and run the code blocks other plugins claim.
 */
export function renderExternalReports(
  container: HTMLElement,
  reports: readonly ExternalAgentReport[],
  givenToAgent: string,
  readTask: ReadExternalTask | null,
): void {
  for (const report of reports) renderCard(container, report, readTask);
  const given = container.createEl('details', { cls: 'grimoire-external-report-given' });
  given.createEl('summary', { text: t('chat.ui.externalReport.given') });
  given.createEl('pre', { cls: 'grimoire-external-report-text', text: givenToAgent });
}

function renderCard(
  container: HTMLElement,
  report: ExternalAgentReport,
  readTask: ReadExternalTask | null,
): void {
  const card = container.createDiv({ cls: 'grimoire-external-report' });
  const header = card.createDiv({ cls: 'grimoire-external-report-header' });
  header.createSpan({
    cls: 'grimoire-external-report-title',
    text: t('chat.ui.externalReport.title', { name: report.agent }),
  });
  const state = STATES[report.state];
  header.createSpan({ cls: 'grimoire-external-report-state', text: state ? t(state) : report.state });
  if (report.asked) {
    card.createDiv({
      cls: 'grimoire-external-report-asked',
      text: t('chat.ui.externalReport.asked', { text: report.asked }),
    });
  }
  const question = report.state === 'TASK_STATE_INPUT_REQUIRED';
  card.createDiv({
    cls: 'grimoire-external-report-label',
    text: t(question ? 'chat.ui.externalReport.question' : 'chat.ui.externalReport.answer'),
  });
  const said = card.createEl('pre', {
    cls: 'grimoire-external-report-text',
    text: report.said || t('chat.ui.externalReport.none'),
  });
  if (report.failure) {
    card.createDiv({
      cls: 'grimoire-external-report-failure',
      text: t('chat.ui.externalReport.failure', { reason: report.failure }),
    });
  }
  const rest = card.createDiv({ cls: 'grimoire-external-report-rest' });
  if (report.artifacts > 0) {
    rest.createDiv({
      cls: 'grimoire-external-report-label',
      text: t('chat.ui.externalReport.artifacts', { count: report.artifacts }),
    });
  }
  const footer = card.createDiv({ cls: 'grimoire-external-report-footer' });
  footer.createSpan({ cls: 'grimoire-external-report-note', text: t('chat.ui.externalReport.untrusted') });
  let whole = report.said;

  if (readTask && (report.truncated || report.artifacts > 0)) {
    const more = footer.createEl('button', { text: t('chat.ui.externalReport.showAll') });
    const status = rest.createDiv({ cls: 'grimoire-external-report-note' });
    more.addEventListener('click', () => {
      more.disabled = true;
      status.setText(t('chat.ui.externalReport.loading'));
      void readTask(report.taskId).then((task) => {
        if (!task) throw new Error('unavailable');
        status.remove();
        more.remove();
        renderNow(rest, task, report, (latest) => {
          whole = latest;
          said.setText(latest);
        });
      }).catch(() => {
        more.disabled = false;
        status.setText(t('chat.ui.externalReport.unavailable'));
      });
    });
  }

  if (!report.said) return;
  const copy = footer.createEl('button', { text: t('chat.ui.externalReport.copy') });
  copy.addEventListener('click', () => {
    void navigator.clipboard.writeText(whole).then(() => {
      copy.setText(t('chat.ui.externalReport.copied'));
    }).catch(() => undefined);
  });
}

/**
 * What Core holds of the task now. Only the very message this card was made from completes its
 * answer: a task asked again stands in the same state with another question. Anything else, and
 * the artifacts, which carry no date of their own, are shown as the task's present.
 */
function renderNow(
  container: HTMLElement,
  task: ExternalAgentTask,
  report: ExternalAgentReport,
  complete: (latest: string) => void,
): void {
  const latest = textOf(task.status?.message?.parts);
  const same = report.messageId !== undefined && task.status?.message?.messageId === report.messageId;
  if (same) {
    if (report.truncated && latest) complete(latest);
  } else if (latest) {
    const state = STATES[task.status?.state ?? ''];
    container.createDiv({
      cls: 'grimoire-external-report-label',
      text: t('chat.ui.externalReport.now', { state: state ? t(state) : task.status?.state ?? '?' }),
    });
    container.createEl('pre', { cls: 'grimoire-external-report-text', text: latest });
  }
  if (!task.artifacts?.length) return;
  container.createDiv({ cls: 'grimoire-external-report-label', text: t('chat.ui.externalReport.artifactsNow') });
  renderArtifacts(container, task);
}

function renderArtifacts(container: HTMLElement, task: ExternalAgentTask): void {
  for (const artifact of task.artifacts ?? []) {
    const block = container.createEl('details', { cls: 'grimoire-external-report-artifact' });
    block.createEl('summary', { text: artifact.name || artifact.artifactId });
    for (const part of artifact.parts) {
      block.createEl('pre', { cls: 'grimoire-external-report-text', text: describePart(part) });
    }
  }
}

/** A part as words. An address is shown and never fetched; bytes are only counted. */
function describePart(part: ExternalAgentTaskPart): string {
  if (part.text !== undefined) return part.text;
  if (part.url !== undefined) return part.url;
  if (part.data !== undefined) return JSON.stringify(part.data, null, 2);
  return t('chat.ui.externalReport.binary', {
    type: part.mediaType || part.filename || '?',
    count: part.raw?.length ?? 0,
  });
}

function textOf(parts: readonly ExternalAgentTaskPart[] | undefined): string {
  return (parts ?? []).flatMap(part => part.text === undefined ? [] : [part.text]).join('\n');
}
