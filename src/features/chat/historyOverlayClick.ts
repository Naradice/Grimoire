/**
 * Whether a click landed in something drawn over the view: a dialog or a menu.
 *
 * Both are attached to the document body, so their clicks reach the listener
 * that closes the history panel on an outside click. Answering the delete
 * question is not leaving the panel that asked it.
 */
export function isClickInsideOverlay(target: EventTarget | null): boolean {
  const element = target as Element | null;
  return !!element?.closest?.('.modal-container, .menu');
}
