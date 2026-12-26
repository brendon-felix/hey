import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { activityNotification } from './notifications';
import { usePresence } from './usePresence';
import { api, applyEvent, delay, first, mergeOutbox, messageOf, renderedItems, stream, threadPath, waitingOutbox } from './protocol';
import type { Activity, Connection, Event, Model, Outbox, Project, Run, Snapshot, Thread } from './protocol';

const latestHistory = '?history_limit=100';
const olderPageSize = 40;

export type ActivityLink = 'connecting' | 'live' | 'reconnecting' | 'unavailable';
type ConversationRead = 'updated' | 'failed' | 'interrupted';
type ManualRead = { connection: Connection; id: string; started?: boolean; settle: (result: ConversationRead) => void };
export type RefreshState = 'idle' | 'pending' | 'updated' | 'list-failed' | 'conversation-failed' | 'failed' | 'interrupted';

export function useWorkspace(connection: Connection | null, selected: string | null, desktopNotifications: boolean) {
  const [threads, setThreads] = useState<Thread[]>([]);
  const [activity, setActivity] = useState<Activity>({});
  const [models, setModels] = useState<Model[]>([]);
  const [projects, setProjects] = useState<Record<string, Project>>({});
  const [activityLink, setActivityLink] = useState<{ source: Connection; status: ActivityLink }>();
  const link: ActivityLink = activityLink && activityLink.source === connection ? activityLink.status : 'connecting';
  const [listLoaded, setListLoaded] = useState<Connection>();
  const [refreshState, setRefreshState] = useState<{ source: Connection; status: RefreshState }>();
  const manual = useRef<{ source: Connection; read?: ManualRead } | null>(null);
  const wakeActivity = useRef<() => void>(() => {});
  const [revision, refreshThread] = useState<{ read?: ManualRead }>({});
  const [view, setView] = useState<{ id: string; snapshot: Snapshot; run?: Run; notice?: string; drawn: ReadonlySet<string> }>();
  const [loading, setLoading] = useState(false);
  const [problem, setProblem] = useState('');
  const [queue, setQueue] = useState<{ id: string; value: Outbox }>();
  const queueRequest = useRef(0);
  const lastQueue = useRef(0);
  const deliveredItems = useRef<string[]>([]);
  const [queueSupported, setQueueSupported] = useState<boolean | undefined>();
  const follow = useRef<{ id: string; run: Run; snap: Snapshot } | null>(null);
  const current = useRef(selected);
  current.current = selected;
  const currentConnection = useRef(connection);
  currentConnection.current = connection;
  const notificationsEnabled = useRef(desktopNotifications);
  notificationsEnabled.current = desktopNotifications;
  const threadRequest = useRef(0);
  usePresence(connection, selected);
  const lastAppliedList = useRef(0);

  const adoptProjects = useCallback((source: Connection, value: Record<string, Project>) => {
    if (currentConnection.current === source) setProjects(value);
  }, []);

  const reload = useCallback(async () => {
    if (!connection) return;
    const request = ++threadRequest.current;
    const list = await api<Thread[]>('GET', '/v1/threads');
    if (request > lastAppliedList.current && currentConnection.current === connection) {
      lastAppliedList.current = request;
      setThreads(list);
      setListLoaded(connection);
    }
  }, [connection]);

  const reloadQueue = useCallback(async (id = current.current) => {
    if (!id || !connection) return;
    const request = ++queueRequest.current;
    try {
      const value = await api<Outbox>('GET', threadPath(id, '/outbox?claimed=true'));
      if (request > lastQueue.current && current.current === id && currentConnection.current === connection) {
        lastQueue.current = request;
        deliveredItems.current = value.delivered ?? [];
        setQueue(prior => ({ id, value: mergeOutbox(prior?.id === id ? prior.value : undefined, value) }));
        setQueueSupported(true);
      }
    } catch (e) {
      if (current.current === id && currentConnection.current === connection && messageOf(e).startsWith('404')) setQueueSupported(false);
    }
  }, [connection]);

  useEffect(() => {
    setThreads([]); setActivity({}); setProjects({}); setModels([]);
    if (!connection) return;
    let dead = false;
    let cancel = () => {};
    api<{ models: Model[] }>('GET', '/v1/models').then(data => { if (!dead) setModels(data.models); }).catch(() => {});
    api<Record<string, Project>>('GET', '/v1/projects').then(data => { if (!dead) setProjects(data); }).catch(() => {});
    let old = '';
    let lastList = 0;
    const setLink = (status: ActivityLink) => setActivityLink({ source: connection, status });
    void (async () => {
      while (!dead) {
        void reload().catch(() => {});
        let previous: Activity | undefined;
        const subscription = stream<Activity>('/v1/activity', line => {
          if (dead || currentConnection.current !== connection) return;
          if (!previous) setLink('live');
          const kind = notificationsEnabled.current ? activityNotification(previous, line) : undefined;
          previous = line;
          if (kind) void invoke('show_desktop_notification', { kind }).catch(() => { /* OS delivery is best-effort. */ });
          setActivity(line);
          const next = JSON.stringify(line);
          if (next !== old || Date.now() - lastList > 25_000) {
            old = next; lastList = Date.now(); void reload().catch(() => {});
          }
        });
        cancel = subscription.cancel;
        try { await subscription.done; } catch { /* Leave the last list visible while reconnecting. */ }
        if (dead || currentConnection.current !== connection) break;
        setLink(previous ? 'reconnecting' : 'unavailable');
        await new Promise<void>(resolve => {
          const resume = () => { window.clearTimeout(clock); wakeActivity.current = () => {}; resolve(); };
          const clock = window.setTimeout(resume, 1800);
          wakeActivity.current = resume;
        });
      }
    })();
    return () => { dead = true; wakeActivity.current(); cancel(); };
  }, [connection, reload]);

  const observed = selected ? activity[selected]?.run : undefined;
  const observedGoal = selected ? activity[selected]?.goal : undefined;
  const seen = useRef<{ thread: string | null; run: string | undefined; goal: string | undefined }>({ thread: null, run: undefined, goal: undefined });
  useEffect(() => {
    const newRun = observed && observed !== seen.current.run && observed !== follow.current?.run.id;
    // A followed run tells of its goal itself. The snapshot decides, as the activity leaves out threads not loaded.
    const newGoal = observedGoal !== seen.current.goal && !follow.current;
    if (selected === seen.current.thread && (newRun || newGoal)) {
      // An explicit refresh already reads the latest snapshot.
      if (manual.current?.read?.id !== selected) refreshThread({});
    }
    seen.current = { thread: selected, run: observed ?? undefined, goal: observedGoal };
  }, [selected, observed, observedGoal]);

  useEffect(() => {
    setQueue(undefined); setQueueSupported(undefined); deliveredItems.current = [];
    if (!selected || !connection) return;
    void reloadQueue(selected);
    const clock = window.setInterval(() => { if (!document.hidden) void reloadQueue(selected); }, 2200);
    return () => window.clearInterval(clock);
  }, [selected, connection, reloadQueue]);

  useEffect(() => {
    // Associate the one-shot refresh request with just this conversation subscription.
    const requested = revision.read;
    const readOnly = requested && !requested.started && requested.connection === connection && requested.id === selected ? requested : undefined;
    if (readOnly) readOnly.started = true;
    else requested?.settle('interrupted');
    if (!connection || !selected) { setLoading(false); setProblem(''); follow.current = null; return; }
    const id = selected;
    let dead = false;
    let cancel = () => {};
    let snap: Snapshot | undefined;
    let run: Run | undefined;
    setProblem('');
    setLoading(true);
    follow.current = null;
    // A snapshot holds every item known delivered before it was requested, if only in its older pages.
    const draw = (prior: ReadonlySet<string> | undefined, snapshot: Snapshot, run: Run | undefined, known: string[] = []) =>
      new Set([...prior ?? [], ...known, ...renderedItems(snapshot, run)]);
    const onEvent = (e: Event) => {
      if (dead || current.current !== id || currentConnection.current !== connection || !snap || !run || !e.event) return;
      run = applyEvent(run, e);
      if (e.event === 'plan') snap = { ...snap, plan: e.on };
      if (e.event === 'client' && e.action?.action === 'set_goal') snap = { ...snap, goal: e.action.goal as string | null };
      follow.current = { id, run, snap };
      const updated = snap;
      const live = run;
      setView(prior => {
        const same = prior?.id === id ? prior : undefined;
        const drawn = !same ? draw(undefined, updated, live) : e.queued && !same.drawn.has(e.queued) ? new Set([...same.drawn, e.queued]) : same.drawn;
        return { id, snapshot: same?.snapshot.running ? { ...same.snapshot, plan: updated.plan, goal: updated.goal } : updated, run: live, drawn };
      });
    };
    const showSnapshot = (line: Snapshot, known: string[]) => {
      snap = line;
      run = line.running ? { prompt: line.running.prompt, parts: [], cursor: -1, approvals: {}, status: 'Waiting for model' } : undefined;
      follow.current = run ? { id, snap, run } : null;
      const live = run;
      setView(previous => {
        const drawn = draw(previous?.id === id ? previous.drawn : undefined, line, live, known);
        // Keep loaded pages across an ordinary refresh, but not after the saved transcript was shortened.
        const old = previous?.id === id ? previous.snapshot : undefined;
        const oldStart = old?.history_start ?? 0;
        const nextStart = line.history_start ?? 0;
        if (old && oldStart < nextStart && nextStart <= oldStart + old.messages.length) {
          const overlap = old.messages[nextStart - oldStart];
          if (overlap && JSON.stringify(overlap) === JSON.stringify(line.messages[0])) {
            return { id, snapshot: { ...line, history_start: oldStart, messages: [...old.messages.slice(0, nextStart - oldStart), ...line.messages] }, run: live, drawn };
          }
        }
        return { id, snapshot: line, run: live, drawn };
      });
      setLoading(false);
      setProblem('');
      // A refreshed snapshot is enough; a running conversation may stream for much longer.
      readOnly?.settle('updated');
    };
    const read = async (rejoin: boolean) => {
      let initial = !rejoin;
      const known = deliveredItems.current;
      const path = rejoin && run?.id ? threadPath(id, `/runs/${run.id}?after=${Math.max(0, run.cursor)}`) : threadPath(id, latestHistory);
      const sub = stream<Snapshot | Event>(path, line => {
        if (dead || current.current !== id || currentConnection.current !== connection) return;
        if (initial) {
          initial = false;
          if ('messages' in line) showSnapshot(line, known);
        } else if ('event' in line) onEvent(line);
      });
      cancel = sub.cancel;
      await sub.done;
    };
    void (async () => {
      let rejoin = false;
      while (!dead) {
        try {
          await read(rejoin);
          if (dead || current.current !== id || currentConnection.current !== connection) return;
          if (!run?.end && run) { rejoin = !!run.id; await delay(900); continue; }
          if (run?.end) {
            const terminal = run.end;
            // An undelivered message must be back in the queue before the finished run leaves the transcript.
            await reloadQueue(id);
            const known = deliveredItems.current;
            const last = await first<Snapshot>(threadPath(id, latestHistory));
            if (dead || current.current !== id || currentConnection.current !== connection) return;
            if (last.running) { rejoin = false; continue; }
            showSnapshot(last, known);
            if (terminal.outcome !== 'answered') setView(prev => prev?.id === id ? { ...prev, notice: terminal.error ?? 'Run interrupted.' } : prev);
            void reload().catch(() => {});
          }
          if (!snap) throw new Error('The server didn’t return a conversation.');
          // Unfocused, it stays new until usePresence reports the focus back.
          if (!readOnly && document.hasFocus()) void api('POST', threadPath(id, '/viewed')).catch(() => {});
          break;
        } catch (e) {
          if (dead || current.current !== id || currentConnection.current !== connection) return;
          const error = messageOf(e);
          if (error.startsWith('404') && rejoin) { rejoin = false; continue; }
          setLoading(false);
          setProblem(error);
          readOnly?.settle('failed');
          if (error.startsWith('404') || error.startsWith('401') || error.startsWith('403')) break;
          rejoin = !!run?.id && !run.end;
          await delay(1800);
        }
      }
    })();
    return () => { dead = true; cancel(); readOnly?.settle('interrupted'); };
  }, [selected, connection, revision, reload, reloadQueue]);

  const refreshWorkspace = useCallback(async () => {
    if (!connection || currentConnection.current !== connection || manual.current?.source === connection) return;
    const request: NonNullable<typeof manual.current> = { source: connection };
    manual.current = request;
    setRefreshState({ source: connection, status: 'pending' });
    const id = current.current;
    const conversation = id ? new Promise<ConversationRead>(resolve => {
      const read: ManualRead = { connection, id, settle: result => {
        request.read = undefined;
        resolve(result);
      } };
      request.read = read;
      refreshThread({ read });
    }) : Promise.resolve('updated' as const);
    const list = reload().then(() => true, () => false);
    wakeActivity.current();
    const [listUpdated, result] = await Promise.all([list, conversation]);
    if (manual.current !== request) return;
    manual.current = null;
    if (currentConnection.current !== connection) return;
    const status = !listUpdated ? result === 'failed' ? 'failed' : 'list-failed'
      : result === 'failed' ? 'conversation-failed' : result;
    setRefreshState({ source: connection, status });
  }, [connection, reload]);

  useEffect(() => {
    if (refreshState?.status !== 'updated') return;
    const timer = window.setTimeout(() => setRefreshState(prior => prior === refreshState ? undefined : prior), 4500);
    return () => window.clearTimeout(timer);
  }, [refreshState]);

  const more = useCallback(async (before: number, beforePrepend: () => boolean) => {
    if (!selected || !connection || !before) return;
    const page = await first<Snapshot>(threadPath(selected, `?history_limit=${olderPageSize}&history_before=${before}`));
    if (current.current !== selected || currentConnection.current !== connection) return;
    const start = page.history_start ?? 0;
    if (start < 0 || start >= before || start + page.messages.length !== before) {
      throw new Error('The server didn’t return the requested history page.');
    }
    if (!beforePrepend()) return;
    setView(current => current?.id === selected && current.snapshot.history_start === before ? {
      ...current, snapshot: { ...current.snapshot, history_start: start, messages: [...page.messages, ...current.snapshot.messages] },
    } : current);
  }, [selected, connection]);

  const rendered = useMemo(() => view ? renderedItems(view.snapshot, view.run) : new Set<string>(), [view]);
  const outbox = useMemo(() => {
    if (!queue || queue.id !== selected) return undefined;
    const shown = view?.id === selected ? view : undefined;
    return shown ? waitingOutbox(queue.value, rendered, shown.drawn) : queue.value;
  }, [queue, view, rendered, selected]);

  return { threads, activity, models, projects, adoptProjects, online: link === 'live', link, listLoaded: !!connection && listLoaded === connection,
    refreshState: refreshState?.source === connection ? refreshState.status : 'idle', refreshWorkspace,
    loading, problem, view: view?.id === selected ? view : undefined,
    outbox, queueSupported, reload, more, reloadQueue,
    refresh: () => { manual.current?.read?.settle('interrupted'); refreshThread({}); } };
}
