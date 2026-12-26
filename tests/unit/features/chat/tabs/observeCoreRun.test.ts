import { observedMessageId } from '@/features/chat/controllers/InputController';
import { observeCoreRun } from '@/features/chat/tabs/tabProjectionExecution';

const asked = observedMessageId('run-1');

function setup(messages: { id: string; role: string; content: string }[] = []) {
  const sendMessage = jest.fn(async () => undefined);
  const tab = { state: { isStreaming: false, messages }, controllers: { inputController: { sendMessage } } };
  const coordinator = {
    dropMessages: jest.fn(async () => undefined),
    saveBackgroundAnswer: jest.fn(async () => true),
  };
  const look = (run: { running: boolean; output?: string; createdAtMs?: number }) => observeCoreRun(
    tab as never,
    { runId: 'run-1', display: 'Build it', ownsCompletion: true, createdAtMs: 7, ...run },
    coordinator as never,
    'conv-1',
  );
  return { tab, coordinator, sendMessage, look };
}

describe('drawing a run Core began', () => {
  it('watches it once, however often it is looked at', () => {
    const { look, sendMessage, coordinator } = setup();

    look({ running: true });
    look({ running: true });

    expect(sendMessage).toHaveBeenCalledTimes(1);
    expect(sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      turnRequestOverride: { text: 'Build it', observedRunId: 'run-1', observedAskedAtMs: 7 },
    }));
    expect(coordinator.dropMessages).not.toHaveBeenCalled();
  });

  it('dates the answer of a run that had already finished by when Core ran it', () => {
    const { look, sendMessage } = setup();

    look({ running: false, output: 'Done.' });

    expect(sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      turnRequestOverride: {
        text: 'Build it', observedRunId: 'run-1', observedAskedAtMs: 7, observedAnsweredAtMs: 7,
      },
    }));
  });

  const settle = () => new Promise(resolve => setTimeout(resolve, 0));

  it('tries again when drawing added nothing, then keeps the answer itself', async () => {
    const { look, sendMessage, coordinator, tab } = setup();
    const run = { running: false, output: 'Done.' };

    for (let i = 0; i < 12 && !coordinator.saveBackgroundAnswer.mock.calls.length; i += 1) {
      expect(look(run)).toBe(false);
      await settle();
    }

    expect(sendMessage).toHaveBeenCalledTimes(3);
    expect(coordinator.saveBackgroundAnswer).toHaveBeenCalledWith('conv-1', {
      messageId: 'assistant-core-run-1', text: 'Done.', occurredAt: 7,
    });
    // Not finished with until the answer is really in the chat.
    expect(look(run)).toBe(false);
    tab.state.messages.push({ id: 'assistant-core-run-1', role: 'assistant', content: 'Done.' });
    expect(look(run)).toBe(true);
    expect(sendMessage).toHaveBeenCalledTimes(3);
  });

  it('does not call a run finished while its drawing is still being sent', () => {
    const { look, sendMessage } = setup();
    sendMessage.mockImplementation(() => new Promise<undefined>(() => undefined));

    expect(look({ running: false, output: 'Done.' })).toBe(false);
    expect(look({ running: false, output: 'Done.' })).toBe(false);
    expect(sendMessage).toHaveBeenCalledTimes(1);
  });

  it('draws a half-seen run again from the start while it is still running', () => {
    const { look, sendMessage, coordinator } = setup([
      { id: asked, role: 'user', content: 'Build it' },
      { id: 'assistant-run-a', role: 'assistant', content: 'Step 1.' },
    ]);

    expect(look({ running: true })).toBe(false);

    expect(coordinator.dropMessages).toHaveBeenCalledWith('conv-1', [asked, 'assistant-run-a']);
    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('replaces a half answer with the whole one once the run has finished', async () => {
    const { look, coordinator } = setup([
      { id: asked, role: 'user', content: 'Build it' },
      { id: 'assistant-run-a', role: 'assistant', content: 'Step 1.' },
    ]);

    expect(look({ running: false, output: 'Step 1. Step 2. Done.' })).toBe(false);
    await new Promise(resolve => setTimeout(resolve, 0));

    expect(coordinator.dropMessages).toHaveBeenCalledWith('conv-1', ['assistant-run-a']);
    expect(coordinator.saveBackgroundAnswer).toHaveBeenCalledWith('conv-1', expect.objectContaining({
      messageId: 'assistant-core-run-1', text: 'Step 1. Step 2. Done.', occurredAt: 7,
    }));
  });

  it('removes a second copy of the answer and then leaves the chat alone', () => {
    const whole = [
      { id: asked, role: 'user', content: 'Build it' },
      { id: 'assistant-run-b', role: 'assistant', content: 'Done.' },
    ];
    const doubled = setup([{ id: 'assistant-run-a', role: 'assistant', content: 'Done.' }, ...whole]);
    const tidy = setup(whole);

    expect(doubled.look({ running: false, output: 'Done.' })).toBe(false);
    expect(doubled.coordinator.dropMessages).toHaveBeenCalledWith('conv-1', ['assistant-run-a']);
    expect(tidy.look({ running: false, output: 'Done.' })).toBe(true);
  });
});

describe('drawing a run that reports an external agent', () => {
  it('hands the report to the turn that draws it', () => {
    const { tab, coordinator, sendMessage } = setup();
    const external = [{
      taskId: 't', agent: 'reviewer', state: 'TASK_STATE_COMPLETED', asked: 'a', said: 'b', truncated: false, artifacts: 0,
    }];

    observeCoreRun(
      tab as never,
      { runId: 'run-1', display: 'Woken', ownsCompletion: false, createdAtMs: 7, running: true, external },
      coordinator as never,
      'conv-1',
    );

    expect(sendMessage).toHaveBeenCalledWith(expect.objectContaining({
      turnRequestOverride: expect.objectContaining({ observedExternalReports: external }),
    }));
  });
});
