import { api, messageOf, threadPath } from './protocol';

export type TaskStatus = 'pending' | 'in_progress' | 'done';
export interface Task { text: string; status: TaskStatus }
export type TasksResult = { kind: 'ready'; tasks: Task[] } | { kind: 'unavailable' } | { kind: 'error' };
export type TasksState = TasksResult | { kind: 'idle' } | { kind: 'loading' };

export async function readTasks(id: string, request: (method: string, path: string) => Promise<unknown> = api): Promise<TasksResult> {
  // URL parsers normalize dot segments even when percent-encoded.
  if (!id || id === '.' || id === '..') return { kind: 'unavailable' };
  try {
    const payload = await request('GET', threadPath(id, '/tasks'));
    if (!payload || typeof payload !== 'object' || !('tasks' in payload) || !Array.isArray(payload.tasks)) return { kind: 'error' };
    const tasks: Task[] = [];
    for (const task of payload.tasks) {
      if (!task || typeof task !== 'object' || typeof task.text !== 'string'
        || (task.status !== 'pending' && task.status !== 'in_progress' && task.status !== 'done')) return { kind: 'error' };
      tasks.push({ text: task.text, status: task.status });
    }
    return { kind: 'ready', tasks };
  } catch (error) {
    return { kind: /^404\b/.test(messageOf(error)) ? 'unavailable' : 'error' };
  }
}

function sameTasks(previous: TasksResult | undefined, next: TasksResult): boolean {
  return previous?.kind === next.kind && (previous.kind !== 'ready' || (next.kind === 'ready'
    && previous.tasks.length === next.tasks.length
    && previous.tasks.every((task, i) => task.text === next.tasks[i].text && task.status === next.tasks[i].status)));
}

type Schedule = (run: () => void, ms: number) => () => void;
const later: Schedule = (run, ms) => {
  const timer = setTimeout(run, ms);
  return () => clearTimeout(timer);
};

// Only one read is in flight per subscription. Closing or changing scope
// discards both late responses and the previously scheduled refresh.
export function watchTasks(id: string, publish: (result: TasksResult) => void, read = readTasks, schedule = later): () => void {
  let stopped = false;
  let cancel: (() => void) | undefined;
  let previous: TasksResult | undefined;
  async function poll() {
    if (stopped) return;
    const next = await read(id);
    if (stopped) return;
    if (!sameTasks(previous, next)) publish(next);
    previous = next;
    if (!stopped) cancel = schedule(() => void poll(), next.kind === 'ready' ? 2200 : 8000);
  }
  void poll();
  return () => { stopped = true; cancel?.(); };
}

export function scopedTasks<T extends object>(scope: T | null, loaded?: { scope: T; result: TasksResult }): TasksState {
  if (!scope) return { kind: 'idle' };
  return loaded?.scope === scope ? loaded.result : { kind: 'loading' };
}

export function taskProgress(tasks: Task[]) {
  return tasks.reduce((count, task) => {
    count[task.status]++;
    return count;
  }, { pending: 0, in_progress: 0, done: 0 });
}
