import { useLayoutEffect, useRef, useState } from 'react';
import { Terminal } from 'lucide-react';
import { copy } from './Views';

export type DevicePrompt = { verification_uri: string; prefilled: boolean; user_code: string };
export type ConnectionCommand = 'connect' | 'connect_workos' | 'import_cli';

export function SettingsConnection({ initialUrl, defaultUrl, connectedUrl, online, connect, forget, working, error, feedback, prompt, openVerification, cancelSignIn, onDirty }: {
  initialUrl: string; defaultUrl: string; connectedUrl?: string; online: boolean;
  connect: (command: ConnectionCommand, args?: Record<string, unknown>) => void;
  forget: () => void; working: boolean; error: string; feedback: string; prompt: DevicePrompt | null;
  openVerification: (url: string) => void; cancelSignIn: () => void; onDirty: (dirty: boolean) => void;
}) {
  const [originalUrl] = useState(initialUrl);
  const [url, setUrl] = useState(originalUrl);
  const [token, setToken] = useState('');
  const [copyFeedback, setCopyFeedback] = useState('');
  const [id, setId] = useState('');
  const [secret, setSecret] = useState('');
  const verify = useRef<HTMLButtonElement>(null);
  const forgetButton = useRef<HTMLButtonElement>(null);
  const failed = useRef<HTMLDivElement>(null);
  const wasWorking = useRef(working);
  useLayoutEffect(() => {
    onDirty(url !== originalUrl || !!(token || id || secret));
    return () => onDirty(false);
  }, [onDirty, url, originalUrl, token, id, secret]);
  useLayoutEffect(() => { if (prompt) verify.current?.focus(); }, [prompt]);
  useLayoutEffect(() => {
    if (!working && wasWorking.current) {
      if (error) failed.current?.focus();
      else if (feedback) forgetButton.current?.focus();
    }
    wasWorking.current = working;
  }, [working, error, feedback]);

  const connectionState = !connectedUrl ? 'Not connected' : online ? 'Connected' : 'Reconnecting';
  return <>
    <div className="settings-card settings-connection-state" aria-live="polite">
      <strong><i className={online ? 'online' : connectedUrl ? 'reconnecting' : ''} aria-hidden="true" />{connectionState}</strong>
      {connectedUrl && <span>{connectedUrl}</span>}
    </div>
    <form className="form settings-card" onSubmit={event => {
      event.preventDefault();
      if (working) return;
      setCopyFeedback('');
      const headers: Record<string, string> = {};
      if (id.trim()) headers['CF-Access-Client-Id'] = id.trim();
      if (secret.trim()) headers['CF-Access-Client-Secret'] = secret.trim();
      const submitter = (event.nativeEvent as SubmitEvent).submitter;
      if (submitter?.getAttribute('value') === 'token') {
        if (token) connect('connect', { url, token, headers });
      } else connect('connect_workos', { url, headers });
    }}>
      <h4>{connectedUrl ? 'Change connection' : 'Set up a connection'}</h4>
      <p className="muted">Use your existing hey CLI remote, or enter your server and choose how to sign in. Hey saves a successful connection in your system credential store.</p>
      <button className="pill" type="button" disabled={working} onClick={() => { setCopyFeedback(''); connect('import_cli'); }}><Terminal size={16} aria-hidden="true" /> Use my hey CLI remote</button>
      <div className="form-divider">or connect manually</div>
      <label>Server URL<input type="url" required disabled={working} value={url} onChange={event => setUrl(event.target.value)} placeholder={defaultUrl} /></label>
      <details className="proxy"><summary>Cloudflare Access service token</summary>
        <label>Client ID<input disabled={working} value={id} autoComplete="off" onChange={event => setId(event.target.value)} /></label>
        <label>Client secret<input type="password" disabled={working} value={secret} autoComplete="off" onChange={event => setSecret(event.target.value)} /></label>
      </details>
      {error && <div ref={failed} tabIndex={-1} className="error" role="alert">{error}</div>}
      {prompt ? <div className="form settings-device-prompt">
        <p role="status">{prompt.prefilled ? 'Confirm this code in your browser:' : 'If your browser asks for a code, paste:'} <code>{prompt.user_code}</code></p>
        <div className="settings-actions">
          <button ref={verify} className="pill primary" type="button" onClick={() => openVerification(prompt.verification_uri)}>Open WorkOS sign-in</button>
          <button className="pill" type="button" onClick={() => void copy(prompt.user_code).then(() => setCopyFeedback('Code copied'), () => setCopyFeedback('Could not copy the code. You can enter it manually.'))}>Copy code</button>
          <button className="pill" type="button" onClick={cancelSignIn}>Cancel sign-in</button>
        </div>
        {copyFeedback && <p role="status">{copyFeedback}</p>}
      </div> : <>
        <div className="settings-actions"><button className="pill primary" type="submit" disabled={working}>Sign in with WorkOS</button></div>
        <details className="proxy"><summary>Use a server token instead</summary>
          <label>Server token<input type="password" autoComplete="off" disabled={working} value={token} onChange={event => setToken(event.target.value)} placeholder="Bearer token" /></label>
          <button className="pill" type="submit" value="token" disabled={working || !token}>Connect with server token</button>
        </details>
        {working && <p role="status">Working on your connection…</p>}
      </>}
    </form>
    <div className="form settings-card">
      <h4>Saved connection</h4>
      <p className="muted">Remove saved sign-in details from this device. If this window is connected, it stays connected until you quit.</p>
      <div className="settings-actions"><button ref={forgetButton} className="pill" type="button" disabled={working} onClick={forget}>Forget saved connection</button></div>
      {feedback && <p role="status">{feedback}</p>}
    </div>
  </>;
}
