import { type KeyboardEvent, useLayoutEffect, useRef, useState } from 'react';
import { api, messageOf, type Connection, type Model } from './protocol';

interface ModelPickerProps {
  model: string;
  models: Model[];
  onSelect: (reference: string) => void;
  onKeyDown: (event: KeyboardEvent<HTMLDivElement>) => void;
}

export function SettingsModelPicker({ model, models, onSelect, onKeyDown, inline = false }: ModelPickerProps & { inline?: boolean }) {
  const [query, setQuery] = useState('');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const input = useRef<HTMLInputElement>(null);
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    if (input.current?.closest('dialog[open]')) input.current.focus();
    return () => { mounted.current = false; };
  }, []);
  const reference = query.trim();
  const choices = models.filter(candidate => `${candidate.reference} ${candidate.name ?? ''}`.toLowerCase().includes(reference.toLowerCase()));
  const custom = reference.includes('/') && !models.some(candidate => candidate.reference === reference);
  async function validate() {
    if (pending) return;
    setError(''); setPending(true);
    try {
      const validated = await api<{ reference: string }>('GET', `/v1/model?reference=${encodeURIComponent(reference)}`);
      if (mounted.current) onSelect(validated.reference);
    } catch (e) {
      if (mounted.current) setError(`Could not use this model: ${messageOf(e)}`);
    } finally {
      if (mounted.current) setPending(false);
    }
  }
  return <div className="form settings-model-picker" onKeyDown={onKeyDown}>
    <label>Filter models or enter model reference<input ref={input} data-dialog-autofocus={!inline || undefined} placeholder="Search or enter a provider/model reference" value={query} readOnly={pending}
      onChange={event => { setQuery(event.target.value); setError(''); }} /></label>
    {choices.length > 0 && <div className="picker" role="group" aria-label="Matching models">
      {choices.slice(0, 70).map(candidate => <button type="button" className={candidate.reference === model ? 'selected' : ''} aria-current={candidate.reference === model || undefined}
        key={candidate.reference} disabled={pending} onClick={() => onSelect(candidate.reference)}><span>{candidate.name ?? candidate.reference}</span>{candidate.name && <small>{candidate.reference}</small>}</button>)}
    </div>}
    {choices.length > 70 && <p className="muted">Showing 70 models. Narrow your search to see others.</p>}
    {!choices.length && !custom && <p className="muted">{reference ? 'No matching models. Enter a provider/model reference to check it on the host.' : 'No models listed by this host. Enter a provider/model reference to change the current model.'}</p>}
    {custom && <div className="settings-actions"><button className="pill" type="button" data-picker-action aria-disabled={pending} onClick={() => void validate()}>Use {reference}</button></div>}
    {pending && <p role="status">Checking model on the host…</p>}
    {error && <p className="error" role="alert">{error}</p>}
  </div>;
}

const efforts = [['', 'Model default'], ['off', 'Off'], ['minimal', 'Minimal'], ['low', 'Low'], ['medium', 'Medium'], ['high', 'High'], ['xhigh', 'Extra high'], ['max', 'Max']];

export function ModelSettings({ connection, model, models, onSelect, onKeyDown, thinking, setThinking, systemPrompt, setSystemPrompt }: ModelPickerProps & {
  connection: Connection | null; thinking: string | null; setThinking: (value: string | null) => void;
  systemPrompt: string; setSystemPrompt: (value: string) => void;
}) {
  const [choosing, setChoosing] = useState(false);
  const choose = useRef<HTMLButtonElement>(null);
  return <>
    <div className="form settings-card">
      <h4>Model</h4>
      <p className="settings-wrap" aria-live="polite">{model || 'Host default'}</p>
      {connection ? <>
        {model !== connection.defaults.model && <p className="muted settings-wrap">Host default: {connection.defaults.model || 'Not specified'}</p>}
        <div className="settings-actions">
          <button type="button" className="pill" ref={choose} aria-expanded={choosing} aria-controls="settings-model-choices" onClick={() => setChoosing(!choosing)}>{choosing ? 'Hide model choices' : 'Choose model'}</button>
          {model !== connection.defaults.model && <button type="button" className="pill" onClick={() => { onSelect(connection.defaults.model); choose.current?.focus(); }}>Use host default model</button>}
        </div>
        <div id="settings-model-choices" hidden={!choosing}>{choosing && <SettingsModelPicker inline model={model} models={models} onSelect={reference => { onSelect(reference); setChoosing(false); choose.current?.focus(); }} onKeyDown={onKeyDown} />}</div>
      </> : <p className="muted">Connect to a host to choose a model.</p>}
    </div>
    <div className="form settings-card">
      <h4>Request overrides</h4>
      <div className="settings-row">
        <div><label htmlFor="settings-thinking">Reasoning effort</label><p id="settings-thinking-help">Available effort levels depend on the selected model.</p></div>
        <select id="settings-thinking" value={thinking ?? ''} aria-describedby="settings-thinking-help" onChange={event => setThinking(event.target.value || null)}>
          {thinking && !efforts.some(([value]) => value === thinking) && <option value={thinking}>{thinking}</option>}
          {efforts.map(([value, name]) => <option value={value} key={value}>{name}</option>)}
        </select>
      </div>
      <label htmlFor="settings-system-prompt">System prompt override</label>
      <textarea id="settings-system-prompt" aria-describedby="settings-system-prompt-help" value={systemPrompt} onChange={event => setSystemPrompt(event.target.value)} rows={3} />
      <p className="muted" id="settings-system-prompt-help">Leave blank to use the host’s configured instructions. This override is not saved when you quit.</p>
    </div>
  </>;
}
