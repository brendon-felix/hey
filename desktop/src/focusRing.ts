const navigation = new Set(['Tab', 'ArrowUp', 'ArrowDown', 'ArrowLeft', 'ArrowRight', 'Home', 'End']);
const viNavigation = new Set(['j', 'k', 'g', 'G']);
const modifiers = new Set(['Shift', 'Control', 'Alt', 'Meta', 'CapsLock', 'Fn']);
const textEntry = 'textarea,[contenteditable="true"],input:not([type="checkbox"],[type="radio"],[type="range"],[type="button"],[type="submit"])';

/** Browsers match :focus-visible on any focused text field, even when code moved
 * focus there. Mark the root only while keyboard navigation is moving focus;
 * styles.css hides focus rings without the mark. */
export function trackFocusRing(root = document.documentElement) {
  let key = '';
  const show = (visible: boolean) => { root.toggleAttribute('data-keyboard-focus', visible); };
  const isText = (target: EventTarget | null) => target instanceof Element && !!target.closest(textEntry);
  // Capture first: editors and menus may stop these events.
  window.addEventListener('keydown', event => {
    if (modifiers.has(event.key)) return;
    const moves = event.ctrlKey ? /^[npud]$/.test(event.key)
      : navigation.has(event.key) || viNavigation.has(event.key) && !isText(event.target);
    key = moves && !event.altKey && !event.metaKey ? event.key : '';
    if (event.key !== 'Tab' && isText(event.target)) show(false);
  }, true);
  window.addEventListener('keyup', event => { if (event.key === key) key = ''; }, true);
  window.addEventListener('blur', event => { if (event.target === window) key = ''; });
  window.addEventListener('pointerdown', () => { key = ''; show(false); }, true);
  window.addEventListener('focusin', event => {
    if (isText(event.target)) show(key === 'Tab');
    else if (key) show(true);
  }, true);
}
