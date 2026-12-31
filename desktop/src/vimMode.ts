import { EditorView } from '@codemirror/view';
import { getCM, Vim } from '@replit/codemirror-vim';

export type VimMode = 'insert' | 'normal';

export function setVimMode(view: EditorView, mode: VimMode) {
  const cm = getCM(view);
  const state = cm?.state.vim;
  if (!cm || !state || mode === 'insert' && state.insertMode) return;
  // Also drops a selection or a half-typed command.
  Vim.handleKey(cm, '<Esc>', 'user');
  if (mode === 'normal') return;
  // Normal mode can't rest past the last character, so a plain `i` there would split the last word.
  const { head } = view.state.selection.main;
  const line = view.state.doc.lineAt(head);
  Vim.handleKey(cm, line.length && head === line.to - 1 ? 'a' : 'i', 'user');
}

/** Whether inserted text came from dictation, such as macOS Voice Control, rather than a key. */
export function isDictation(inputType: string, text: string | null, keyed: boolean) {
  // WebKit gives dictation that has alternative transcriptions no input type.
  if (keyed || !text || !['insertText', 'insertCompositionText', ''].includes(inputType)) return false;
  // WebKit reports a dead key or IME's first character before its keydown, so one character is
  // ambiguous. A capital without Shift is a dictated word, such as "I".
  return text.length > 1 || /^\p{Lu}$/u.test(text);
}

/** Dictated text switches Normal mode to Insert before Vim can read it as commands. */
export function dictation() {
  let keyed = false;
  let restore: number | null = null;
  const track = (event: KeyboardEvent) => {
    keyed = event.type === 'keydown' || event.shiftKey || event.getModifierState('CapsLock');
    return false;
  };
  const resting = (view: EditorView) => {
    const state = getCM(view)?.state.vim;
    return !!state && !state.insertMode && !state.visualMode;
  };
  return EditorView.domEventHandlers({
    keydown: track,
    keyup: track,
    blur() { keyed = false; restore = null; return false; },
    compositionstart(_event, view) {
      restore = null;
      if (keyed || !resting(view)) return false;
      // WebKit fixes where a composition goes before beforeinput, so step past the last character
      // now, and back again if the text turns out not to be dictated.
      const { head } = view.state.selection.main;
      const line = view.state.doc.lineAt(head);
      if (line.length && head === line.to - 1) {
        restore = head;
        view.dispatch({ selection: { anchor: line.to } });
      }
      return false;
    },
    beforeinput(event, view) {
      const back = restore;
      restore = null;
      // A Visual selection is replaced by the text, as it is in any text field.
      if (!resting(view)) return false;
      // WebKit puts text that replaces a range in rich text in dataTransfer instead.
      const text = event.data ?? event.dataTransfer?.getData('text/plain') ?? null;
      if (!isDictation(event.inputType, text, keyed)) {
        if (back !== null) view.dispatch({ selection: { anchor: back } });
        return false;
      }
      setVimMode(view, 'insert');
      if (back !== null) view.dispatch({ selection: { anchor: back + 1 } });
      if (event.inputType === 'insertCompositionText' || !text || !event.cancelable) return false;
      // The browser would insert at the position from before the mode change.
      view.dispatch(view.state.replaceSelection(text), { userEvent: 'input.type', scrollIntoView: true });
      event.preventDefault();
      return true;
    },
  });
}
