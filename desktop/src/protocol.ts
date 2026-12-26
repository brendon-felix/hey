import { Channel, invoke } from '@tauri-apps/api/core';

export const defaultUrl = 'https://hey.felixb.dev';
export const threadPath = (id: string, suffix = '') => `/v1/threads/${encodeURIComponent(id)}${suffix}`;
export const messageOf = (error: unknown) => error instanceof Error ? error.message : String(error);
export const delay = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
export const api = <T>(method: string, path: string, body?: unknown, discard = false) =>
  invoke<T>('api_request', { method, path, body: body ?? null, discard });

export function stream<T>(path: string, handle: (event: T) => void, firstOnly = false) {
  const id = crypto.randomUUID();
  const onEvent = new Channel<T>(value => { if (!cancelled) handle(value); });
  let cancelled = false;
  const done = invoke<void>('api_stream', { path, id, firstOnly, onEvent });
  return { done, cancel() { cancelled = true; void invoke('cancel_stream', { id }).catch(() => {}); } };
}

export async function first<T>(path: string): Promise<T> {
  let value: T | undefined;
  await stream<T>(path, line => { value = line; }, true).done;
  if (value === undefined) throw new Error('The server didn’t return a snapshot.');
  return value;
}

export interface Connection { url: string; defaults: { model: string; thinking: string | null } }
export interface Thread { id: string; title: string; status: string; archived?: boolean; pinned?: boolean; project?: string; origin?: string }
export type Activity = Record<string, { run?: string; status: string; archived?: boolean; goal?: string; attended?: boolean }>;
export interface Model { reference: string; name?: string; thinking: boolean; context_window?: number }
export interface Attachment { kind: 'file' | 'image' | 'pdf'; path: string; text?: string; media_type?: string; data?: string }
export interface Draft { text: string; files: Attachment[] }
export const emptyDraft: Draft = { text: '', files: [] };
export interface Outbox { paused: boolean; items: { id: string; kind: string; prompt: string; state: string }[]; delivered?: string[] }
export interface Project { name?: string; paths?: unknown; [key: string]: unknown }
export interface Request { prompt: string; attachments: Attachment[]; model: string; thinking: string | null; system_prompt: string | null; task: 'answer' | 'compact'; surface: 'json' }
export interface Snapshot { messages: SavedMessage[]; plan?: boolean; goal?: string | null; running?: { prompt: string; queued?: string } | null; history_start?: number; last_message_at?: number }
export interface SavedMessage { role: string; content: Block[] }
export interface Block { type: string; text?: string; id?: unknown; call?: unknown; call_id?: unknown; content?: unknown; function?: { name: string; arguments: unknown }; data?: unknown; media_type?: string; native?: { item?: { hey_outbox_id?: unknown } } }
export interface Ask { kind: string; question?: string; choices?: string[]; plan?: string; name?: string; agent?: string; machine?: string; path?: string }
interface Duration { secs: number; nanos: number }
export interface Event {
  event: string; at?: number; run?: string; id?: number; ask?: Ask; action?: Record<string, unknown>;
  text?: string; name?: string; args?: string; json?: string; machine?: string; call?: unknown; result?: Block;
  prompt?: string; queued?: string; on?: boolean; summary?: string; agent?: string; label?: string; step?: Event;
  ending?: { outcome: string; error?: string }; error?: string | null; duration?: Duration; saved?: number; tokens?: number;
}

export function newThreadId(now = new Date(), random = crypto.randomUUID()) {
  const pad = (n: number, width = 2) => String(n).padStart(width, '0');
  return `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}${pad(now.getMilliseconds(), 3)}_${random.replaceAll('-', '').slice(0, 16)}`;
}

export function mergeAttachments(current: Attachment[], added: Attachment[]): Attachment[] {
  const attachments = [...current, ...added];
  if (new TextEncoder().encode(JSON.stringify(attachments)).length > 1_500_000) throw new Error('These attachments are too large to send together.');
  return attachments;
}

export const canSteer = (attachments: Attachment[]) => attachments.every(file => file.kind === 'file');

export async function readFiles(files: FileList | File[]): Promise<Attachment[]> {
  const attachments: Attachment[] = [];
  const mime: Record<string, string> = { 'image/png': 'png', 'image/jpeg': 'jpeg', 'image/gif': 'gif', 'image/webp': 'webp' };
  for (const file of Array.from(files)) {
    if (file.size > 512 * 1024) throw new Error(`${file.name}: choose a file smaller than 512 KB.`);
    const path = file.name.replace(/[\u0000-\u001f\u007f]/g, '').slice(0, 120) || 'Attachment';
    const bytes = new Uint8Array(await file.arrayBuffer());
    const media_type = mime[file.type];
    const pdf = file.type === 'application/pdf' || /\.pdf$/i.test(file.name);
    if (pdf || media_type) {
      let binary = '';
      for (let i = 0; i < bytes.length; i += 8192) binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
      if (pdf) {
        if (!binary.slice(0, 1024).includes('%PDF-')) throw new Error(`${path}: this file does not have a PDF header.`);
        attachments.push({ kind: 'pdf', path, data: btoa(binary) });
      } else {
        attachments.push({ kind: 'image', path, media_type, data: btoa(binary) });
      }
    } else {
      let text: string;
      try { text = new TextDecoder('utf-8', { fatal: true }).decode(bytes); } catch { throw new Error(`${path}: choose a UTF-8 text file, PDF, or image.`); }
      if (/[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f]/.test(text)) throw new Error(`${path}: this looks like a binary file.`);
      attachments.push({ kind: 'file', path, text });
    }
  }
  return mergeAttachments([], attachments);
}

export type Part =
  | { kind: 'text' | 'notice' | 'steer' | 'summary'; text: string; closed?: boolean; queued?: string }
  | { kind: 'thought'; closed?: boolean; duration?: Duration }
  | { kind: 'agent'; id: string; label: string; done?: boolean; error?: string; parts?: Part[] }
  | { kind: 'image'; src: string; alt: string }
  | { kind: 'tool'; name: string; id?: string; args: unknown; result?: unknown; output?: string; machine?: string; /** Names a live call before it has an id. */ key?: string; /** The model is still writing its arguments. */ draft?: boolean };
export type ToolPart = Extract<Part, { kind: 'tool' }>;
export type Row = { key: string; index: number; role: 'user' | 'assistant' | 'summary'; text?: string; parts?: Part[]; images?: string[] };
export interface Run { id?: string; cursor: number; prompt: string; parts: Part[]; approvals: Record<number, Ask>; status: string; end?: Event['ending']; tokens?: number }

const stringify = (key: unknown) => typeof key === 'string' ? key : key == null ? undefined : JSON.stringify(key);
function parse(text?: string): unknown { try { return text && JSON.parse(text); } catch { return text; } }
function addResult(parts: Part[], result: Block): Part[] {
  const key = stringify(result.call ?? result.call_id ?? result.id);
  let index = parts.findLastIndex(p => p.kind === 'tool' && key != null && p.id === key);
  if (index < 0) index = parts.findLastIndex(p => p.kind === 'tool' && p.result === undefined && !p.draft);
  if (index < 0) return [...parts, { kind: 'tool', name: 'Tool result', args: null, result }];
  return parts.map((p, i) => p.kind === 'tool' && i === index ? { ...p, result } : p);
}

function closeLastPart(parts: Part[]): Part[] {
  const last = parts.at(-1);
  return (last?.kind === 'text' || last?.kind === 'thought') && !last.closed
    ? [...parts.slice(0, -1), { ...last, closed: true }]
    : parts;
}

export function applyEvent(run: Run, e: Event): Run {
  if (e.at != null && e.at <= run.cursor && e.event !== 'began') return run;
  return reduceEvent({ ...run, cursor: Math.max(run.cursor, e.at ?? 0) }, e);
}

function reduceEvent(run: Run, e: Event): Run {
  const next = { ...run };
  const push = (part: Part) => { next.parts = [...closeLastPart(run.parts), part]; };
  const replaceLast = (part: Part) => { next.parts = [...run.parts.slice(0, -1), part]; };
  const last = run.parts.at(-1);
  switch (e.event) {
    case 'began': next.id = e.run; break;
    case 'text': {
      const text = e.text ?? '';
      next.status = 'Responding';
      if (last?.kind === 'text' && !last.closed) replaceLast({ ...last, text: last.text + text });
      else push({ kind: 'text', text });
      break;
    }
    case 'reasoning':
      // Record that the model is thinking, not the contents of its reasoning.
      next.status = 'Thinking';
      if (last?.kind !== 'thought' || last.closed) push({ kind: 'thought' });
      break;
    case 'part_end': if (last?.kind === 'text') next.parts = closeLastPart(run.parts); break;
    case 'thought': {
      const open = last?.kind === 'thought' && !last.closed;
      const part: Part = { kind: 'thought', closed: true, ...(e.duration && { duration: e.duration }) };
      if (open) replaceLast(part);
      else push(part);
      break;
    }
    case 'tool_call_start':
      next.status = `Preparing ${e.name ?? 'an action'}`;
      push({ kind: 'tool', name: e.name ?? 'Tool', args: '', draft: true, key: `${run.id}:${run.parts.length}` });
      break;
    case 'tool_call_arguments': {
      const index = run.parts.findLastIndex(p => p.kind === 'tool' && p.draft);
      next.parts = run.parts.map((p, i) => p.kind === 'tool' && index === i ? { ...p, args: `${p.args}${e.json ?? ''}` } : p);
      break;
    }
    case 'tool_call': {
      next.status = `Running ${e.name ?? 'an action'}`;
      const written = run.parts.findIndex(p => p.kind === 'tool' && p.draft && p.name === e.name);
      const part: Part = { kind: 'tool', name: e.name ?? 'Tool', id: stringify(e.call), args: parse(e.args), machine: e.machine, key: `${run.id}:${written < 0 ? run.parts.length : written}` };
      if (written < 0) push(part);
      else next.parts = run.parts.map((p, i) => i === written ? part : p);
      break;
    }
    case 'output': {
      const waiting = (p: Part) => p.kind === 'tool' && p.result === undefined && !p.draft;
      const shell = run.parts.findLastIndex(p => waiting(p) && p.kind === 'tool' && isShell(p.name));
      const index = shell < 0 ? run.parts.findLastIndex(waiting) : shell;
      next.parts = run.parts.map((p, i) => p.kind === 'tool' && index === i ? { ...p, output: ((p.output ?? '') + (e.text ?? '')).slice(-200_000) } : p);
      break;
    }
    case 'tool_result': if (e.result) next.parts = addResult(run.parts, e.result); next.status = 'Waiting for model'; break;
    case 'notice': case 'steered': case 'compacted': case 'attached':
      push({ kind: { notice: 'notice', steered: 'steer', compacted: 'summary', attached: 'notice' }[e.event] as 'notice' | 'steer' | 'summary', text: e.text ?? e.prompt ?? e.summary ?? `Attached ${e.name}`, ...(e.queued && { queued: e.queued }) }); break;
    case 'agent_started': push({ kind: 'agent', id: e.agent ?? '', label: e.label ?? 'Subagent' }); break;
    case 'agent': case 'agent_ended': {
      const index = run.parts.findLastIndex(p => p.kind === 'agent' && p.id === e.agent);
      const agent = run.parts[index];
      if (agent?.kind !== 'agent') break;
      let updated: typeof agent;
      if (e.event === 'agent_ended') {
        updated = { ...agent, done: true, ...(e.error != null && { error: e.error }) };
        if (agent.parts) updated.parts = closeLastPart(agent.parts);
      } else {
        if (!e.step) break;
        // A step has no watch cursor of its own. Its transcript and control events belong only to this card.
        const parts = agent.parts ?? [];
        const child = reduceEvent({ id: agent.id, cursor: -1, prompt: '', parts, approvals: {}, status: '' }, e.step);
        if (child.parts === parts) break;
        updated = { ...agent, parts: child.parts };
      }
      next.parts = [...run.parts];
      next.parts[index] = updated;
      break;
    }
    case 'approval': if (e.id != null && e.ask) next.approvals = { ...run.approvals, [e.id]: e.ask }; break;
    case 'decided': if (e.id != null) { next.approvals = { ...run.approvals }; delete next.approvals[e.id]; } break;
    case 'context': next.tokens = e.tokens; break;
    case 'end':
      next.end = e.ending ?? { outcome: 'answered' }; next.approvals = {};
      next.parts = closeLastPart(run.parts);
      break;
  }
  return next;
}

const summaryPrefix = 'The conversation before this point was compacted into this summary:\n\n<summary>\n';
function hidden(text: string) {
  return text.startsWith('<context>\nThe following items were attached by the user.') && text.endsWith('\n</context>')
    || text.startsWith('<plan_mode>\nThis conversation is in plan mode:') && text.endsWith('\n</plan_mode>')
    || text === 'The hey host restarted while you were answering, which stopped your reply. Carry on from where you left off, unless it was already done.';
}

const steerPrefix = '<user_message>\nThe user sent this while you were working. Take it into account as you go on:\n\n';
const steerSuffix = '\n</user_message>';
// The host hands steering to the model inside a tool result; it is still the user's message.
function splitSteers(result: Block): { result: Block; steers: Part[] } {
  if (!Array.isArray(result.content)) return { result, steers: [] };
  const steers: Part[] = [];
  const content = (result.content as Block[]).filter(block => {
    const text = block?.text;
    if (typeof text !== 'string') return true;
    if (text.startsWith(steerPrefix) && text.endsWith(steerSuffix)) steers.push({ kind: 'steer', text: text.slice(steerPrefix.length, -steerSuffix.length) });
    else if (!steers.length || !hidden(text)) return true;
    return false;
  });
  return steers.length ? { result: { ...result, content }, steers } : { result, steers };
}

/** Outbox items the conversation shows: saved, running, or steered into the live reply. */
export function renderedItems(snapshot: Snapshot, run?: Run): Set<string> {
  const ids = new Set<string>();
  const add = (id: unknown) => { if (typeof id === 'string') ids.add(id); };
  const scan = (blocks: unknown) => {
    if (Array.isArray(blocks)) for (const block of blocks as Block[]) {
      add(block?.native?.item?.hey_outbox_id);
      if (block?.type === 'toolresult') scan(block.content);
    }
  };
  for (const message of snapshot.messages) if (message.role === 'user') scan(message.content);
  if (run) {
    add(snapshot.running?.queued);
    for (const part of run.parts) if (part.kind === 'steer') add(part.queued);
  }
  return ids;
}

/** Keep a delivered item until the conversation that holds it has been read. */
export function mergeOutbox(before: Outbox | undefined, next: Outbox): Outbox {
  const delivered = new Set(next.delivered);
  const listed = new Set(next.items.map(item => item.id));
  const unread = before?.items.filter(item => delivered.has(item.id) && !listed.has(item.id)).map(item => ({ ...item, state: 'claimed' })) ?? [];
  return unread.length ? { ...next, items: [...unread, ...next.items] } : next;
}

/** What still waits. `drawn` outlives `rendered` when a message leaves the loaded history. */
export function waitingOutbox(outbox: Outbox, rendered: ReadonlySet<string>, drawn: ReadonlySet<string>): Outbox {
  return { ...outbox, items: outbox.items.filter(item => !rendered.has(item.id) && (item.state === 'needs_review' || !drawn.has(item.id))) };
}

export function historyRows(messages: SavedMessage[], start = 0): Row[] {
  const rows: Row[] = [];
  let parts: Part[] = [];
  let replyStart = 0;
  const flush = (through: number) => {
    if (parts.length) rows.push({ key: `a:${start + replyStart}`, index: start + through, role: 'assistant', parts });
    parts = [];
  };
  messages.forEach((m, i) => {
    const blocks = Array.isArray(m.content) ? m.content : [];
    if (m.role === 'assistant') {
      if (!parts.length) replyStart = i;
      for (const b of blocks) {
        if (b.type === 'text' && b.text) parts.push({ kind: 'text', text: b.text, closed: true });
        if (b.type === 'image') { const src = imageUrl(b); if (src) parts.push({ kind: 'image', src, alt: 'Response image' }); }
        if (b.type === 'reasoning') parts.push({ kind: 'thought', closed: true });
        if (b.type === 'toolcall' && b.function) parts.push({ kind: 'tool', name: b.function.name, id: stringify(b.id), args: b.function.arguments });
      }
    }
    if (m.role === 'user') {
      for (const b of blocks) if (b.type === 'toolresult') { if (!parts.length) replyStart = i; const { result, steers } = splitSteers(b); parts = [...addResult(parts, result), ...steers]; }
      const text = blocks.flatMap(b => b.type === 'text' && b.text?.trim() && !hidden(b.text) ? [b.text] : []).join('\n\n');
      const images = blocks.filter(b => b.type === 'image').map(imageUrl).filter((value): value is string => !!value);
      if (text || images.length) {
        flush(i);
        if (text.startsWith(summaryPrefix) && text.endsWith('\n</summary>')) rows.push({ key: `s:${start + i}`, index: start + i, role: 'summary', text: text.slice(summaryPrefix.length, -11) });
        else rows.push({ key: `u:${start + i}`, index: start + i, role: 'user', text, images });
      }
    }
  });
  flush(messages.length);
  return rows;
}

function imageUrl(block: Block): string | undefined {
  const payload = block.data as { type?: string; value?: unknown; data?: unknown } | null;
  if (payload?.type === 'url' && typeof payload.value === 'string') return payload.value;
  const bytes = typeof block.data === 'string' ? block.data : payload?.value ?? payload?.data;
  if (typeof bytes !== 'string' || bytes.length > 12_000_000) return undefined;
  const source = bytes.replace(/\s/g, '');
  if (!/^[A-Za-z0-9+/]+={0,2}$/.test(source)) return undefined;
  const type = (block.media_type ?? 'png').toLowerCase().replace(/^image\//, '').replace(/^jpg$/, 'jpeg');
  if (!['png', 'jpeg', 'gif', 'webp', 'avif'].includes(type)) return undefined;
  return `data:image/${type};base64,${source}`;
}

export const replyText = (parts: Part[] = []) => parts.flatMap(part => part.kind === 'text' ? [part.text] : []).join('\n\n');
export function pretty(value: unknown): string {
  return typeof value === 'string' ? value : value == null ? '' : JSON.stringify(value, null, 2);
}

export function toolResult(result: unknown): string {
  const blocks = (result as Block | undefined)?.content;
  if (!Array.isArray(blocks)) return pretty(result);
  return blocks.filter(block => block?.type !== 'image').map(block => typeof block?.text === 'string' ? block.text : pretty(block)).join('\n');
}

const shellStatus = /(?:^|\n)\[(?:exit code (-?\d+)|(timed out|stopped)[^\r\n]*)\]\s*$/;

export const withoutShellStatus = (text: string) => text.replace(shellStatus, '');

export function distinctLiveOutput(part: ToolPart, result: string): string {
  const live = part.output?.trimEnd();
  const final = isShell(part.name) ? withoutShellStatus(result) : result;
  return live && live !== final.trimEnd() && live !== result.trimEnd() ? part.output ?? '' : '';
}

// A command can fail even when the host returned a normal tool result.
// Only the final status in its primary block counts, not arbitrary output.
export function toolOutcome(part: ToolPart): { label: string; failed: boolean } | undefined {
  if (part.result == null) return;
  const result = part.result as { is_error?: boolean; content?: { text?: string }[] };
  const primary = Array.isArray(result.content) ? result.content.find(block => typeof block?.text === 'string')?.text : undefined;
  const status = isShell(part.name) ? primary?.match(shellStatus) : undefined;
  if (result.is_error === true) return { label: 'Failed', failed: true };
  if (status?.[1] !== undefined) return { label: `Exit ${status[1]}`, failed: Number(status[1]) !== 0 };
  if (status) return { label: status[2] === 'timed out' ? 'Timed out' : 'Stopped', failed: true };
  return { label: 'Completed', failed: false };
}

export function resultImages(result: unknown): string[] {
  const blocks = (result as Block | undefined)?.content;
  return Array.isArray(blocks) ? blocks.flatMap(block => {
    const src = block?.type === 'image' ? imageUrl(block) : undefined;
    return src ? [src] : [];
  }) : [];
}

/** Reads JSON that is still being written, closing what is open. */
export function partialJson(text: string): unknown {
  const open: string[] = [];
  let quoted = false, safe = '';
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (quoted) {
      if (c === '\\') {
        const size = text[i + 1] === 'u' ? 6 : 2;
        if (i + size > text.length) { text = text.slice(0, i); break; }
        i += size - 1;
      } else if (c === '"') quoted = false;
    } else if (c === '"') quoted = true;
    else if (c === '{' || c === '[') open.push(c === '{' ? '}' : ']');
    else if (c === '}' || c === ']') open.pop();
    else if (c === ',') safe = text.slice(0, i) + [...open].reverse().join('');
  }
  const closed = text + (quoted ? '"' : '') + open.reverse().join('');
  // An unfinished key or number has no value yet: fall back to the last whole member.
  for (const candidate of [closed, safe]) try { return JSON.parse(candidate); } catch { /* Not whole yet. */ }
  return undefined;
}

export function toolArgs(part: ToolPart): unknown {
  if (typeof part.args !== 'string') return part.args;
  return part.draft ? partialJson(part.args) : parse(part.args);
}

/** Arguments neither the target nor the changes already show. */
export function extraArgs(part: ToolPart): [string, unknown][] {
  const args = toolArgs(part);
  if (args == null || args === '') return [];
  if (typeof args !== 'object' || Array.isArray(args)) return [['input', args]];
  const label = toolLabel(part);
  const changes = changesOf(part);
  return Object.entries(args).filter(([name, value]) => value != null && value !== label
    && !(label && part.name === 'move' && ['from', 'to'].includes(name))
    && !(changes && ['content', 'old_text', 'new_text', 'edits', 'files'].includes(name)));
}

/** The call as it is now among `parts`, and whether it can still be going on. */
export function findTool(parts: Part[], tool: ToolPart, live = true): { part: ToolPart; live: boolean } | undefined {
  for (const part of [...parts].reverse()) {
    if (part.kind === 'tool' && (part === tool || tool.id != null && part.id === tool.id || tool.key != null && part.key === tool.key)) return { part, live };
    const found = part.kind === 'agent' && part.parts && findTool(part.parts, tool, live && !part.done && !part.error);
    if (found) return found;
  }
}

export function toolLabel(part: ToolPart): string {
  const args = toolArgs(part) as { path?: string; command?: string; query?: string; pattern?: string; url?: string; from?: string; to?: string; files?: unknown } | null;
  if (part.name === 'edit_many' && Array.isArray(args?.files)) {
    return args.files.map(file => file?.path).filter(path => typeof path === 'string').join(', ');
  }
  return [args?.path, args?.command, args?.query, args?.pattern, args?.url, args?.from && args?.to && `${args.from} → ${args.to}`].find((item): item is string => typeof item === 'string') ?? '';
}

export const isFileChange = (name: string) => ['write', 'edit', 'edit_many', 'move', 'delete'].includes(name);
export const isShell = (name: string) => name === 'shell' || name === 'bash';

export function changesOf(part: ToolPart): string {
  const args = toolArgs(part) as { content?: unknown; old_text?: unknown; new_text?: unknown; edits?: unknown[] } | null | undefined;
  if (part.name === 'write' && typeof args?.content === 'string') {
    const lines = args.content.slice(0, 8000).replace(/\n$/, '').split('\n');
    return lines.slice(0, 60).map(line => `+ ${line}`).concat(lines.length > 60 || args.content.length > 8000 ? ['…'] : []).join('\n');
  }
  if (part.name === 'edit_many') {
    const files = (args as { files?: unknown } | null | undefined)?.files;
    return (Array.isArray(files) ? files : []).flatMap(file => {
      const changes = changesOf({ ...part, name: 'edit', args: file, draft: false });
      return changes && typeof file?.path === 'string' ? [`${file.path}\n\n${changes}`] : [];
    }).join('\n\n');
  }
  if (part.name !== 'edit' || !args) return '';
  const edits = Array.isArray(args.edits) ? args.edits : [args];
  const preview = edits.slice(0, 6).flatMap(edit => {
    if (!edit || typeof edit !== 'object' || !('old_text' in edit) || !('new_text' in edit)) return [];
    if (typeof edit.old_text !== 'string' || typeof edit.new_text !== 'string' || edit.old_text === edit.new_text) return [];
    const before = edit.old_text.split('\n'), after = edit.new_text.split('\n');
    let prefix = 0, suffix = 0;
    while (prefix < Math.min(before.length, after.length) && before[prefix] === after[prefix]) prefix++;
    while (suffix < Math.min(before.length, after.length) - prefix && before.at(-suffix - 1) === after.at(-suffix - 1)) suffix++;
    const format = (lines: string[], marker: string) => lines.slice(prefix, Math.min(lines.length - suffix, prefix + 20)).map(line => `${marker} ${line.slice(0, 400)}`);
    return [[...format(before, '-'), ...format(after, '+'), ...(Math.max(before.length, after.length) - prefix - suffix > 20 ? ['…'] : [])].join('\n')];
  });
  if (edits.length > 6) preview.push('…');
  return preview.join('\n\n');
}

export function queueId() { return crypto.randomUUID(); }
