import { useEffect, useState } from 'react';
import { RefreshCw } from 'lucide-react';
import type { ActivityLink, RefreshState } from './useWorkspace';

const refreshMessages: Record<RefreshState, string> = {
  idle: '',
  pending: 'Refreshing conversations…',
  updated: 'Conversations refreshed.',
  'list-failed': 'Couldn’t refresh the conversation list. Try Refresh again.',
  'conversation-failed': 'Couldn’t refresh this conversation. Try Refresh again.',
  failed: 'Couldn’t refresh conversations. Try Refresh again.',
  interrupted: 'The conversation refresh was interrupted. Try Refresh again if needed.',
};

export function useWindowOffline() {
  const [offline, setOffline] = useState(() => navigator.onLine === false);
  useEffect(() => {
    const update = () => setOffline(navigator.onLine === false);
    window.addEventListener('online', update);
    window.addEventListener('offline', update);
    update();
    return () => {
      window.removeEventListener('online', update);
      window.removeEventListener('offline', update);
    };
  }, []);
  return offline;
}

export function RefreshWorkspaceButton({ pending, shortcut, onRefresh }: { pending: boolean; shortcut: string; onRefresh: () => void }) {
  return <button className="pill connection-refresh" type="button" title={`Refresh workspace (${shortcut})`} aria-label="Refresh workspace" aria-disabled={pending}
    onClick={() => { if (!pending) onRefresh(); }}><RefreshCw size={14} aria-hidden="true" />Refresh</button>;
}

export function ConnectionStatus({ link, offline, refresh, onSettings }: { link: ActivityLink; offline: boolean; refresh: RefreshState; onSettings: () => void }) {
  // The webview's network signal is only a hint; the native activity stream is stronger evidence.
  const state = offline && link !== 'live' ? 'offline' : link;
  const message = state === 'live' ? undefined
    : state === 'connecting' ? { label: 'Connecting to hey', detail: 'Waiting for live updates.' }
    : state === 'reconnecting' ? { label: 'Reconnecting to hey', detail: 'Open conversations and queue information may be out of date.' }
    : state === 'offline' ? { label: 'Network appears offline', detail: 'Check your network. Open conversations and queue information may be out of date.' }
    : { label: 'Live updates unavailable', detail: 'Open conversations and queue information may be out of date.' };
  const feedback = refreshMessages[refresh];
  const visible = !!message || !!feedback;

  return <div className={`connection-status${visible ? ' connection-status-visible' : ''}`} data-testid="connection-status" data-connection-state={state}>
    <div role="status" className={visible ? 'connection-status-text' : 'connection-status-sr-only'}>
      {message ? <div><strong>{message.label}.</strong> {message.detail}</div> : <span className="connection-status-sr-only">Live updates active.</span>}
      {feedback && <div data-testid="workspace-refresh-feedback">{feedback}</div>}
    </div>
    {state === 'unavailable' && <button className="pill" type="button" onClick={onSettings}>Connection settings</button>}
  </div>;
}
