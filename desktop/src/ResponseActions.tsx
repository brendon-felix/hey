import { useEffect, useState } from 'react';
import { Check, Clipboard, GitFork, Pencil } from 'lucide-react';

// Keep the low-level operation promise-based, even when clipboard access throws
// synchronously or is unavailable in the webview.
export async function copy(text: string) {
  await navigator.clipboard.writeText(text);
}

export function CopyButton({ value, label = 'Copy', visibleLabel = false }: { value: string; label?: string; visibleLabel?: boolean }) {
  const [feedback, setFeedback] = useState<'idle' | 'copying' | 'copied' | 'failed'>('idle');
  useEffect(() => {
    if (feedback !== 'copied') return;
    const timer = window.setTimeout(() => setFeedback('idle'), 2500);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  const message = feedback === 'copied' ? 'Copied to clipboard.' : feedback === 'failed' ? 'Couldn’t copy. Try again.' : '';
  return <div className={`transcript-copy${visibleLabel ? ' transcript-copy-labeled' : ''}`}>
    <button type="button" className={visibleLabel ? 'response-action' : 'icon-button'} title={label} aria-label={label} aria-disabled={feedback === 'copying'} onClick={() => {
      if (feedback === 'copying') return;
      setFeedback('copying');
      void copy(value).then(() => setFeedback('copied'), () => setFeedback('failed'));
    }}>
      {feedback === 'copied' ? <Check aria-hidden /> : <Clipboard aria-hidden />}
      {visibleLabel && label}
    </button>
    <span className="copy-feedback" data-feedback={feedback} role="status">{message}</span>
  </div>;
}

export function ResponseActions({ role, text, live = false, onEdit, onFork }: {
  role: 'user' | 'assistant'; text: string; live?: boolean; onEdit?: () => void; onFork?: () => void;
}) {
  const hasText = !!text.trim();
  if (!hasText && !onEdit && !onFork) return null;
  const user = role === 'user';
  return <div className="message-actions response-actions" role="group" aria-label={user ? 'Message actions' : 'Response actions'}>
    {hasText && <CopyButton value={text} label={user ? 'Copy message' : live ? 'Copy response so far' : 'Copy response'} visibleLabel={!user} />}
    {onEdit && <button className="response-action" type="button" onClick={onEdit}><Pencil aria-hidden />Edit prompt</button>}
    {onFork && <button className="response-action" type="button" onClick={onFork}><GitFork aria-hidden />Branch from here</button>}
  </div>;
}
