import { type Ref, useImperativeHandle, useLayoutEffect, useRef } from 'react';
import { EditorState, Prec, Transaction } from '@codemirror/state';
import { EditorView, drawSelection, keymap, placeholder as hint } from '@codemirror/view';
import { defaultKeymap, history, historyKeymap, insertNewline } from '@codemirror/commands';
import { getCM, vim, Vim } from '@replit/codemirror-vim';

export interface VimHandle { focus: (insert?: boolean) => void }
interface Props {
  ref?: Ref<VimHandle>;
  value: string;
  onChange: (value: string) => void;
  label: string;
  placeholder?: string;
  onSend?: (explicit: boolean) => void;
  onFiles?: (files: File[]) => void;
  onLeave?: () => void;
  autoFocus?: boolean;
}

export function VimEditor(props: Props) {
  const latest = useRef(props);
  latest.current = props;
  const parent = useRef<HTMLDivElement>(null);
  const view = useRef<EditorView | null>(null);
  const applying = useRef(false);
  useImperativeHandle(props.ref, () => ({ focus(insert = false) {
    const editor = view.current;
    if (!editor) return;
    editor.focus();
    const cm = getCM(editor);
    if (insert && cm?.state.vim && !cm.state.vim.insertMode) Vim.handleKey(cm, 'A', 'user');
  } }), []);

  useLayoutEffect(() => {
    const mount = parent.current;
    if (!mount) return;
    const editor = new EditorView({ parent: mount, state: EditorState.create({ doc: latest.current.value, extensions: [
      Prec.highest(EditorView.domEventHandlers({
        keydown(event, current) {
          if (event.isComposing || event.keyCode === 229) return false;
          const state = getCM(current)?.state.vim;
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
      Prec.high(vim({ status: true })),
      history(), drawSelection(), keymap.of([...defaultKeymap, ...historyKeymap]),
      EditorView.lineWrapping,
      EditorView.contentAttributes.of({ 'aria-label': latest.current.label, 'aria-multiline': 'true', spellcheck: 'true' }),
      hint(latest.current.placeholder ?? ''),
      EditorView.updateListener.of(update => {
        if (update.docChanged && !applying.current) latest.current.onChange(update.state.doc.toString());
      }),
    ] }) });
    view.current = editor;
    if (latest.current.autoFocus) editor.focus();
    return () => { view.current = null; editor.destroy(); };
  }, []);

  useLayoutEffect(() => {
    const editor = view.current;
    if (!editor || editor.state.doc.toString() === props.value) return;
    applying.current = true;
    try {
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: props.value }, annotations: Transaction.addToHistory.of(false) });
    } finally { applying.current = false; }
  }, [props.value]);

  return <div className="vim-editor" ref={parent} data-vim-autofocus={props.autoFocus || undefined} />;
}
