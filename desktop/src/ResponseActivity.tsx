import type { ReactNode } from 'react';
import { Brain, ChevronRight, CircleAlert, Code2, FileText, Layers3, LoaderCircle, Pencil, Search, Terminal } from 'lucide-react';
import { isFileChange, isShell, toolLabel, toolOutcome } from './protocol';
import type { Part, ToolPart } from './protocol';

type AgentPart = Extract<Part, { kind: 'agent' }>;
type ThoughtPart = Extract<Part, { kind: 'thought' }>;
export type ActivityPart = ToolPart | AgentPart | ThoughtPart;
export type Inspect = (tools: ToolPart[], focus: number) => void;
type RenderAgent = (parts: Part[], live: boolean) => ReactNode;

export const isActivity = (part: Part): part is ActivityPart => part.kind === 'tool' || part.kind === 'thought' || part.kind === 'agent';

const toolCategory = (part: ToolPart) => {
  if (isShell(part.name)) return 'command';
  if (isFileChange(part.name)) return 'file change';
  if (['read', 'list'].includes(part.name)) return 'file read';
  if (['search', 'web_search', 'tool_search'].includes(part.name)) return 'search';
  return 'action';
};
const toolIcons = { command: Terminal, 'file change': Pencil, 'file read': FileText, search: Search, action: Code2 };
const counted = (n: number, label: string) => n ? `${n} ${label}${n === 1 ? '' : 's'}` : '';

export const toolsTitle = (tools: ToolPart[]) => tools.length === 1 ? tools[0].name.replaceAll('_', ' ') : counted(tools.length, toolCategory(tools[0]));

function elapsedLabel(duration: ThoughtPart['duration']): string | undefined {
  if (!duration) return;
  const { secs, nanos } = duration;
  if (!Number.isSafeInteger(secs) || secs < 0 || !Number.isInteger(nanos) || nanos < 0 || nanos >= 1e9) return;
  if (secs === 0) return '<1s';
  const minutes = Math.floor(secs / 60);
  const seconds = secs % 60;
  return minutes ? `${minutes}m${seconds ? ` ${seconds}s` : ''}` : `${seconds}s`;
}

// Deliberately use only lifecycle metadata. A thought's text is not public response content.
function thoughtStatus({ closed, duration }: Pick<ThoughtPart, 'closed' | 'duration'>, live: boolean) {
  const elapsed = elapsedLabel(duration);
  if (elapsed) return `Thought for ${elapsed}`;
  return live && !closed ? 'Thinking…' : closed ? 'Thinking complete' : 'Thinking ended';
}

function activityStatus(parts: ActivityPart[], live: boolean) {
  let failed = 0;
  let active = 0;
  let thinking = false;
  for (const part of parts) {
    if (part.kind === 'thought') { thinking ||= live && !part.closed; continue; }
    if (part.kind === 'tool') {
      const outcome = toolOutcome(part);
      if (outcome?.failed) failed++;
      if (live && !outcome) active++;
    } else if (part.error) failed++;
    else if (live && !part.done) active++;
  }
  return { failed, active, thinking };
}

export function liveActivityLabel(parts: Part[]): string {
  const { active, failed, thinking } = activityStatus(parts.filter(isActivity), true);
  return [thinking && 'Thinking', active && `${counted(active, 'action')} in progress`, failed && `${counted(failed, 'action')} failed`].filter(Boolean).join('. ');
}

function Status({ parts, live }: { parts: ActivityPart[]; live: boolean }) {
  const { failed, active, thinking } = activityStatus(parts, live);
  if (!failed && !active && !thinking) return null;
  return <span className="activity-status">
    {thinking && <span className="activity-running">Thinking…</span>}
    {!!active && <span className="activity-running">{active} in progress</span>}
    {!!failed && <span className="activity-failure"><CircleAlert aria-hidden />{failed} failed</span>}
  </span>;
}

function ToolRow({ part, inspect, live }: { part: ToolPart; inspect: () => void; live: boolean }) {
  const category = toolCategory(part);
  const Icon = toolIcons[category];
  const detail = toolLabel(part);
  const outcome = toolOutcome(part);
  const status = outcome?.label ?? (live ? part.draft ? 'Preparing' : 'Running' : 'No result');
  return <button type="button" className="action-row" data-tool-category={category} aria-haspopup="dialog" onClick={event => {
    // WebKit does not always focus a button when clicked.
    event.currentTarget.focus({ preventScroll: true });
    inspect();
  }}>
    <Icon className="action-icon" aria-hidden /><strong>{part.name.replaceAll('_', ' ')}</strong>
    <span className="action-target" title={detail}>{detail}</span>
    {part.machine && <small className="action-machine" title={part.machine}>{part.machine}</small>}
    <span className={outcome?.failed ? 'action-failure' : 'action-status'} title={status}>{outcome?.failed && <CircleAlert aria-hidden />}{live && !outcome && <LoaderCircle className="spin" aria-hidden />}{status}</span>
    <ChevronRight className="action-disclosure" aria-hidden />
  </button>;
}

type ActivityItem = { start: number; tools: ToolPart[] } | { start: number; part: AgentPart | ThoughtPart };
function ActivityList({ parts, inspect, live, renderAgent }: { parts: ActivityPart[]; inspect: Inspect; live: boolean; renderAgent: RenderAgent }) {
  // Group only adjacent tools of the same kind; preserve transcript order.
  const items: ActivityItem[] = [];
  parts.forEach((part, start) => {
    const last = items.at(-1);
    if (part.kind !== 'tool') items.push({ start, part });
    else if (last && 'tools' in last && toolCategory(last.tools[0]) === toolCategory(part)) last.tools.push(part);
    else items.push({ start, tools: [part] });
  });
  return <div className="action-list">{items.map(item => {
    if ('tools' in item) {
      const [first] = item.tools;
      if (item.tools.length === 1) return <ToolRow key={item.start} part={first} inspect={() => inspect(item.tools, 0)} live={live} />;
      const category = toolCategory(first);
      const Icon = toolIcons[category];
      return <details className="activity-branch response-activity" data-tool-category={category} key={item.start}>
        <summary><ChevronRight aria-hidden /><Icon className="action-icon" aria-hidden /><strong>{counted(item.tools.length, category)}</strong><Status parts={item.tools} live={live} /></summary>
        <div className="action-list">{item.tools.map((tool, i) => <ToolRow key={i} part={tool} inspect={() => inspect(item.tools, i)} live={live} />)}</div>
      </details>;
    }
    const { part } = item;
    if (part.kind === 'thought') return <Thinking key={item.start} closed={part.closed} duration={part.duration} live={live} />;
    const working = live && !part.done && !part.error;
    const status = part.error ? 'Failed' : part.done ? 'Finished' : live ? 'In progress' : 'Incomplete';
    // The raw subagent snapshot can include private reasoning. Show the safe
    // inline transcript instead of forwarding an agent to the raw data inspector.
    return <details className="activity-branch response-activity" key={item.start}>
      <summary><ChevronRight aria-hidden /><Layers3 aria-hidden /><strong>{part.label}</strong><span className={part.error ? 'action-error' : ''}>{status}</span></summary>
      <div className="action-list agent-activity">
        {part.error && <p className="action-error">{part.error}</p>}
        {!!part.parts?.length && renderAgent(part.parts, working)}
        {!part.parts?.length && !part.error && <p className="agent-activity-empty">{working ? 'No activity yet.' : 'No activity recorded.'}</p>}
      </div>
    </details>;
  })}</div>;
}

function Thinking({ closed, duration, live }: Pick<ThoughtPart, 'closed' | 'duration'> & { live: boolean }) {
  return <div className="response-thinking"><Brain aria-hidden />{thoughtStatus({ closed, duration }, live)}</div>;
}

export function ResponseActivity({ parts, inspect, live, renderAgent }: { parts: ActivityPart[]; inspect: Inspect; live: boolean; renderAgent: RenderAgent }) {
  if (parts.every(part => part.kind === 'thought')) return <div className="response-thinking-group">{parts.map((part, i) =>
    <Thinking key={i} closed={part.closed} duration={part.duration} live={live} />)}</div>;
  const totals = { command: 0, 'file change': 0, 'file read': 0, search: 0, action: 0, subagent: 0 };
  for (const part of parts) {
    if (part.kind === 'tool') totals[toolCategory(part)]++;
    else if (part.kind === 'agent') totals.subagent++;
  }
  const label = Object.entries(totals).map(([name, count]) => counted(count, name)).filter(Boolean).join(' · ');
  return <details className="activity-group response-activity">
    <summary><ChevronRight aria-hidden /><Layers3 aria-hidden /><strong>Activity</strong><span className="activity-categories">{label}</span><Status parts={parts} live={live} /></summary>
    <ActivityList parts={parts} inspect={inspect} live={live} renderAgent={renderAgent} />
  </details>;
}
