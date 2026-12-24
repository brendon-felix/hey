import { useId, useLayoutEffect, useRef, useState } from 'react';
import { copy } from './Views';
import './SettingsConnection.css';

export type DevicePrompt = { verification_uri: string; prefilled: boolean; user_code: string };
export type ConnectionCommand = 'connect' | 'connect_workos' | 'import_cli';

type SignInMethod = 'cli' | 'workos' | 'token';
const methods = [
  { id: 'cli', name: 'Use a hey CLI remote' },
  { id: 'workos', name: 'Browser sign-in (WorkOS)' },
  { id: 'token', name: 'Server token' },
] as const;

export function SettingsConnection({ initialUrl, defaultUrl, connectedUrl, online, connect, forget, working, error, feedback, prompt, openVerification, cancelSignIn, onDirty }: {
  initialUrl: string; defaultUrl: string; connectedUrl?: string; online: boolean;
  connect: (command: ConnectionCommand, args?: Record<string, unknown>) => void;
  forget: () => void; working: boolean; error: string; feedback: string; prompt: DevicePrompt | null;
  openVerification: (url: string) => void; cancelSignIn: () => void; onDirty: (dirty: boolean) => void;
}) {
  const fieldId = useId();
  const [originalUrl] = useState(initialUrl);
  const [url, setUrl] = useState(originalUrl);
  const [changing, setChanging] = useState(false);
  const [method, setMethod] = useState<SignInMethod | null>(null);
  const [token, setToken] = useState('');
  const [copyFeedback, setCopyFeedback] = useState('');
  const [id, setId] = useState('');
  const [secret, setSecret] = useState('');
  const [forgetting, setForgetting] = useState(false);
  const firstMethod = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => { if (changing) firstMethod.current?.focus(); }, [changing]);
  const verify = useRef<HTMLButtonElement>(null);
  const forgetButton = useRef<HTMLButtonElement>(null);
  const proxyId = useRef<HTMLInputElement>(null);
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
  const manual = method === 'workos' || method === 'token';
  const errorMessage = error && <div ref={failed} tabIndex={-1} className="error" role="alert">{error}</div>;

  return <div className="connection-settings">
    <section className="settings-card connection-settings-current" aria-label="Current connection">
      <div className="connection-settings-state" aria-live="polite">
        <strong><i className={connectedUrl ? online ? 'online' : 'reconnecting' : ''} aria-hidden="true" />{connectionState}</strong>
        {connectedUrl && <span>{connectedUrl}</span>}
      </div>
      {connectedUrl && <button className="pill" type="button" aria-expanded={changing}
        aria-controls={`${fieldId}-setup`} disabled={working} onClick={() => setChanging(!changing)}>{changing ? 'Hide sign-in options' : 'Change connection'}</button>}
    </section>
    <div id={`${fieldId}-setup`} hidden={!!connectedUrl && !changing}><form className="form settings-card connection-settings-setup" aria-labelledby={`${fieldId}-methods`} onSubmit={event => {
      event.preventDefault();
      if (working || prompt || !method || (method === 'token' && !token)) return;
      setForgetting(false);
      setCopyFeedback('');
      if (method === 'cli') {
        connect('import_cli');
        return;
      }
      const headers: Record<string, string> = {};
      if (id.trim()) headers['CF-Access-Client-Id'] = id.trim();
      if (secret.trim()) headers['CF-Access-Client-Secret'] = secret.trim();
      if (method === 'token') connect('connect', { url, token, headers });
      else connect('connect_workos', { url, headers });
    }}>
      <fieldset className="connection-settings-methods" disabled={working || !!prompt}>
        <legend id={`${fieldId}-methods`}>Sign-in method</legend>
        <div className="connection-settings-options">
          {methods.map(({ id, name }) => <label key={id} className="connection-settings-option">
            <input ref={id === 'cli' ? firstMethod : undefined} type="radio" name={`${fieldId}-method`} value={id} checked={method === id}
              onChange={() => setMethod(id)} />
            {name}
          </label>)}
        </div>
      </fieldset>
      {manual && <div className="connection-settings-fields">
        <label>Server URL<input type="url" required disabled={working || !!prompt} value={url} onChange={event => setUrl(event.target.value)} placeholder={defaultUrl} /></label>
        {method === 'token' && <label>Server token<input type="password" required autoComplete="off" disabled={working || !!prompt} value={token} onChange={event => setToken(event.target.value)} placeholder="Bearer token" /></label>}
        <details className="connection-settings-proxy">
          <summary><span>Cloudflare Access service token</span> <small>Optional</small></summary>
          <div className="connection-settings-proxy-body">
            <p className="muted">Only needed if your server uses Cloudflare Access.</p>
            <div className="connection-settings-proxy-fields">
              <label>Client ID<input ref={proxyId} disabled={working || !!prompt} value={id} autoComplete="off" onChange={event => setId(event.target.value)} /></label>
              <label>Client secret<input type="password" disabled={working || !!prompt} value={secret} autoComplete="off" onChange={event => setSecret(event.target.value)} /></label>
            </div>
            {(id || secret) && <div className="settings-actions">
              <button type="button" className="pill" disabled={working || !!prompt} onClick={() => {
                setId(''); setSecret(''); proxyId.current?.focus();
              }}>Clear proxy credentials</button>
            </div>}
          </div>
        </details>
      </div>}
      {!forgetting && errorMessage}
      {prompt ? <div className="form connection-settings-prompt">
        <strong>Continue in your browser</strong>
        <p role="status">{prompt.prefilled ? 'Confirm this code in your browser:' : 'If your browser asks for a code, paste:'} <code>{prompt.user_code}</code></p>
        <div className="settings-actions">
          <button ref={verify} className="pill primary" type="button" onClick={() => openVerification(prompt.verification_uri)}>Open WorkOS sign-in</button>
          <button className="pill" type="button" onClick={() => void copy(prompt.user_code).then(() => setCopyFeedback('Code copied'), () => setCopyFeedback('Could not copy the code. You can enter it manually.'))}>Copy code</button>
          <button className="pill" type="button" onClick={cancelSignIn}>Cancel sign-in</button>
        </div>
        {copyFeedback && <p role="status">{copyFeedback}</p>}
      </div> : <>
        {method && <div className="settings-actions">
          <button className="pill primary" type="submit" disabled={working || (method === 'token' && !token)}>
            {method === 'cli' ? 'Use my hey CLI remote' : method === 'workos' ? 'Sign in with WorkOS' : 'Connect with server token'}
          </button>
        </div>}
        {working && !forgetting && <p role="status">Working on your connection…</p>}
      </>}
    </form></div>
    <section className="form settings-card connection-settings-saved" aria-labelledby={`${fieldId}-saved`}>
      <h4 id={`${fieldId}-saved`}>Saved connection</h4>
      <p className="muted">{connectedUrl ? 'This window stays connected. Hey won’t use these credentials next time.' : 'Hey won’t use these credentials next time.'}</p>
      <div className="settings-actions"><button ref={forgetButton} className="pill" type="button" disabled={working || !!prompt} onClick={() => {
        setForgetting(true); forget();
      }}>Forget saved connection</button></div>
      {forgetting && errorMessage}
      {working && forgetting && <p role="status">Removing saved connection…</p>}
      {feedback && <p role="status">{feedback}</p>}
    </section>
  </div>;
}
