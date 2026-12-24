import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { activityNotification } from './notifications';
import { api, applyEvent, delay, first, messageOf, stream, threadPath } from './protocol';
import type { Activity, Connection, Event, Model, Outbox, Project, Run, Snapshot, Thread } from './protocol';

const latestHistory = '?history_limit=100';
const olderPageSize = 40;

export function useWorkspace(connection: Connection | null, selected: string | null, desktopNotifications: boolean) {
  const [threads, setThreads] = useState<Thread[]>([]);
  const [activity, setActivity] = useState<Activity>({});
  const [models, setModels] = useState<Model[]>([]);
  const [projects, setProjects] = useState<Record<string, Project>>({});
  const [online, setOnline] = useState(false);
  const [revision, refreshThread] = useState(0);
  const [view, setView] = useState<{ id: string; snapshot: Snapshot; run?: Run; notice?: string }>();
  const [loading, setLoading] = useState(false);
  const [problem, setProblem] = useState('');
  const [queue, setQueue] = useState<{ id: string; value: Outbox }>();
  const [queueSupported, setQueueSupported] = useState<boolean | undefined>();
  const follow = useRef<{ id: string; run: Run; snap: Snapshot } | null>(null);
  const current = useRef(selected);
  current.current = selected;
  const currentConnection = useRef(connection);
  currentConnection.current = connection;
  const notificationsEnabled = useRef(desktopNotifications);
  notificationsEnabled.current = desktopNotifications;
  const threadRequest = useRef(0);

  const adoptProjects = useCallback((source: Connection, value: Record<string, Project>) => {
    if (currentConnection.current === source) setProjects(value);
  }, []);

  const reload = useCallback(async () => {
    if (!connection) return;
    const request = ++threadRequest.current;
    const list = await api<Thread[]>('GET', '/v1/threads');
    if (request === threadRequest.current && currentConnection.current === connection) setThreads(list);
  }, [connection]);

  const reloadQueue = useCallback(async (id = current.current) => {
    if (!id || !connection) return;
    try {
      const value = await api<Outbox>('GET', threadPath(id, '/outbox'));
      if (current.current === id && currentConnection.current === connection) { setQueue({ id, value }); setQueueSupported(true); }
    } catch (e) {
      if (current.current === id && currentConnection.current === connection && messageOf(e).startsWith('404')) setQueueSupported(false);
    }
  }, [connection]);

  useEffect(() => {
    setThreads([]); setActivity({}); setProjects({}); setModels([]); setOnline(false);
    if (!connection) return;
    let dead = false;
    let cancel = () => {};
    api<{ models: Model[] }>('GET', '/v1/models').then(data => { if (!dead) setModels(data.models); }).catch(() => {});
    api<Record<string, Project>>('GET', '/v1/projects').then(data => { if (!dead) setProjects(data); }).catch(() => {});
    let old = '';
    let lastList = 0;
    void (async () => {
      while (!dead) {
        void reload().catch(() => {});
        let previous: Activity | undefined;
        const subscription = stream<Activity>('/v1/activity', line => {
          if (dead || currentConnection.current !== connection) return;
          const kind = notificationsEnabled.current ? activityNotification(previous, line) : undefined;
          previous = line;
          if (kind) void invoke('show_desktop_notification', { kind }).catch(() => { /* OS delivery is best-effort. */ });
          setOnline(true);
          setActivity(line);
          const next = JSON.stringify(line);
          if (next !== old || Date.now() - lastList > 25_000) {
            old = next; lastList = Date.now(); void reload().catch(() => {});
          }
        });
        cancel = subscription.cancel;
        try { await subscription.done; } catch { /* Leave the last list visible while reconnecting. */ }
        if (!dead) { setOnline(false); await delay(1800); }
      }
    })();
    return () => { dead = true; cancel(); };
  }, [connection, reload]);

  const observed = selected ? activity[selected]?.run : undefined;
  const seen = useRef<{ thread: string | null; run: string | undefined }>({ thread: null, run: undefined });
  useEffect(() => {
    if (selected === seen.current.thread && observed && observed !== seen.current.run && observed !== follow.current?.run.id) {
      refreshThread(n => n + 1);
    }
    seen.current = { thread: selected, run: observed ?? undefined };
  }, [selected, observed]);

  useEffect(() => {
    setQueue(undefined); setQueueSupported(undefined);
    if (!selected || !connection) return;
    void reloadQueue(selected);
    const clock = window.setInterval(() => { if (!document.hidden) void reloadQueue(selected); }, 2200);
    return () => window.clearInterval(clock);
  }, [selected, connection, reloadQueue]);

  useEffect(() => {
    if (!connection || !selected) { setLoading(false); setProblem(''); follow.current = null; return; }
    const id = selected;
    let dead = false;
    let cancel = () => {};
    let snap: Snapshot | undefined;
    let run: Run | undefined;
    setProblem('');
    setLoading(true);
    follow.current = null;
    const onEvent = (e: Event) => {
      if (dead || !snap || !run || !e.event) return;
      run = applyEvent(run, e);
      if (e.event === 'plan') snap = { ...snap, plan: e.on };
      follow.current = { id, run, snap };
      const updated = snap;
      setView(prior => ({ id, snapshot: prior?.id === id && prior.snapshot.running ? { ...prior.snapshot, plan: updated.plan } : updated, run }));
      if (e.event === 'end') void reloadQueue(id);
    };
    const showSnapshot = (line: Snapshot) => {
      snap = line;
      run = line.running ? { prompt: line.running.prompt, parts: [], cursor: -1, approvals: {}, status: 'Waiting for model' } : undefined;
      follow.current = run ? { id, snap, run } : null;
      setView(previous => {
        // Keep loaded pages across an ordinary refresh, but not after the saved transcript was shortened.
        const old = previous?.id === id ? previous.snapshot : undefined;
        const oldStart = old?.history_start ?? 0;
        const nextStart = line.history_start ?? 0;
        if (old && oldStart < nextStart && nextStart <= oldStart + old.messages.length) {
          const overlap = old.messages[nextStart - oldStart];
          if (overlap && JSON.stringify(overlap) === JSON.stringify(line.messages[0])) {
            return { id, snapshot: { ...line, history_start: oldStart, messages: [...old.messages.slice(0, nextStart - oldStart), ...line.messages] }, run };
          }
        }
        return { id, snapshot: line, run };
      });
      setLoading(false);
      setProblem('');
    };
    const read = async (rejoin: boolean) => {
      let initial = !rejoin;
      const path = rejoin && run?.id ? threadPath(id, `/runs/${run.id}?after=${Math.max(0, run.cursor)}`) : threadPath(id, latestHistory);
      const sub = stream<Snapshot | Event>(path, line => {
        if (dead) return;
        if (initial) {
          initial = false;
          if ('messages' in line) showSnapshot(line);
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
          if (dead) return;
          if (!run?.end && run) { rejoin = !!run.id; await delay(900); continue; }
          if (run?.end) {
            const terminal = run.end;
            const last = await first<Snapshot>(threadPath(id, latestHistory));
            if (dead) return;
            if (last.running) { rejoin = false; continue; }
            showSnapshot(last);
            if (terminal.outcome !== 'answered') setView(prev => prev?.id === id ? { ...prev, notice: terminal.error ?? 'Run interrupted.' } : prev);
            void reload().catch(() => {});
          }
          if (!snap) throw new Error('The server didn’t return a conversation.');
          void api('POST', threadPath(id, '/viewed')).catch(() => {});
          break;
        } catch (e) {
          if (dead) return;
          const error = messageOf(e);
          if (error.startsWith('404') && rejoin) { rejoin = false; continue; }
          setLoading(false);
          setProblem(error);
          if (error.startsWith('404') || error.startsWith('401') || error.startsWith('403')) break;
          rejoin = !!run?.id && !run.end;
          await delay(1800);
        }
      }
    })();
    return () => { dead = true; cancel(); };
  }, [selected, connection, revision, reload, reloadQueue]);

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

  return { threads, activity, models, projects, adoptProjects, online, loading, problem, view: view?.id === selected ? view : undefined,
    outbox: queue?.id === selected ? queue?.value : undefined, queueSupported, reload, more, reloadQueue,
    refresh: () => refreshThread(n => n + 1) };
}
