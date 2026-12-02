import { isClickInsideOverlay } from '@/features/chat/historyOverlayClick';

function targetInside(selector: string | null): EventTarget {
  return {
    closest: (query: string) => (
      selector !== null && query.split(', ').includes(selector) ? {} : null
    ),
  } as unknown as EventTarget;
}

describe('isClickInsideOverlay', () => {
  it.each(['.modal-container', '.menu'])('recognises a click inside %s', (selector) => {
    expect(isClickInsideOverlay(targetInside(selector))).toBe(true);
  });

  it('leaves any other click to close the panel', () => {
    expect(isClickInsideOverlay(targetInside(null))).toBe(false);
    expect(isClickInsideOverlay(null)).toBe(false);
  });
});
