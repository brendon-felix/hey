export type DesktopAction = 'new' | 'open' | 'commands' | 'sidebar' | 'settings' | 'back' | 'forward' | 'refresh' | 'help'
  | 'close' | 'quit' | 'minimize' | 'fullscreen' | 'next-pane' | 'previous-pane' | 'insert-mode' | 'normal-mode'
  | 'send' | 'stop' | 'plan' | 'tasks';

const common = new Map<string, DesktopAction>([
  ['n', 'new'], ['o', 'open'], ['k', 'open'], ['b', 'sidebar'], [',', 'settings'], ['r', 'refresh'], ['q', 'quit'],
]);

export function desktopShortcut(event: KeyboardEvent, mac: boolean, editing: boolean): DesktopAction | undefined {
  if (event.defaultPrevented || event.isComposing || event.keyCode === 229 || event.getModifierState('AltGraph')) return;
  const { altKey: alt, ctrlKey: ctrl, metaKey: meta, shiftKey: shift } = event;
  const key = event.key.toLowerCase();
  if (!alt && !ctrl && !meta) {
    if (key === 'f6') return shift ? 'previous-pane' : 'next-pane';
    if (!shift && key === 'f1') return 'help';
    if (!mac && !shift && key === 'f11') return 'fullscreen';
  }
  if (!mac && alt && !ctrl && !meta && !shift && !editing) {
    if (key === 'arrowleft') return 'back';
    if (key === 'arrowright') return 'forward';
  }
  if (mac && ctrl && meta && !alt && !shift && key === 'f') return 'fullscreen';
  if (ctrl && !shift && (mac ? meta && !alt : alt && !meta)) {
    if (key === 'i') return 'insert-mode';
    if (key === 'n') return 'normal-mode';
  }
  if (alt || !(mac ? meta && !ctrl : ctrl && !meta)) return;
  if (shift) {
    if (key === 'k') return 'commands';
    if (key === '?' || key === '/') return 'help';
    return;
  }
  if (mac) {
    if (key === 'w') return 'close';
    if (key === 'm') return 'minimize';
    if (key === '[') return 'back';
    if (key === ']') return 'forward';
  }
  return common.get(key);
}
