import { useCallback, useEffect, useId, useMemo, useState } from 'react';
import { CheckCircle2, Circle, CircleDot, RefreshCw } from 'lucide-react';
import { scopedTasks, taskProgress, watchTasks } from './TasksData';
import type { TasksResult, TasksState, TaskStatus } from './TasksData';
import type { Connection } from './protocol';
import './Tasks.css';

export type { Task, TasksState, TaskStatus } from './TasksData';

export function useTasks({ connection, threadId, open, online }: {
  connection: Connection | null;
  threadId: string | null;
  open: boolean;
  online?: boolean;
}) {
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt(n => n + 1), []);
  // Use the handshake object, not just its URL: a server can have more than
  // one account. Changing scope hides the old data on the render itself,
  // before the effect has cancelled the old subscription.
  const scope = useMemo(() => open && connection && threadId ? { connection, threadId } : null,
    [open, connection, threadId, online, attempt]);
  const [loaded, setLoaded] = useState<{ scope: NonNullable<typeof scope>; result: TasksResult }>();
  useEffect(() => {
    setLoaded(undefined);
    if (!scope) return;
    return watchTasks(scope.threadId, result => setLoaded({ scope, result }));
  }, [scope]);
  return { state: scopedTasks(scope, loaded), retry };
}

const status: Record<TaskStatus, { label: string; Icon: typeof Circle }> = {
  pending: { label: 'Pending', Icon: Circle },
  in_progress: { label: 'In progress', Icon: CircleDot },
  done: { label: 'Done', Icon: CheckCircle2 },
};

export function TasksPanel({ state, onRetry, id = 'hey-tasks' }: { state: TasksState; onRetry: () => void; id?: string }) {
  const heading = useId();
  const tasks = state.kind === 'ready' ? state.tasks : [];
  const progress = taskProgress(tasks);
  const feedback = state.kind === 'idle' ? 'Open a conversation to see its tasks.'
    : state.kind === 'loading' ? 'Loading tasks…'
    : state.kind === 'unavailable' ? 'Tasks aren’t available for this conversation or server.'
    : state.kind === 'error' ? 'Couldn’t load tasks.'
    : !tasks.length ? 'No tasks yet.'
    : `${progress.done} of ${tasks.length} done${progress.in_progress ? ` · ${progress.in_progress} in progress` : ''}`;
  const refreshing = state.kind === 'loading';
  const refreshLabel = state.kind === 'error' || state.kind === 'unavailable' ? 'Retry loading tasks' : 'Refresh tasks';

  return <section id={id} className="tasks-panel" aria-labelledby={heading} tabIndex={0}>
    <header className="tasks-header">
      <h2 id={heading}>Tasks</h2>
      {state.kind !== 'idle' && <button className="icon-button tasks-refresh" type="button" title={refreshLabel} aria-label={refreshLabel}
        aria-disabled={refreshing} onClick={() => { if (!refreshing) onRetry(); }}><RefreshCw size={15} aria-hidden="true" /></button>}
    </header>
    <p className="tasks-feedback" role="status">{feedback}</p>
    {state.kind === 'ready' && !tasks.length && <p className="tasks-hint">When the assistant makes a task list for this conversation, it will appear here.</p>}
    {tasks.length > 0 && <>
      <progress className="tasks-progress" max={tasks.length} value={progress.done} aria-label="Tasks completed" />
      <ol className="tasks-list" role="list" aria-label="Conversation tasks">
        {tasks.map((task, index) => {
          const { Icon, label } = status[task.status];
          return <li className="tasks-item" key={index} data-status={task.status}>
            <Icon size={16} aria-hidden="true" />
            <div className="tasks-item-body"><span>{task.text.trim() ? task.text : 'Untitled task'}</span><small>{label}</small></div>
          </li>;
        })}
      </ol>
    </>}
  </section>;
}
