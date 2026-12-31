import { type Ref, useImperativeHandle, useLayoutEffect, useRef } from 'react';
import { EditorState, Prec, Transaction } from '@codemirror/state';
import { EditorView, drawSelection, keymap, placeholder as hint } from '@codemirror/view';
import { defaultKeymap, history, historyKeymap, insertNewline } from '@codemirror/commands';
import { getCM, vim, Vim } from '@replit/codemirror-vim';
import { desktopShortcut } from './shortcuts';
import { dictation, setVimMode, type VimMode } from './vimMode';

export interface VimHandle { focus: (insert?: boolean) => void; setMode: (mode: VimMode) => void; replace: (from: number, to: number, text: string) => void }
interface Props {
  ref?: Ref<VimHandle>;
  value: string;
  onChange: (value: string) => void;
  label: string;
  placeholder?: string;
  onSend?: (explicit: boolean) => void;
  onFiles?: (files: File[]) => void;
  onLeave?: () => void;
  onCursor?: (position: number | null) => void;
  onModeChange?: (mode: string) => void;
  onPickerKey?: (event: KeyboardEvent) => boolean;
  picker?: { id: string; selectedId?: string };
  autoFocus?: boolean;
  startInInsertMode?: boolean;
}

export function VimEditor(props: Props) {
  const latest = useRef(props);
  latest.current = props;
  const parent = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const applying = useRef(false);
  function report(editor: EditorView) {
    const selection = editor.state.selection.main;
    latest.current.onCursor?.(editor.hasFocus && selection.empty && getCM(editor)?.state.vim?.insertMode ? selection.head : null);
  }
  useImperativeHandle(props.ref, () => ({ focus(insert = false) {
    const editor = view.current;
    if (!editor) return;
    editor.focus();
    const cm = getCM(editor);
    if (insert && cm?.state.vim && !cm.state.vim.insertMode) Vim.handleKey(cm, 'A', 'user');
    report(editor);
  }, setMode(mode) {
    const editor = view.current;
    if (!editor) return;
    editor.focus();
    setVimMode(editor, mode);
  }, replace(from, to, text) {
    const editor = view.current;
    if (!editor || to > editor.state.doc.length) return;
    editor.dispatch({ changes: { from, to, insert: text }, selection: { anchor: from + text.length }, userEvent: 'input.complete' });
    editor.focus();
  } }), []);

  useLayoutEffect(() => {
    const mount = parent.current;
    if (!mount) return;
    const editor = new EditorView({ parent: mount, state: EditorState.create({ doc: latest.current.value, extensions: [
      Prec.highest(dictation()),
      Prec.highest(EditorView.domEventHandlers({
        keydown(event, current) {
          if (event.isComposing || event.keyCode === 229) return false;
          const action = desktopShortcut(event, /Mac/.test(navigator.platform), true);
          if (action === 'insert-mode' || action === 'normal-mode') {
            setVimMode(current, action === 'insert-mode' ? 'insert' : 'normal');
            return true;
          }
          const state = getCM(current)?.state.vim;
          if (state?.insertMode && latest.current.onPickerKey?.(event)) return true;
          const input = state?.inputState;
          const pending = input?.operator || input?.keyBuffer?.length || input?.motionRepeat?.length || input?.prefixRepeat?.length;
          if (event.key === 'Escape' && latest.current.onLeave && !state?.insertMode && !state?.visualMode && !state?.exMode && !pending) {
            latest.current.onLeave();
            return true;
          }
          if (event.key !== 'Enter' || event.altKey || !latest.current.onSend) return false;
          const explicit = event.metaKey || event.ctrlKey;
          if (event.shiftKey && !explicit && state?.insertMode) return insertNewline(current);
          if (explicit || !event.shiftKey && state?.insertMode) {
            latest.current.onSend(explicit);
            return true;
          }
          return false;
        },
        paste(event) {
          const files = Array.from(event.clipboardData?.files ?? []);
          if (!files.length || !latest.current.onFiles) return false;
          latest.current.onFiles(files);
          return true;
        },
      })),
      // Keep Vim's transient search/Ex prompts, but not its permanent status row.
      Prec.high(vim()),
      history(), drawSelection(), keymap.of([...defaultKeymap, ...historyKeymap]),
      EditorView.lineWrapping,
      EditorView.contentAttributes.of({ 'aria-label': latest.current.label, 'aria-multiline': 'true', spellcheck: 'true' }),
      hint(latest.current.placeholder ?? ''),
      EditorView.updateListener.of(update => {
        if (update.docChanged && !applying.current) latest.current.onChange(update.state.doc.toString());
        if (update.docChanged || update.selectionSet || update.focusChanged) report(update.view);
      }),
    ] }) });
    view.current = editor;
    const cm = getCM(editor);
    const modeChanged = () => {
      latest.current.onModeChange?.(cm?.state.vim?.mode || 'normal');
      report(editor);
    };
    if (latest.current.startInInsertMode && cm) Vim.handleKey(cm, 'A', 'user');
    cm?.on('vim-mode-change', modeChanged);
    modeChanged();
    if (latest.current.autoFocus) editor.focus();
    return () => { cm?.off('vim-mode-change', modeChanged); view.current = null; editor.destroy(); };
  }, []);

  useLayoutEffect(() => {
    const editor = view.current;
    if (!editor || editor.state.doc.toString() === props.value) return;
    applying.current = true;
    try {
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: props.value }, annotations: Transaction.addToHistory.of(false) });
    } finally { applying.current = false; }
  }, [props.value]);

  useLayoutEffect(() => {
    const content = view.current?.contentDOM;
    if (!content) return;
    for (const [attribute, value] of Object.entries({ 'aria-controls': props.picker?.id, 'aria-activedescendant': props.picker?.selectedId, 'aria-autocomplete': props.onPickerKey ? 'list' : undefined })) {
      if (value) content.setAttribute(attribute, value); else content.removeAttribute(attribute);
    }
  }, [props.picker, props.onPickerKey]);

  return <div className="vim-editor" ref={parent} data-vim-autofocus={props.autoFocus || undefined} />;
}
