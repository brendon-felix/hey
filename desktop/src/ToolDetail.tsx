import { useEffect, useRef, useState } from 'react';
import { ChevronRight, CircleAlert, LoaderCircle } from 'lucide-react';
import { changesOf, distinctLiveOutput, extraArgs, findTool, isShell, pretty, resultImages, toolArgs, toolLabel, toolOutcome, toolResult, withoutShellStatus } from './protocol';
import type { Part, ToolPart } from './protocol';
import { CopyButton } from './ResponseActions';
import { Diff } from './Diff';
import { Code, TranscriptImage } from './Views';
import './ToolDetail.css';

const PREVIEW_LINES = 16;

/** Long text starts as a preview: its end while it is written or for a command, else its beginning. */
function Excerpt({ text, language, preview, tail, diff = false }: { text: string; language?: string; preview: boolean; tail: boolean; diff?: boolean }) {
  const [full, setFull] = useState(false);
  const lines = text.split('\n');
  const long = preview && lines.length > PREVIEW_LINES + 4;
  const shown = !long || full ? text : (tail ? lines.slice(-PREVIEW_LINES) : lines.slice(0, PREVIEW_LINES)).join('\n');
  const toggle = long && <button type="button" className="tool-more" aria-expanded={full} onClick={() => setFull(!full)}>
    {full ? 'Show less' : `Show all ${lines.length} lines`}</button>;
  return <>{tail && toggle}{diff ? <Diff text={shown} language={language} /> : <Code code={shown} language={language} bare />}{!tail && toggle}</>;
}

function ToolCall({ part, running, bundled }: { part: ToolPart; running: boolean; bundled: boolean }) {
  const shell = isShell(part.name);
  const result = toolResult(part.result);
  const changes = changesOf(part);
  const images = resultImages(part.result);
  const target = toolLabel(part);
  const extras = extraArgs(part);
  const live = distinctLiveOutput(part, result);
  const output = shell ? withoutShellStatus(result) : result;
  const language = part.name === 'read' || changes ? target.match(/\.([a-z0-9]+)$/i)?.[1] : undefined;
  return <div className="tool-call-body">
    {shell && target && <pre className="tool-command"><span aria-hidden>$ </span>{target}</pre>}
    {!!extras.length && <dl className="tool-args">{extras.map(([name, value]) => <div key={name}><dt>{name.replaceAll('_', ' ')}</dt><dd>{pretty(value)}</dd></div>)}</dl>}
    {changes && <Excerpt text={changes} language={language} diff preview={bundled || running} tail={running} />}
    {live && !output && <Excerpt text={live} preview tail />}
    {output && <Excerpt text={output} language={part.name === 'read' ? language : undefined} preview={bundled} tail={shell} />}
    {live && output && <details className="tool-extra"><summary>Live output</summary><Code code={live} bare /></details>}
    {images.map((src, i) => <TranscriptImage key={i} src={src} alt="Tool output image" />)}
    {!output && !live && !images.length && !(running && changes) && <p className="tool-empty muted">{running ? part.draft ? 'Writing the call…' : 'Waiting for output…' : part.result == null ? 'No result recorded.' : 'No output.'}</p>}
    {changes && !part.draft && <details className="tool-extra"><summary>Full input</summary><Code code={pretty(toolArgs(part))} language="json" bare /></details>}
  </div>;
}

/** The calls picked in the transcript, kept current while their run goes on. */
export function ToolDetail({ tools, focus, saved, live }: { tools: ToolPart[]; focus: number; saved: Part[]; live: Part[] }) {
  const latest = useRef(tools);
  const list = useRef<HTMLDivElement>(null);
  const [closed, setClosed] = useState<ReadonlySet<number>>(new Set());
  const calls = latest.current.map(tool => {
    const active = findTool(live, tool);
    return active ? { part: active.part, running: active.live && active.part.result == null } : { part: findTool(saved, tool)?.part ?? tool, running: false };
  });
  // A call gains its id once written; the saved conversation is matched by that id.
  useEffect(() => { latest.current = calls.map(call => call.part); });
  const bundled = calls.length > 1;
  useEffect(() => {
    if (!focus) return;
    // The dialog opens after its content mounts.
    const frame = requestAnimationFrame(() => list.current?.children[focus]?.scrollIntoView({ block: 'start' }));
    return () => cancelAnimationFrame(frame);
  }, [focus]);
  const allClosed = closed.size === calls.length;
  return <div className="tool-detail">
    {bundled && <div className="tool-bundle-bar"><span className="muted">{calls.length} calls</span>
      <button type="button" className="tool-more" onClick={() => setClosed(allClosed ? new Set() : new Set(calls.keys()))}>{allClosed ? 'Expand all' : 'Collapse all'}</button></div>}
    <div ref={list}>{calls.map(({ part, running }, i) => {
      const outcome = toolOutcome(part);
      const shell = isShell(part.name);
      const label = toolLabel(part);
      const open = !closed.has(i);
      const copied = toolResult(part.result) || part.output || '';
      return <section className="tool-call" key={i} aria-label={`${part.name.replaceAll('_', ' ')} ${label}`.trim()}>
        <div className="tool-call-header">
          <button type="button" className="tool-call-toggle" aria-expanded={open} disabled={!bundled} onClick={() => setClosed(old => { const next = new Set(old); if (!next.delete(i)) next.add(i); return next; })}>
            {bundled && <ChevronRight aria-hidden />}{bundled && <strong>{part.name.replaceAll('_', ' ')}</strong>}
            {(!shell || !open) && <span className="tool-call-target" title={label}>{label}</span>}
          </button>
          {part.machine && <small className="muted">{part.machine}</small>}
          <span className={`tool-call-status${outcome?.failed ? ' action-error' : ''}`} role="status">
            {running ? <><LoaderCircle className="spin" aria-hidden />{part.draft ? 'Preparing' : 'Running'}</> : <>{outcome?.failed && <CircleAlert aria-hidden />}{outcome?.label ?? 'No result'}</>}
          </span>
          {copied && <CopyButton value={copied} label="Copy output" />}
        </div>
        {open && <ToolCall part={part} running={running} bundled={bundled} />}
      </section>;
    })}</div>
  </div>;
}
