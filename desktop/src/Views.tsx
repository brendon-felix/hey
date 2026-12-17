import { createContext, memo, type ReactNode, useContext, useEffect, useRef, useState } from 'react';
import type { Components } from 'react-markdown';
import { invoke } from '@tauri-apps/api/core';
import { ArrowDown, ArrowUp, Check, ChevronRight, CircleHelp, Clipboard, Code2, FileText, GitFork, Layers3, LoaderCircle, Pencil, Settings2, Square, Terminal, X } from 'lucide-react';
import Markdown, { defaultUrlTransform } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import remarkMath from 'remark-math';
import rehypeKatex from 'rehype-katex';
import 'katex/dist/katex.min.css';
import { MermaidDiagram } from './MermaidDiagram';
import { bracketMath, imageSource } from './richContent';
import type { Ask, Part, Row } from './protocol';
import { changesOf, isFileChange, isShell, pretty, replyText, resultImages, toolLabel, toolResult } from './protocol';

export const copy = (text: string) => navigator.clipboard.writeText(text);
export function IconButton({ label, children, onClick, className = '', disabled = false }: { label: string; children: ReactNode; onClick: () => void; className?: string; disabled?: boolean }) {
  return <button type="button" className={`icon-button ${className}`} title={label} aria-label={label} onClick={onClick} disabled={disabled}>{children}</button>;
}

export function CopyButton({ value, label = 'Copy' }: { value: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  return <IconButton label={copied ? 'Copied' : label} onClick={() => {
    void copy(value).then(() => { setCopied(true); window.setTimeout(() => setCopied(false), 1300); }).catch(() => setCopied(false));
  }}>{copied ? <Check /> : <Clipboard />}</IconButton>;
}

function Code({ code, language = '', label }: { code: string; language?: string; label?: string }) {
  const lines = language === 'diff' || language === 'patch' ? code.split('\n') : null;
  const [tokens, setTokens] = useState<{ code: string; language: string; html: string }>();
  useEffect(() => {
    if (!language || ['diff', 'patch', 'mermaid'].includes(language)) return;
    let dead = false;
    void import('./highlight').then(({ highlight }) => {
      if (!dead) setTokens({ code, language, html: highlight(code, language) });
    }).catch(() => {});
    return () => { dead = true; };
  }, [code, language]);
  const html = tokens?.code === code && tokens.language === language ? tokens.html : '';
  return <div className="code-block"><div className="code-caption"><span>{label || language || 'Code'}</span><CopyButton value={code} label="Copy code" /></div>
    <pre>{html ? <code dangerouslySetInnerHTML={{ __html: html }} /> : <code>{lines ? lines.map((line, i) => <span className={line.startsWith('+') ? 'addition' : line.startsWith('-') ? 'deletion' : ''} key={i}>{line}{i < lines.length - 1 ? '\n' : ''}</span>) : code}</code>}</pre></div>;
}

function TranscriptImage({ src, alt }: { src: string; alt: string }) {
  const safe = imageSource(src);
  const [allowed, setAllowed] = useState('');
  const [failed, setFailed] = useState('');
  if (!safe || failed === safe) return <span className="image-fallback muted">{alt} · Image unavailable</span>;
  if (safe.startsWith('https:') && allowed !== safe) return <button className="image-fallback pill" onClick={() => setAllowed(safe)}>Load image · {alt}</button>;
  return <img className="transcript-image" src={safe} alt={alt} loading="lazy" decoding="async" referrerPolicy="no-referrer" onError={() => setFailed(safe)} />;
}

const katexOptions = { trust: false, maxExpand: 200, maxSize: 20 };
const CompleteReply = createContext(true);
function ReplyDiagram({ source, fallback }: { source: string; fallback: ReactNode }) {
  return <MermaidDiagram source={source} complete={useContext(CompleteReply)} fallback={fallback} />;
}
const richComponents: Components = {
    a: ({ href, children }) => href?.startsWith('https://') || href?.startsWith('http://') ? <a href={href} onClick={event => { event.preventDefault(); void invoke('open_link', { url: href }).catch(() => {}); }} onAuxClick={event => event.preventDefault()}>{children}</a> : <span>{children}</span>,
    img: ({ alt, src }) => <TranscriptImage src={typeof src === 'string' ? src : ''} alt={alt || 'Image'} />,
    pre: ({ children, node }) => {
      const fenced = node?.children.find(child => child.type === 'element' && child.tagName === 'code');
      if (fenced?.type !== 'element') return <pre>{children}</pre>;
      const classes = fenced.properties.className;
      const lang = (Array.isArray(classes) ? classes.join(' ') : String(classes ?? '')).match(/(?:^|\s)language-([^\s]+)/)?.[1]?.toLowerCase();
      const code = fenced.children.map(child => child.type === 'text' ? child.value : '').join('').replace(/\n$/, '');
      const block = <Code code={code} language={lang} />;
      return lang === 'mermaid' ? <ReplyDiagram source={code} fallback={block} /> : block;
    },
    table: ({ children }) => <div className="table-scroll"><table>{children}</table></div>,
};
export const RichText = memo(function RichText({ source, complete = true }: { source: string; complete?: boolean }) {
  return <CompleteReply.Provider value={complete}><div className="markdown"><Markdown remarkPlugins={[remarkGfm, remarkMath]} rehypePlugins={[[rehypeKatex, katexOptions]]} skipHtml
    urlTransform={(url, key, node) => key === 'src' && node.tagName === 'img' ? imageSource(url) : defaultUrlTransform(url)} components={richComponents}>{bracketMath(source)}</Markdown></div></CompleteReply.Provider>;
});

export function ReplyParts({ parts, inspect }: { parts: Part[]; inspect: (part: Part) => void }) {
  const groups: { start: number; parts: Part[]; activity: boolean }[] = [];
  parts.forEach((part, start) => {
    const activity = part.kind === 'tool' || part.kind === 'thought' || part.kind === 'agent';
    const last = groups.at(-1);
    if (activity && last?.activity) last.parts.push(part);
    else groups.push({ start, parts: [part], activity });
  });
  return <>{groups.map(({ start, parts: batch, activity }) => {
    const part = batch[0];
    if (activity) {
      const calls = batch.filter(p => p.kind === 'tool');
      const agents = batch.filter(p => p.kind === 'agent');
      const commands = calls.filter(p => isShell(p.name)).length;
      const changes = calls.filter(p => isFileChange(p.name)).length;
      const count = (n: number, label: string) => n ? `${n} ${label}${n === 1 ? '' : 's'}` : '';
      const label = [count(commands, 'command'), count(changes, 'file change'), count(calls.length - commands - changes, 'action'), count(agents.length, 'subagent')].filter(Boolean).join(' · ') || 'Reasoning';
      return <details className="activity-group" key={start}><summary><ChevronRight size={13} /><Layers3 size={15} />{label}</summary>
        <div className="action-list">{batch.map((p, i) => p.kind === 'tool' ? <button className="action-row" key={i} onClick={() => inspect(p)}>
          {isShell(p.name) ? <Terminal /> : isFileChange(p.name) ? <FileText /> : <Code2 />}<strong>{p.name.replaceAll('_', ' ')}</strong><span>{toolLabel(p)}</span><ChevronRight /></button>
          : p.kind === 'agent' ? <button className="action-row" key={i} onClick={() => inspect(p)}><Layers3 /><strong>{p.label}</strong><span>{p.done ? 'Finished' : 'In progress'}</span><ChevronRight /></button>
          : <div className="action-row muted" key={i}><CircleHelp />{p.kind === 'thought' ? p.text : ''}</div>)}</div></details>;
    }
    if (part.kind === 'text') return <RichText key={start} source={part.text} complete={part.closed === true} />;
    if (part.kind === 'image') return <TranscriptImage key={start} src={part.src} alt={part.alt} />;
    if (part.kind === 'steer') return <div className="bubble-row" key={start}><div className="bubble"><small>Steered</small>{part.text}</div></div>;
    if (part.kind === 'summary') return <details className="notice" key={start}><summary>Context compacted</summary><RichText source={part.text} /></details>;
    if (part.kind === 'notice') return <div className="notice" key={start}>{part.text}</div>;
    return null;
  })}</>;
}

export function Message({ row, onEdit, onFork, inspect }: { row: Row; onEdit?: () => void; onFork?: () => void; inspect: (part: Part) => void }) {
  if (row.role === 'summary') return <details className="notice"><summary>Earlier conversation summarized</summary><RichText source={row.text ?? ''} /></details>;
  const text = row.text ?? replyText(row.parts);
  return <article className={`message ${row.role}`} aria-label={row.role === 'user' ? 'Your message' : 'Hey response'}>
    {row.role === 'user' ? <div className="bubble-row"><div className="bubble">{row.images?.map((src, i) => <TranscriptImage src={src} key={i} alt="Sent attachment" />)}{text}</div></div> : <ReplyParts parts={row.parts ?? []} inspect={inspect} />}
    <div className="message-actions">{text && <CopyButton value={text} label="Copy message" />}{onEdit && <IconButton label="Edit prompt" onClick={onEdit}><Pencil /></IconButton>}{onFork && <IconButton label="Branch from here" onClick={onFork}><GitFork /></IconButton>}</div>
  </article>;
}

export function ToolDetail({ part }: { part: Extract<Part, { kind: 'tool' }> }) {
  const args = pretty(part.args);
  const result = toolResult(part.result);
  const changes = changesOf(part);
  const images = resultImages(part.result);
  return <div className="tool-detail">{part.machine && <p className="muted">Executed on {part.machine}</p>}
    {changes && <Code code={changes} language="diff" label="File changes" />}
    {part.output && <Code code={part.output} label="Live output" />}
    {result && <Code code={result} label={isShell(part.name) ? 'Command result' : 'Result'} />}
    {images.map((src, i) => <TranscriptImage key={i} src={src} alt="Tool output image" />)}
    {!result && !part.output && !images.length && <p className="muted">No output recorded yet.</p>}
    {args && <details open={!changes && !result && !part.output}><summary>Inputs</summary><Code code={args} language="json" /></details>}</div>;
}

export function ApprovalCard({ ask, answer, busy }: { ask: Ask; answer: (decision: string | { answer: string }) => void; busy: boolean }) {
  const [feedback, setFeedback] = useState('');
  const detail = ask.kind === 'plan' ? 'Review plan' : ask.kind === 'question' ? 'Input requested' : ask.kind === 'directory' ? 'Directory access' : 'Permission requested';
  return <section className="approval frosted" aria-label={detail}><div className="approval-title"><CircleHelp size={17} />{detail}</div>
    {ask.plan ? <RichText source={ask.plan} /> : <p>{ask.question ?? (ask.kind === 'directory' ? `Allow access to ${ask.path} on ${ask.machine}?` : `Allow ${ask.agent ? `${ask.agent} to use` : 'hey to use'} ${ask.name ?? 'this tool'}${ask.machine ? ` on ${ask.machine}` : ''}?`)}</p>}
    <div className="approval-buttons">
      {ask.kind === 'question' ? ask.choices?.map(choice => <button key={choice} disabled={busy} className="pill" onClick={() => answer({ answer: choice })}>{choice}</button>) : <><button className="pill primary" disabled={busy} onClick={() => answer('once')}>{ask.plan ? 'Approve plan' : 'Allow once'}</button>{ask.kind === 'tool' && <button className="pill" disabled={busy} onClick={() => answer('always')}>Allow for conversation</button>}<button className="pill" disabled={busy} onClick={() => answer('decline')}>Decline</button></>}
      <button className="pill" disabled={busy} onClick={() => answer('stop')}>Stop run</button>
    </div>
    {(ask.kind === 'question' || ask.kind === 'plan') && <form className="inline-form" onSubmit={event => { event.preventDefault(); if (feedback.trim()) answer({ answer: feedback.trim() }); }}>
      <input aria-label="Your response" placeholder={ask.plan ? 'Suggest a change to the plan…' : 'Write your own answer…'} value={feedback} onChange={event => setFeedback(event.target.value)} /><button className="icon-button" type="submit" disabled={busy || !feedback.trim()} aria-label="Send response"><ArrowUp /></button></form>}
  </section>;
}

export function Dialog({ title, children, close }: { title: string; children: ReactNode; close: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const element = ref.current;
    const previous = document.activeElement as HTMLElement | null;
    element?.showModal();
    // React's autofocus may run while the dialog is still closed.
    element?.querySelector<HTMLElement>('[data-dialog-autofocus], [data-vim-autofocus] .cm-content')?.focus();
    return () => { element?.close(); if (previous?.isConnected) previous.focus({ preventScroll: true }); };
  }, []);
  return <dialog ref={ref} className="dialog frosted" aria-label={title} onCancel={event => { event.preventDefault(); close(); }} onClick={event => {
    if (event.target !== event.currentTarget) return;
    const bounds = event.currentTarget.getBoundingClientRect();
    if (event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom) close();
  }}><header><h2>{title}</h2><IconButton label="Close" onClick={close}><X /></IconButton></header><div className="dialog-body">{children}</div></dialog>;
}

export function QueueIcon({ running, sending, hasDraft }: { running: boolean; sending: boolean; hasDraft: boolean }) {
  return sending ? <LoaderCircle className="spin" /> : running ? (hasDraft ? <Layers3 /> : <Square fill="currentColor" size={13} />) : <ArrowUp />;
}
export function BottomJump({ onClick }: { onClick: () => void }) { return <IconButton label="Jump to latest" className="glass jump" onClick={onClick}><ArrowDown /></IconButton>; }
export function AttachmentChip({ name, remove }: { name: string; remove: () => void }) { return <span className="attachment"><FileText size={13} />{name}<IconButton label={`Remove ${name}`} onClick={remove}><X size={12} /></IconButton></span>; }
export function SettingsButton({ open }: { open: () => void }) { return <IconButton label="Conversation options" className="glass" onClick={open}><Settings2 /></IconButton>; }
