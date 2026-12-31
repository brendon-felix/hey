import { type FormEvent, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent, type ReactNode, type CSSProperties, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { Channel, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Archive, ArchiveRestore, ArrowLeft, ArrowRight, ArrowUpRight, CircleAlert, ClipboardList, Brain, CornerDownLeft, Ellipsis, FileText, Folder, GitFork, Layers3, LoaderCircle, Menu as MenuIcon, MessageCircle, PanelLeftClose, PanelLeftOpen, Pencil, Pin, Plus, Search, Settings, SlidersHorizontal, SquarePen, Terminal, Trash2, X } from 'lucide-react';
import { api, canSteer, defaultUrl, emptyDraft, historyRows, mergeAttachments, messageOf, newThreadId, queueId, readFiles, replyText, threadPath } from './protocol';
import type { Connection, Draft, Part, Request, Row, Thread } from './protocol';
import { useWorkspace } from './useWorkspace';
import { ApprovalCard, AttachmentChip, BottomJump, Dialog, IconButton, Message, QueueIcon, ReplyParts, RichText, SettingsButton, copy } from './Views';
import { DiffLayoutContext } from './Diff';
import type { DiffLayout } from './diffLines';
import { ToolDetail } from './ToolDetail';
import { toolsTitle } from './ResponseActivity';
import type { ToolPart } from './protocol';
import { VimEditor, type VimHandle } from './VimEditor';
import { ViNavigation } from './viNavigation';
import { desktopShortcut, type DesktopAction } from './shortcuts';
import { trackFocusRing } from './focusRing';
import { mentionAt, mentionChoices, replaceMention, type Mention, type MentionChoice, type Skill } from './mentions';
import { TasksPanel, useTasks } from './Tasks';
import { MemoriesManager, ProjectsManager } from './Managers';
import { ToolInventory } from './ToolInventory';
import './styles.css';
import './ConnectionStatus.css';
import { ConnectionStatus, RefreshWorkspaceButton, useWindowOffline } from './ConnectionStatus';
import { AppearanceSettings, KeyboardSettings, NotificationSettings, SettingsLayout, type AppearanceMode, type SettingsSection } from './Settings';
import { SettingsConnection, type ConnectionCommand, type DevicePrompt } from './SettingsConnection';
import { ModelSettings, SettingsModelPicker } from './SettingsModelPicker';

const isMac = /Mac/.test(navigator.platform);
const mod = isMac ? '⌘' : 'Ctrl+';
const newDraft = 'new';
const defaultRailWidth = 267;
const historyPrefetchDistance = 800;
// scrollTop can be fractional, while scrollHeight and clientHeight are rounded.
const scrollSlack = 2;
const scrollEnd = (el: HTMLElement) => Math.max(0, el.scrollHeight - el.clientHeight);
const isRebounding = (top: number, end: number) => top < -scrollSlack || top > end + scrollSlack;
const clampRail = (width: number) => Math.round(Math.max(190, Math.min(310, width)));
const store = (key: string, value: string) => localStorage.setItem(`hey.${key}`, value);
const stored = (key: string, fallback = '') => localStorage.getItem(`hey.${key}`) ?? fallback;

interface Choice { label: string; icon?: ReactNode; run: () => void; disabled?: boolean; danger?: boolean }
type Popup = { items: Choice[] } & ({ x: number; y: number; anchor?: never } | { anchor: HTMLElement; align?: 'start' | 'end'; x?: never; y?: never });
type Sheet = { title: string; type: 'text'; initial?: string; help?: string; placeholder?: string; multiline?: boolean; apply: (text: string) => Promise<void> | void }
  | { title: string; type: 'confirm'; help: string; label: string; danger?: boolean; apply: () => Promise<void> | void }
  | { title: string; type: 'tool'; tools: ToolPart[]; focus: number }
  | { title: string; type: 'data'; data: unknown }
  | { title: string; type: 'settings'; section: SettingsSection }
  | { title: string; type: 'search' | 'model' | 'project' | 'memories' | 'tasks' | 'tools' | 'commands' };

const settingsSheet = (section: SettingsSection = 'appearance', title = 'Hey settings'): Sheet => ({ type: 'settings', section, title });

const baseCommands = [
  ['/new', 'Start a new conversation'], ['/resume', 'Search conversations'], ['/model', 'Choose a model'], ['/think', 'Choose reasoning effort'],
  ['/plan', 'Toggle plan mode'], ['/goal', 'Set or clear a goal'], ['/compact', 'Compact the conversation'], ['/fork', 'Branch this conversation'],
  ['/edit', 'Edit the most recent prompt'], ['/copy', 'Copy the latest response'], ['/copy-all', 'Copy the visible transcript'], ['/undo', 'Undo the last file-changing response'],
  ['/tasks', 'View conversation tasks'], ['/agents', 'Inspect subagents'], ['/tools', 'Inspect tools and permissions'], ['/projects', 'Browse host projects'], ['/skills', 'Browse host skills'],
  ['/prompts', 'Browse MCP prompt templates'], ['/memories', 'Manage host memories'], ['/shared', 'List shared files'], ['/settings', 'Open settings'], ['/keys', 'Show Vim and keyboard shortcuts'],
];

function Menu({ popup, close, vimEnabled }: { popup: Popup; close: () => void; vimEnabled: boolean }) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const previous = popup.anchor ?? document.activeElement as HTMLElement | null;
    const width = el.offsetWidth, height = el.offsetHeight;
    const bounds = popup.anchor?.getBoundingClientRect();
    const below = bounds ? bounds.bottom + 5 : popup.y!;
    const x = bounds ? ('align' in popup && popup.align === 'end' ? bounds.right - width : bounds.left) : popup.x!;
    const y = bounds && below + height > innerHeight - 8 && bounds.top - 5 - height >= 8 ? bounds.top - 5 - height : below;
    el.style.left = `${Math.max(8, Math.min(x, innerWidth - width - 8))}px`;
    el.style.top = `${Math.max(8, Math.min(y, innerHeight - height - 8))}px`;
    el.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus();
    const dismiss = (e: PointerEvent) => { if (!el.contains(e.target as Node) && !popup.anchor?.contains(e.target as Node)) close(); };
    const resized = () => close();
    window.addEventListener('pointerdown', dismiss, true);
    window.addEventListener('resize', resized);
    return () => { window.removeEventListener('pointerdown', dismiss, true); window.removeEventListener('resize', resized); if (el.contains(document.activeElement) && previous?.isConnected) previous.focus({ preventScroll: true }); };
  }, [popup]);
  return <div ref={ref} className="menu frosted" role="menu" onKeyDown={e => {
    if (e.key === 'Escape' || e.key === 'Tab') { e.preventDefault(); close(); return; }
    const key = vimEnabled && e.key === 'j' ? 'ArrowDown' : vimEnabled && e.key === 'k' ? 'ArrowUp' : e.key;
    if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(key)) return;
    e.preventDefault();
    const buttons = Array.from(e.currentTarget.querySelectorAll<HTMLButtonElement>('button:not(:disabled)'));
    const i = buttons.indexOf(document.activeElement as HTMLButtonElement);
    const index = key === 'Home' ? 0 : key === 'End' ? buttons.length - 1 : (i + (key === 'ArrowDown' ? 1 : -1) + buttons.length) % buttons.length;
    buttons[index]?.focus();
  }}>{popup.items.map(item => <button key={item.label} role="menuitem" disabled={item.disabled} className={item.danger ? 'danger' : ''} onClick={() => { close(); item.run(); }}>{item.icon}{item.label}</button>)}</div>;
}

function App() {
  const [connection, setConnection] = useState<Connection | null>(null);
  const connectionRef = useRef(connection);
  connectionRef.current = connection;
  const [connecting, setConnecting] = useState(false);
  const [connectError, setConnectError] = useState('');
  const [connectFeedback, setConnectFeedback] = useState('');
  const connectionDirty = useRef(false);
  const markConnectionDirty = useCallback((dirty: boolean) => { connectionDirty.current = dirty; }, []);
  const [devicePrompt, setDevicePrompt] = useState<DevicePrompt | null>(null);
  const [selected, setSelected] = useState<string | null>(null);
  const [navigation, setNavigation] = useState<{ list: (string | null)[]; index: number }>({ list: [null], index: 0 });
  const [sidebar, setSidebar] = useState(stored('sidebar', 'open') === 'open');
  const [vimEnabled, setVimEnabled] = useState(stored('vim', 'on') === 'on');
  useEffect(() => { store('vim', vimEnabled ? 'on' : 'off'); }, [vimEnabled]);
  const [diffLayout, setDiffLayout] = useState<DiffLayout>(() => stored('diff-layout') === 'split' ? 'split' : 'unified');
  useEffect(() => { store('diff-layout', diffLayout); }, [diffLayout]);
  const [desktopNotifications, setDesktopNotifications] = useState(() => stored('desktop-notifications') === 'on');
  useEffect(() => { store('desktop-notifications', desktopNotifications ? 'on' : 'off'); }, [desktopNotifications]);
  const vi = useRef(new ViNavigation());
  const sidebarView = useRef<HTMLElement>(null);
  const mainPane = useRef<HTMLElement>(null);
  const vimComposer = useRef<VimHandle>(null);
  const focusOnSelect = useRef(false);
  const [composerMode, setComposerMode] = useState('normal');
  const [railWidth, setRailWidth] = useState(() => clampRail(Number(stored('rail-width')) || defaultRailWidth));
  const [resizingRail, setResizingRail] = useState(false);
  useEffect(() => { store('rail-width', String(railWidth)); }, [railWidth]);
  const [overlay, setOverlay] = useState(false);
  const [narrow, setNarrow] = useState(() => matchMedia('(max-width:760px)').matches);
  const docked = sidebar && !narrow;
  useEffect(() => {
    const query = matchMedia('(max-width:760px)');
    const update = () => { setNarrow(query.matches); setOverlay(false); };
    query.addEventListener('change', update);
    return () => query.removeEventListener('change', update);
  }, []);
  const [archiveOpen, setArchiveOpen] = useState(false);
  const [projectFilter, setProjectFilter] = useState('');
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const draftsRef = useRef(drafts);
  const [model, setModel] = useState('');
  const [thinking, setThinking] = useState<string | null>(null);
  const [newGoal, setNewGoal] = useState('');
  const [systemPrompt, setSystemPrompt] = useState('');
  const [newPlan, setNewPlan] = useState(false);
  const [mode, setMode] = useState<AppearanceMode>(() => {
    const setting = stored('theme', 'system');
    return setting === 'light' || setting === 'dark' ? setting : 'system';
  });
  const [sheet, setSheet] = useState<Sheet | null>(null);
  const dirtySheet = useRef<Sheet | null>(null);
  const savingEdit = useRef(false);
  const managerBusy = useRef(false);
  const managerDirty = useRef(false);
  const managerStateChanged = useCallback((busy: boolean, dirty: boolean) => {
    managerBusy.current = busy; managerDirty.current = dirty;
  }, []);
  const pendingFiles = useRef(new Set<{ connection: Connection | null }>());
  const [exitRequest, setExitRequest] = useState<'close' | 'quit' | null>(null);
  const desktopAction = useRef<(action: DesktopAction) => void>(() => {});
  const [menu, setMenu] = useState<Popup | null>(null);
  const [quickText, setQuickText] = useState('');
  const [toast, setToast] = useState<{ text: string; error: boolean } | null>(null);
  const [busy, setBusy] = useState(false);
  const [paging, setPaging] = useState(false);
  const [pageError, setPageError] = useState<{ before: number; message: string }>();
  const pageRequest = useRef<symbol | null>(null);
  const historyBoundary = useRef<HTMLDivElement>(null);
  const [jump, setJump] = useState(false);
  const [drag, setDrag] = useState(false);
  const scroll = useRef<HTMLDivElement>(null);
  const transcript = useRef<HTMLDivElement>(null);
  const toolbar = useRef<HTMLElement>(null);
  const [toolbarUnderlap, setToolbarUnderlap] = useState(false);
  const previousScrollEnd = useRef(0);
  const rebounding = useRef(false);
  const textarea = useRef<HTMLTextAreaElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const fileMention = useRef<{ key: string; mention: Mention } | null>(null);
  const [mentionCursor, setMentionCursor] = useState<number | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [dismissedMention, setDismissedMention] = useState('');
  const [catalog, setCatalog] = useState<{ connection: Connection; skills: Skill[]; shared: string[]; unavailable: boolean }>();
  const stick = useRef(true);
  const pageAnchor = useRef<{ before: number; element: Element | null; top: number; height: number; scrollTop: number } | null>(null);
  const scrollKey = useRef<string | null>(null);
  const scrollPositions = useRef<Record<string, number>>({});
  const currentKey = useRef('');
  const saving = useRef(false);
  const queuedFiles = useRef(new Map<string, Draft['files']>());
  const connectingRef = useRef(false);
  const workspace = useWorkspace(connection, selected, desktopNotifications);
  const offline = useWindowOffline();
  const tasks = useTasks({ connection, threadId: selected, open: sheet?.type === 'tasks', online: workspace.online });
  const { view, activity, threads } = workspace;
  const hasTranscript = !!view;
  const thread = threads.find(item => item.id === selected);
  useEffect(() => { if (thread?.archived) setArchiveOpen(true); }, [selected, thread?.archived]);
  const key = selected ?? newDraft;
  currentKey.current = key;
  const draft = drafts[key] ?? emptyDraft;
  const activeMention = mentionCursor === null ? undefined : mentionAt(draft.text, mentionCursor);
  const mentionKey = activeMention ? `${key}:${activeMention.from}:${activeMention.query}` : '';
  const mentionOpen = !!activeMention && mentionKey !== dismissedMention && !sheet && !menu;
  const known = catalog?.connection === connection ? catalog : undefined;
  const mentionItems = mentionOpen ? mentionChoices(activeMention!.query, known?.skills ?? [], threads.filter(t => t.id !== selected), known?.shared ?? []) : [];
  const mentionSelected = Math.min(mentionIndex, mentionItems.length - 1);
  const mentionOption = (index: number) => `hey-mention-${index}`;
  const picker = mentionOpen ? { id: 'hey-mentions', selectedId: mentionSelected >= 0 ? mentionOption(mentionSelected) : undefined } : undefined;
  useEffect(() => { setMentionIndex(0); }, [mentionKey]);
  useEffect(() => { if (!activeMention) setDismissedMention(''); }, [mentionKey]);
  useEffect(() => { setMentionCursor(null); }, [key]);
  useEffect(() => {
    if (!connection || !mentionOpen || known) return;
    let stale = false;
    void Promise.allSettled([api<{ skills: Skill[] }>('GET', '/v1/skills'), api<string[]>('GET', '/v1/shared')]).then(([skills, shared]) => {
      if (!stale) setCatalog({ connection, skills: skills.status === 'fulfilled' ? skills.value.skills ?? [] : [], shared: shared.status === 'fulfilled' ? shared.value ?? [] : [], unavailable: skills.status === 'rejected' || shared.status === 'rejected' });
    });
    return () => { stale = true; };
  }, [connection, mentionOpen, known]);
  useEffect(() => { if (mentionOpen && mentionSelected >= 0) document.getElementById(mentionOption(mentionSelected))?.scrollIntoView({ block: 'nearest' }); }, [mentionOpen, mentionSelected]);
  const outbox = workspace.outbox;
  const running = !!view?.run && !view.run.end || !!selected && ['running', 'asking'].includes(activity[selected]?.status ?? '');
  const currentPlan = selected ? !!view?.snapshot.plan : newPlan;
  const currentGoal = selected ? view?.snapshot.goal ?? '' : newGoal;
  const signedIn = !!connection;
  const historyStart = view?.snapshot.history_start ?? 0;
  const historyError = pageError?.before === historyStart ? pageError.message : undefined;
  const { more: moreHistory } = workspace;
  const rows = useMemo(() => historyRows(view?.snapshot.messages ?? [], historyStart), [view?.snapshot.messages, historyStart]);
  const latestPrompt = rows.findLast(row => row.role === 'user');

  function inform(text: string, error = false) { setToast({ text, error }); }
  useEffect(() => {
    if (!toast) return;
    const id = setTimeout(() => setToast(null), toast.error ? 7500 : 3600);
    return () => clearTimeout(id);
  }, [toast]);
  useEffect(() => {
    document.documentElement.dataset.theme = mode;
    store('theme', mode);
  }, [mode]);
  useEffect(() => { store('sidebar', sidebar ? 'open' : 'closed'); }, [sidebar]);
  useEffect(() => { setQuickText(''); }, [sheet]);

  async function connect(command: ConnectionCommand | 'startup', args?: Record<string, unknown>) {
    if (connectingRef.current) return;
    connectingRef.current = true;
    setConnecting(true); setConnectError(''); setConnectFeedback('');
    const onPrompt = command === 'connect_workos' || command === 'import_cli'
      ? new Channel<DevicePrompt>(prompt => {
          setDevicePrompt(prompt);
          void invoke('open_link', { url: prompt.verification_uri }).catch(() => {
            if (connectingRef.current) setConnectError('Browser did not open. Use Open WorkOS sign-in.');
          });
        }) : null;
    try {
      let config: Connection | null;
      if (command === 'startup') {
        config = await invoke<Connection | null>('connect_saved');
        if (!config) {
          try { config = await invoke<Connection>('connect_cli'); }
          catch { return; } // A CLI profile is optional and may depend on the launching shell.
        }
      } else config = await invoke<Connection>(command, onPrompt ? { ...args, onPrompt } : args);
      if (connection && connection.url !== config.url) {
        saveDrafts({}); setNewGoal(''); scrollPositions.current = {}; queuedFiles.current.clear();
        setSelected(null); setNavigation({ list: [null], index: 0 }); setNewPlan(false); setProjectFilter('');
      }
      store('origin', config.url);
      connectionRef.current = config;
      setConnection(config); setModel(config.defaults.model); setThinking(config.defaults.thinking);
      setSheet(null);
      if (connection) focusComposer();
    } catch (e) {
      setConnectError(messageOf(e));
      if (command === 'startup') setSheet(settingsSheet('connection', 'Connection settings'));
    }
    finally {
      if (onPrompt) onPrompt.onmessage = () => {};
      setDevicePrompt(null); setConnecting(false); connectingRef.current = false;
    }
  }
  async function forgetConnection() {
    if (connectingRef.current) return;
    connectingRef.current = true;
    setConnecting(true); setConnectError(''); setConnectFeedback('');
    try {
      await invoke('forget_saved_connection');
      setConnectFeedback(connection ? 'Saved connection removed. This window stays connected until you quit.' : 'Saved connection removed.');
    } catch (e) { setConnectError(messageOf(e)); }
    finally { setConnecting(false); connectingRef.current = false; }
  }
  useEffect(() => { void connect('startup'); }, []);
  useEffect(() => { if (signedIn) focusComposer(); }, [signedIn]);
  function rememberScroll() {
    const el = scroll.current;
    if (!selected || !el) return;
    if (stick.current) delete scrollPositions.current[selected];
    else scrollPositions.current[selected] = Math.max(0, Math.min(scrollEnd(el), el.scrollTop));
  }
  function select(id: string | null, focus = false) {
    setSheet(null); setMenu(null); setOverlay(false);
    if (id !== selected) {
      rememberScroll();
      setNavigation(old => ({ list: [...old.list.slice(0, old.index + 1), id], index: old.index + 1 }));
      // Each conversation mounts its own editor, so focus must wait for that commit.
      focusOnSelect.current = focus || !id;
      setSelected(id);
    } else if (focus || !id) focusComposer();
  }
  useLayoutEffect(() => {
    if (!focusOnSelect.current) return;
    focusOnSelect.current = false;
    focusComposer();
  }, [selected]);
  function navigate(delta: number) {
    const i = navigation.index + delta;
    if (i < 0 || i >= navigation.list.length) return;
    rememberScroll();
    setSheet(null); setMenu(null); setSelected(navigation.list[i]); setNavigation({ ...navigation, index: i });
  }
  function focusComposer(insert = true) { setTimeout(() => { if (vimComposer.current) vimComposer.current.focus(insert); else textarea.current?.focus({ preventScroll: true }); }, 0); }
  function focusReading() { setTimeout(() => (scroll.current ?? mainPane.current)?.focus({ preventScroll: true }), 0); }
  function focusSidebar() {
    if (narrow) setOverlay(true); else setSidebar(true);
    setTimeout(() => {
      const rail = sidebarView.current;
      const row = rail?.querySelector<HTMLElement>('.thread-link[aria-current]') ?? rail?.querySelector<HTMLElement>('.thread-link') ?? rail?.querySelector<HTMLElement>('.sidebar-action');
      row?.focus();
    }, 0);
  }
  function saveDrafts(next: Record<string, Draft>) {
    // Publish immediately for another file-read callback in the same frame.
    draftsRef.current = next;
    setDrafts(next);
  }
  function updateDraft(patch: Partial<Draft>, id = key) {
    const old = draftsRef.current;
    saveDrafts({ ...old, [id]: { ...(old[id] ?? emptyDraft), ...patch } });
  }
  function consumeDraft(previous: Draft, id: string) {
    if (draftsRef.current[id] === previous) updateDraft(emptyDraft, id);
  }
  const setFollowing = useCallback((following: boolean) => {
    stick.current = following;
    setJump(!following);
  }, []);
  function jumpToBottom() {
    rebounding.current = false;
    const el = scroll.current;
    if (el) {
      previousScrollEnd.current = scrollEnd(el);
      el.scrollTop = previousScrollEnd.current;
    }
    setFollowing(true);
  }
  const followResize = useCallback((el: HTMLElement) => {
    const end = scrollEnd(el);
    const previousEnd = previousScrollEnd.current;
    if (end === previousEnd) return;
    const top = el.scrollTop;
    // New content can move the lower boundary while Safari is still rubber-banding.
    if (rebounding.current || isRebounding(top, end)) return;
    previousScrollEnd.current = end;
    if (!stick.current) return;
    // A user scroll can reach the DOM before its scroll event is delivered.
    if (top < Math.min(previousEnd, end) - scrollSlack) { setFollowing(false); return; }
    if (end - top > scrollSlack) el.scrollTop = end;
  }, [setFollowing]);
  const syncToolbarUnderlap = useCallback((el: HTMLElement | null) => {
    if (!isMac) return;
    if (!el || el.scrollTop <= 0) { setToolbarUnderlap(false); return; }
    const header = toolbar.current;
    // Ignore the empty history sentinel and the padding above the first row.
    const first = transcript.current?.querySelector(':scope > :not(.older:empty)');
    setToolbarUnderlap(!!header && !!first && first.getBoundingClientRect().top < header.getBoundingClientRect().bottom);
  }, []);
  function updateScroll(el: HTMLElement) {
    syncToolbarUnderlap(el);
    const end = scrollEnd(el);
    rebounding.current = isRebounding(el.scrollTop, end);
    if (rebounding.current) return;
    // Geometry can change before ResizeObserver runs, or while a bounce is settling.
    followResize(el);
    setFollowing(end - el.scrollTop <= scrollSlack);
  }
  useLayoutEffect(() => {
    pageRequest.current = null;
    pageAnchor.current = null;
    setPaging(false);
    setPageError(undefined);
  }, [selected, connection]);
  useLayoutEffect(() => {
    const el = scroll.current;
    if (!el || !hasTranscript || !selected) { scrollKey.current = null; return; }
    if (scrollKey.current !== selected) {
      scrollKey.current = selected;
      rebounding.current = false;
      const prior = scrollPositions.current[selected];
      if (prior === undefined) jumpToBottom();
      else {
        previousScrollEnd.current = scrollEnd(el);
        el.scrollTop = prior;
        setFollowing(previousScrollEnd.current - el.scrollTop <= scrollSlack);
      }
      return;
    }
    const anchor = pageAnchor.current;
    if (anchor && historyStart < anchor.before) {
      pageAnchor.current = null;
      if (anchor.element && el.contains(anchor.element)) {
        el.scrollTop += anchor.element.getBoundingClientRect().top - anchor.top;
      } else {
        el.scrollTop = anchor.scrollTop + el.scrollHeight - anchor.height;
      }
    }
  }, [selected, hasTranscript, historyStart]);
  useLayoutEffect(() => {
    const el = scroll.current;
    syncToolbarUnderlap(el);
    const content = transcript.current;
    if (!el || !content || !hasTranscript) return;
    // Follow rendered height (including late images and composer resizing), not stream events.
    const observer = new ResizeObserver(() => {
      followResize(el);
      syncToolbarUnderlap(el);
    });
    observer.observe(el);
    observer.observe(content);
    return () => observer.disconnect();
  }, [selected, hasTranscript, followResize, syncToolbarUnderlap]);
  useLayoutEffect(() => {
    const area = textarea.current;
    if (!area) return;
    area.style.height = '0px';
    area.style.height = `${Math.min(168, Math.max(49, area.scrollHeight))}px`;
  }, [draft.text, selected, signedIn, vimEnabled]);
  const loadMore = useCallback(async () => {
    if (!historyStart || !scroll.current || pageRequest.current) return;
    const request = Symbol();
    pageRequest.current = request;
    setPaging(true);
    setPageError(undefined);
    try {
      await moreHistory(historyStart, () => {
        const el = scroll.current;
        const marker = historyBoundary.current;
        if (!el || marker?.dataset.before !== String(historyStart) || pageRequest.current !== request) return false;
        // Sample at arrival: the reader may have scrolled or received live output meanwhile.
        const first = marker.nextElementSibling;
        // The first saved row can merge with the last reply of the prepended page.
        const element = first?.nextElementSibling ?? first;
        pageAnchor.current = stick.current ? null : {
          before: historyStart, element, top: element?.getBoundingClientRect().top ?? 0, height: el.scrollHeight, scrollTop: el.scrollTop,
        };
        return true;
      });
    } catch (e) {
      if (pageRequest.current === request) setPageError({ before: historyStart, message: messageOf(e) });
    } finally {
      if (pageRequest.current === request) { pageRequest.current = null; setPaging(false); }
    }
  }, [historyStart, moreHistory]);
  useEffect(() => {
    const root = scroll.current;
    const marker = historyBoundary.current;
    if (!root || !marker || !historyStart || paging || historyError) return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting && marker.isConnected) { observer.disconnect(); void loadMore(); }
    }, { root, rootMargin: `${historyPrefetchDistance}px 0px 0px` });
    observer.observe(marker);
    return () => observer.disconnect();
  }, [historyStart, paging, historyError, loadMore]);
  async function attempt(action: () => Promise<void>) {
    if (saving.current) return;
    saving.current = true; setBusy(true);
    try { await action(); } catch (e) { inform(messageOf(e), true); }
    finally { saving.current = false; setBusy(false); }
  }
  async function addFiles(files: FileList | File[], mention?: Mention) {
    if (!files.length) return;
    const read = { connection };
    pendingFiles.current.add(read);
    try {
      const added = await readFiles(files);
      if (connectionRef.current !== connection) return;
      const current = draftsRef.current[key] ?? emptyDraft;
      updateDraft({ files: mergeAttachments(current.files, added) }, key);
      if (mention && currentKey.current === key && current.text === draft.text) replaceComposerMention(mention, '');
    } catch (e) {
      if (connectionRef.current === connection) inform(messageOf(e), true);
    } finally { pendingFiles.current.delete(read); }
  }
  function request(prompt: string, files = draft.files, task: Request['task'] = 'answer'): Request {
    return { prompt, attachments: files, model, thinking, system_prompt: systemPrompt.trim() || null, task, surface: 'json' };
  }
  async function start(prompt: string, args = request(prompt), consume = true) {
    const id = selected ?? newThreadId();
    if (!connection) { setSheet(settingsSheet('connection', 'Connect to hey')); return; }
    if (!selected && newPlan) await api('PUT', threadPath(id, '/plan'), true);
    if (!selected && newGoal) await api('PUT', threadPath(id, '/goal'), newGoal);
    await api('POST', threadPath(id, '/run'), args, true);
    if (consume) consumeDraft(draft, key);
    if (!selected) {
      setNewPlan(false);
      setNewGoal('');
      select(id, true);
    } else if (currentKey.current === id) { jumpToBottom(); workspace.refresh(); }
    void workspace.reload().catch(() => {});
  }
  async function pushQueue(kind: 'follow_up' | 'steer', prompt: string, pending = draft) {
    if (!selected) return;
    const id = selected;
    const itemId = queueId();
    if (kind === 'steer') {
      if (!canSteer(pending.files)) throw new Error('Images and PDFs can’t steer a running reply. Queue or send the draft as a follow-up instead.');
      const run = view?.run?.id;
      if (!run) throw new Error('Wait for the connection to catch up with the current run.');
      const message = { prompt, attachments: pending.files };
      if (workspace.queueSupported !== true) await api('POST', threadPath(id, '/steer'), message);
      else await api('POST', threadPath(id, '/outbox'), { id: itemId, kind, run, message });
    } else {
      await api('POST', threadPath(id, '/outbox'), { id: itemId, kind, request: request(prompt, pending.files) });
    }
    if (pending.files.length && workspace.queueSupported === true) queuedFiles.current.set(itemId, pending.files);
    // List it before the composer lets go of it.
    await workspace.reloadQueue(id); consumeDraft(pending, id);
  }
  async function stop(send: boolean) {
    if (!selected) return;
    const id = selected;
    const latest = workspace.queueSupported === true ? await api<import('./protocol').Outbox>('GET', threadPath(id, '/outbox')) : undefined;
    if (send && latest && (latest.items.length || latest.paused)) throw new Error('The shared queue is not empty or is paused. Queue this draft instead.');
    if (latest && !latest.paused) await api('PUT', threadPath(id, '/outbox/pause'), true);
    try {
      await api('DELETE', threadPath(id, '/run'));
      if (send && latest) {
        await pushQueue('follow_up', draft.text.trim());
        await api('PUT', threadPath(id, '/outbox/pause'), false);
      } else if (send) {
        // Pre-outbox hosts can take a moment to finish the interrupted run.
        for (let i = 0; ; i++) {
          try { await start(draft.text.trim()); break; }
          catch (e) { if (!messageOf(e).startsWith('409') || i >= 19) throw e; await new Promise(resolve => setTimeout(resolve, 300)); }
        }
      }
      inform(send ? 'Interrupted and sent' : 'Run stopped');
    } finally { await workspace.reloadQueue(id); }
  }

  function showMenu(event: MouseEvent, items: Choice[], context = false) {
    event.preventDefault(); event.stopPropagation();
    setMenu(context ? { x: event.clientX, y: event.clientY, items } : { anchor: event.currentTarget as HTMLElement, items });
  }
  function requireThread(): string { if (!selected) throw new Error('Open a conversation first.'); return selected; }
  function refreshList() { void workspace.reload().catch(e => inform(messageOf(e), true)); }
  async function fork(id: string, keep?: number, edited?: string) {
    const result = await api<string>('POST', threadPath(id, keep === undefined ? '/fork' : '/fork-at'), keep);
    if (edited !== undefined) updateDraft({ text: edited }, result);
    select(result, edited !== undefined); refreshList();
  }
  function moveProject(t: Thread) {
    setSheet({ type: 'text', title: 'Move to project', initial: t.project, placeholder: 'Exact host project name',
      help: Object.keys(workspace.projects).length ? `Projects: ${Object.keys(workspace.projects).join(', ')}. Leave empty to remove.` : 'No host projects listed. Leave empty to remove the assignment.',
      apply: async value => { await api('PUT', threadPath(t.id, '/project'), value.trim() || null); refreshList(); } });
  }
  function threadMenu(t: Thread): Choice[] {
    return [
      { label: 'Rename…', icon: <Pencil />, run: () => setSheet({ type: 'text', title: 'Rename conversation', initial: t.title, apply: async text => { await api('PUT', threadPath(t.id, '/title'), text); refreshList(); } }) },
      { label: t.pinned ? 'Unpin' : 'Pin', icon: <Pin />, run: () => void attempt(async () => { await api('PUT', threadPath(t.id, '/pinned'), !t.pinned); refreshList(); }) },
      { label: 'Move to project…', icon: <Folder />, run: () => moveProject(t) },
      { label: 'Branch conversation', icon: <GitFork />, run: () => void attempt(() => fork(t.id)) },
      { label: 'Copy conversation ID', icon: <FileText />, run: () => void attempt(async () => { await copy(t.id); inform('Conversation ID copied'); }) },
      { label: t.archived ? 'Restore' : 'Archive', icon: t.archived ? <ArchiveRestore /> : <Archive />, disabled: ['running', 'asking'].includes(activity[t.id]?.status ?? t.status), run: () => void attempt(async () => {
        await api('PUT', threadPath(t.id, '/archived'), !t.archived);
        inform(t.archived ? 'Conversation restored to Recent' : 'Conversation archived');
        refreshList();
      }) },
      { label: 'Move to Trash…', icon: <Trash2 />, danger: true, disabled: ['running', 'asking'].includes(activity[t.id]?.status ?? t.status), run: () => setSheet({ type: 'confirm', title: 'Move conversation to Trash?', help: `“${t.title}” will be removed from the conversation list on all clients.`, label: 'Move to Trash', danger: true, apply: async () => {
        await api('DELETE', threadPath(t.id)); if (selected === t.id) select(null); refreshList();
      } }) },
    ];
  }

  async function editLatest(target?: unknown) {
    const id = requireThread();
    const result = await api<{ status: string; target?: unknown; reason?: string; text?: string }>('POST', threadPath(id, '/edit-latest'), { target: target ?? null, confirmed: target !== undefined });
    if (result.status === 'confirm') {
      setSheet({ type: 'confirm', title: 'Edit the latest prompt?', help: result.reason ?? 'The current reply will be discarded.', label: 'Edit prompt', apply: () => editLatest(result.target) });
    } else if (result.status === 'draft') {
      updateDraft({ text: result.text ?? '' }, id); if (currentKey.current === id) workspace.refresh(); focusComposer();
    } else throw new Error(result.reason ?? 'No previous prompt can be edited.');
  }
  function editMessage(row: Row) {
    if (!selected) return;
    const id = selected;
    if (row === latestPrompt && !running && !draft.text.trim() && !draft.files.length) { void attempt(() => editLatest()); return; }
    setSheet({ type: 'text', title: 'Edit in a new branch', initial: row.text, multiline: true,
      help: 'The original conversation stays unchanged. The edited prompt opens as a draft in a branch.', apply: text => fork(id, row.index, text) });
  }
  async function togglePlan(force?: boolean) {
    const desired = force ?? !currentPlan;
    if (!selected) { setNewPlan(desired); return; }
    await api('PUT', threadPath(selected, '/plan'), desired);
    if (!running) workspace.refresh();
  }
  function setGoal(initial?: string) {
    setSheet({ type: 'text', title: 'Conversation goal', initial: initial ?? currentGoal, help: 'Leave blank to clear it. A goal is used for subsequent replies and, if running, for the current one, from every client.', multiline: true,
      apply: async value => {
        if (!selected) { setNewGoal(value.trim()); return; }
        await api('PUT', threadPath(selected, '/goal'), value.trim() || null);
        if (!running) workspace.refresh();
      } });
  }
  function inspect(tools: ToolPart[], focus: number) {
    setSheet({ type: 'tool', title: toolsTitle(tools), tools, focus });
  }
  const openData = (title: string, path: string) => void attempt(async () => { setSheet({ type: 'data', title, data: await api('GET', path) }); });
  function executeSlash(input: string, fromComposer = false) {
    const [, name, rest = ''] = input.match(/^\/(\S+)(?:\s+([\s\S]*))?$/) ?? [];
    if (!name || !baseCommands.some(([cmd]) => cmd === `/${name}`)) return false;
    if (fromComposer) updateDraft({ text: '' });
    switch (name) {
      case 'new': select(null, true); break;
      case 'resume': setSheet({ type: 'search', title: 'Find conversation' }); break;
      case 'model': setSheet({ type: 'model', title: 'Choose a model' }); break;
      case 'think': setSheet(settingsSheet('models')); break;
      case 'plan': void attempt(() => togglePlan(rest === 'on' ? true : rest === 'off' ? false : undefined)); break;
      case 'goal': setGoal(rest || undefined); break;
      case 'compact': void attempt(async () => { if (running) await api('POST', threadPath(requireThread(), '/compact'), rest); else { requireThread(); await start(rest, request(rest, [], 'compact'), false); } }); break;
      case 'fork': void attempt(() => fork(requireThread())); break;
      case 'edit': void attempt(() => editLatest()); break;
      case 'copy': void attempt(async () => { await copy(replyText(view?.run?.parts ?? rows.findLast(r => r.role === 'assistant')?.parts)); inform('Response copied'); }); break;
      case 'copy-all': void attempt(async () => { await copy(rows.map(r => `${r.role === 'user' ? 'You' : 'Hey'}: ${r.text ?? replyText(r.parts)}`).join('\n\n')); inform('Visible transcript copied'); }); break;
      case 'undo': if (selected) setSheet({ type: 'confirm', title: 'Undo file changes?', help: 'Restore the files changed by the latest answer that changed any.', label: 'Undo changes', apply: async () => { const result = await api('POST', threadPath(selected, '/undo')); inform(result ? 'File changes undone' : 'No file changes to undo'); } }); break;
      case 'tasks': setSheet({ type: 'tasks', title: 'Conversation tasks' }); break;
      case 'tools': setSheet({ type: 'tools', title: 'Tools and permissions' }); break;
      case 'agents': if (selected) openData('Conversation agents', threadPath(selected, '/agents')); else inform('Open a conversation first'); break;
      case 'projects': setSheet({ type: 'project', title: 'Host projects' }); break;
      case 'memories': setSheet({ type: 'memories', title: 'Host memories' }); break;
      case 'skills': case 'prompts': case 'shared': openData(`Host ${name}`, `/v1/${name}`); break;
      case 'settings': setSheet(settingsSheet()); break;
      case 'keys': setSheet(settingsSheet('keyboard', 'Keyboard shortcuts')); break;
    }
    return true;
  }

  const hasDraft = !!draft.text.trim() || !!draft.files.length;
  function send(event?: MouseEvent, shortcut = false) {
    if (busy) return;
    const text = draft.text.trim();
    if (!draft.files.length && executeSlash(text, true)) return;
    const prompt = text.startsWith('//') ? text.slice(1) : text;
    if (!running && hasDraft) { void attempt(() => start(prompt)); return; }
    if (!running) return;
    if (!hasDraft) { void attempt(() => stop(false)); return; }
    if (shortcut) { void attempt(() => pushQueue(workspace.queueSupported === true ? 'follow_up' : 'steer', prompt)); return; }
    if (event) showMenu(event, [
      { label: 'Queue after this reply', icon: <Layers3 />, disabled: workspace.queueSupported !== true, run: () => void attempt(() => pushQueue('follow_up', prompt)) },
      { label: canSteer(draft.files) ? 'Steer this reply' : 'Steering unavailable with images or PDFs', icon: <ArrowUpRight />, disabled: !view?.run?.id || !canSteer(draft.files), run: () => void attempt(() => pushQueue('steer', prompt)) },
      { label: 'Interrupt and send', icon: <CornerDownLeft />, disabled: !!outbox?.items.length || !!outbox?.paused, run: () => void attempt(() => stop(true)) },
      { label: 'Stop without sending', icon: <X />, run: () => void attempt(() => stop(false)) },
    ]);
  }
  function replaceComposerMention(mention: Mention, value: string, browse = false) {
    const next = replaceMention(draft.text, mention, value, browse);
    if (vimComposer.current) vimComposer.current.replace(mention.from, mention.to, next.text.slice(mention.from, next.cursor));
    else {
      updateDraft({ text: next.text });
      requestAnimationFrame(() => { textarea.current?.focus(); textarea.current?.setSelectionRange(next.cursor, next.cursor); setMentionCursor(next.cursor); });
    }
  }
  function pickMention(choice: MentionChoice) {
    if (!activeMention) return;
    if (choice.kind === 'local') {
      fileMention.current = { key, mention: activeMention };
      setDismissedMention(mentionKey);
      fileInput.current?.click();
    } else if (choice.value) replaceComposerMention(activeMention, choice.value, choice.browse);
  }
  function mentionKeydown(event: KeyboardEvent) {
    if (!mentionOpen || event.isComposing || event.shiftKey || event.metaKey || event.ctrlKey || event.altKey) return false;
    if (event.key === 'Escape') {
      setDismissedMention(mentionKey);
      return !vimEnabled; // In Vim, let Escape switch to Normal mode as usual.
    }
    if (!mentionItems.length) return false;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      const delta = event.key === 'ArrowDown' ? 1 : -1;
      setMentionIndex((mentionSelected + delta + mentionItems.length) % mentionItems.length);
      return true;
    }
    if (event.key === 'Enter' || event.key === 'Tab') { pickMention(mentionItems[mentionSelected]); return true; }
    return false;
  }
  function submitComposer(explicit: boolean) {
    if (!hasDraft) return;
    if (running && !explicit) document.getElementById('composer-send')?.click();
    else send(undefined, true);
  }
  function handleInput(event: ReactKeyboardEvent<HTMLTextAreaElement>) {
    if (event.nativeEvent.isComposing) return;
    if (mentionKeydown(event.nativeEvent)) { event.preventDefault(); return; }
    if (event.key === 'Enter' && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      submitComposer(event.metaKey || event.ctrlKey);
    }
  }
  function windowAction(action: 'close' | 'quit' | 'minimize' | 'fullscreen' | 'show') {
    void invoke('desktop_window_action', { action }).catch(e => inform(messageOf(e), true));
  }
  function cyclePane(delta: number) {
    if (sheet || menu || !signedIn) return;
    const active = document.activeElement;
    const index = sidebarView.current?.contains(active) ? 0 : active?.closest('.composer') ? 2 : 1;
    const next = (index + delta + 3) % 3;
    if (next === 0) focusSidebar();
    else {
      setOverlay(false);
      if (next === 1) focusReading();
      else focusComposer(false);
    }
  }
  desktopAction.current = action => {
    if (action === 'minimize' || action === 'fullscreen' || (action === 'close' && isMac)) {
      windowAction(action);
      return;
    }
    if (exitRequest || managerBusy.current) return;
    if (action === 'close' || action === 'quit') {
      const hasLocalWork = managerDirty.current || (sheet !== null && dirtySheet.current === sheet) || (sheet?.type === 'settings' && connectionDirty.current) || savingEdit.current
        || !!systemPrompt.trim() || !!newGoal
        || Object.values(draftsRef.current).some(draft => draft.text.length || draft.files.length)
        || [...pendingFiles.current].some(read => read.connection === connectionRef.current);
      if (hasLocalWork) {
        setMenu(null);
        setExitRequest(action);
        windowAction('show');
      } else windowAction(action);
      return;
    }
    // Do not replace a prompt edit or interrupt a connection form while it submits.
    if (connecting || managerDirty.current || sheet?.type === 'text') return;
    if (action === 'next-pane' || action === 'previous-pane') { cyclePane(action === 'next-pane' ? 1 : -1); return; }
    if (action === 'insert-mode' || action === 'normal-mode') {
      if (!sheet && !menu) vimComposer.current?.setMode(action === 'insert-mode' ? 'insert' : 'normal');
      return;
    }
    // The menu bar can lag behind the window, so check again what these need.
    if (action === 'send' || action === 'stop' || action === 'plan' || action === 'tasks') {
      if (!signedIn || sheet) return;
      setMenu(null);
      if (action === 'tasks') setSheet({ type: 'tasks', title: 'Conversation tasks' });
      else if (busy) return;
      else if (action === 'plan') void attempt(() => togglePlan());
      else if (action === 'send') { if (hasDraft) send(undefined, true); }
      else if (running) void attempt(() => stop(false));
      return;
    }
    setMenu(null);
    switch (action) {
      case 'new': select(null, true); break;
      case 'open': setSheet({ type: 'search', title: 'Find conversation' }); break;
      case 'commands': setSheet({ type: 'commands', title: 'Commands' }); break;
      case 'settings': setSheet(settingsSheet()); break;
      case 'help': setSheet(settingsSheet('keyboard', 'Keyboard shortcuts')); break;
      case 'sidebar': toggleSidebar(); break;
      case 'back': navigate(-1); break;
      case 'forward': navigate(1); break;
      case 'refresh':
        if (connection) void workspace.refreshWorkspace();
        else setSheet(settingsSheet('connection', 'Connect to hey'));
        break;
    }
  };
  const menuReady = signedIn && !sheet && !exitRequest && !connecting;
  const canSend = menuReady && !busy && hasDraft;
  const canStop = menuReady && !busy && running && !!selected;
  const canPlan = menuReady && !busy;
  const canSetMode = menuReady && vimEnabled;
  useEffect(() => {
    if (!isMac) return;
    void invoke('desktop_menu_state', { enabled: {
      send: canSend, stop: canStop, plan: canPlan, tasks: menuReady, 'insert-mode': canSetMode, 'normal-mode': canSetMode,
    } }).catch(e => inform(messageOf(e), true));
  }, [canSend, canStop, canPlan, menuReady, canSetMode]);
  useEffect(() => {
    let active = true;
    const subscription = listen<DesktopAction>('hey-desktop-action', ({ payload }) => {
      if (active) desktopAction.current(payload);
    });
    void subscription.then(() => {
      if (active) return invoke('desktop_shortcuts_ready');
    }).catch(e => { if (active) inform(messageOf(e), true); });
    return () => { active = false; void subscription.then(unlisten => unlisten()).catch(() => {}); };
  }, []);
  useEffect(() => {
    function shortcuts(event: KeyboardEvent) {
      const editing = event.target instanceof Element && !!event.target.closest('input,textarea,select,[contenteditable],.vim-editor');
      if (overlay && event.key === 'Escape' && !editing && !sheet && !menu && !exitRequest && !event.defaultPrevented && !event.isComposing) {
        event.preventDefault(); setOverlay(false); focusReading(); return;
      }
      const action = desktopShortcut(event, isMac, editing);
      if (!action) return;
      event.preventDefault();
      if (!event.repeat) desktopAction.current(action);
    }
    function navigateVi(event: KeyboardEvent) {
      if (!vimEnabled || sheet || menu || exitRequest || event.defaultPrevented || event.isComposing || event.altKey || event.metaKey) return;
      if (event.target instanceof Element && event.target.closest('input,textarea,select,[contenteditable],.vim-editor')) return;
      const rail = sidebarView.current;
      const active = document.activeElement;
      const inRail = !!active && !!rail?.contains(active);
      if (event.key === '?' && !event.ctrlKey) { event.preventDefault(); setSheet(settingsSheet('keyboard', 'Keyboard shortcuts')); return; }
      const motion = vi.current.key(event.key, event.ctrlKey, inRail ? 'sidebar' : 'main');
      if (motion === 'pending') { event.preventDefault(); return; }
      const activate = !event.ctrlKey && event.key === 'o' && inRail;
      if (motion || activate) {
        if (inRail) {
          const entries = Array.from(rail?.querySelectorAll<HTMLButtonElement>('.thread-link') ?? []);
          const index = entries.indexOf(active as HTMLButtonElement);
          if (motion?.kind === 'right' || activate) {
            if (index >= 0) entries[index].click();
            setOverlay(false); focusReading();
          } else if (motion?.kind === 'left') { setOverlay(false); focusReading(); }
          else if (motion) {
            const next = motion.kind === 'first' ? 0 : motion.kind === 'last' ? entries.length - 1 : 'delta' in motion ? index + motion.delta * (motion.kind === 'half-page' ? 8 : 1) : index;
            entries[Math.min(entries.length - 1, Math.max(0, next))]?.focus();
          }
        } else if (motion?.kind === 'left') focusSidebar();
        else if (motion?.kind === 'right') focusComposer(false);
        else if (scroll.current && motion) {
          if (motion.kind === 'last') jumpToBottom();
          else if (motion.kind === 'first') scroll.current.scrollTo({ top: 0 });
          else if ('delta' in motion) scroll.current.scrollBy({ top: motion.delta * (motion.kind === 'half-page' ? scroll.current.clientHeight / 2 : 65) });
        }
        event.preventDefault(); return;
      }
      if (!event.ctrlKey && !event.shiftKey && event.key === 'i') { event.preventDefault(); focusComposer(); }
      if (!event.ctrlKey && event.key === '/' && !inRail) {
        event.preventDefault(); if (!draft.text) updateDraft({ text: '/' }); focusComposer();
      }
    }
    window.addEventListener('keydown', shortcuts);
    window.addEventListener('keydown', navigateVi);
    return () => { window.removeEventListener('keydown', shortcuts); window.removeEventListener('keydown', navigateVi); };
  });
  function toggleSidebar() { if (narrow) setOverlay(!overlay); else { setOverlay(false); setSidebar(!sidebar); } }

  const visible = threads.filter(t => !projectFilter || t.project === projectFilter);
  const recent = visible.filter(t => !t.archived);
  const archived = visible.filter(t => t.archived);
  const commandResults = baseCommands.filter(([cmd, description]) => `${cmd} ${description}`.toLowerCase().includes(quickText.toLowerCase()));
  const filteredThreads = threads.filter(t => `${t.title} ${t.id} ${t.project ?? ''}`.toLowerCase().includes(quickText.toLowerCase())).slice(0, 40);

  function pickerKeys(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.defaultPrevented || event.nativeEvent.isComposing || event.metaKey || event.altKey) return;
    const editing = event.target instanceof HTMLInputElement;
    const key = event.key;
    const down = key === 'ArrowDown' || vimEnabled && (event.ctrlKey && key === 'n' || !editing && !event.ctrlKey && key === 'j');
    const up = key === 'ArrowUp' || vimEnabled && (event.ctrlKey && key === 'p' || !editing && !event.ctrlKey && key === 'k');
    const buttons = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('.picker button:not(:disabled), [data-picker-action]:not([aria-disabled=true])'));
    if (!buttons.length) return;
    if (editing && key === 'Enter' && !event.ctrlKey) { event.preventDefault(); buttons[0].click(); return; }
    if (!down && !up) return;
    event.preventDefault();
    const index = buttons.indexOf(document.activeElement as HTMLButtonElement);
    if (index === 0 && up) event.currentTarget.querySelector('input')?.focus();
    else buttons[Math.min(buttons.length - 1, Math.max(0, index + (down ? 1 : -1)))]?.focus();
  }
  function renderThread(t: Thread) {
    const state = activity[t.id]?.status ?? t.status;
    return <div className={`thread-item ${selected === t.id ? 'selected' : ''}`} key={t.id} onContextMenu={event => showMenu(event, threadMenu(t), true)}>
      <button className="thread-link" title={t.title} aria-current={selected === t.id ? 'page' : undefined} onClick={() => select(t.id)} onKeyDown={event => {
        if (vimEnabled && event.key === 'Enter') { event.preventDefault(); select(t.id); focusReading(); }
        if (event.key === 'ContextMenu' || event.shiftKey && event.key === 'F10') { event.preventDefault(); setMenu({ anchor: event.currentTarget, items: threadMenu(t) }); }
      }}>
        <span className={`thread-status ${state}`} title={state}>{state === 'running' ? <LoaderCircle className="spin" /> : state === 'asking' ? <CircleAlert /> : state === 'unseen' ? <i /> : t.pinned ? <Pin /> : <MessageCircle />}</span><span className="thread-title">{t.title || t.id}</span></button>
      <button className="row-more icon-button" aria-label={`Actions for ${t.title}`} title="Conversation actions" onClick={event => showMenu(event, threadMenu(t))}><Ellipsis /></button>
    </div>;
  }

  function renderSheet(sh: Sheet) {
    const onDirty = (dirty: boolean) => { dirtySheet.current = dirty ? sh : null; };
    if (sh.type === 'settings') return <SettingsLayout section={sh.section} connecting={connecting}
      navigate={section => { if (!connecting && section !== sh.section) setSheet(settingsSheet(section)); }}
      connectionForm={<SettingsConnection initialUrl={stored('origin', defaultUrl)} defaultUrl={defaultUrl} connectedUrl={connection?.url} online={workspace.online}
        connect={(command, args) => void connect(command, args)} forget={() => void forgetConnection()} working={connecting} error={connectError} feedback={connectFeedback} prompt={devicePrompt}
        openVerification={url => { setConnectError(''); void invoke('open_link', { url }).catch(e => setConnectError(messageOf(e))); }}
        cancelSignIn={() => void invoke('cancel_workos').catch(e => setConnectError(messageOf(e)))} onDirty={markConnectionDirty} />}>
      {sh.section === 'appearance' && <AppearanceSettings mode={mode} onChange={setMode} diffLayout={diffLayout} onDiffLayout={setDiffLayout} />}
      {sh.section === 'notifications' && <NotificationSettings enabled={desktopNotifications} onChange={setDesktopNotifications} />}
      {sh.section === 'keyboard' && <KeyboardSettings isMac={isMac} vimEnabled={vimEnabled} onChange={setVimEnabled} />}
      {sh.section === 'models' && <ModelSettings connection={connection} model={model} models={workspace.models} onSelect={setModel} onKeyDown={pickerKeys}
        thinking={thinking} setThinking={setThinking} systemPrompt={systemPrompt} setSystemPrompt={setSystemPrompt} />}
    </SettingsLayout>;
    if (sh.type === 'tool') return <DiffLayoutContext.Provider value={diffLayout}><ToolDetail tools={sh.tools} focus={sh.focus} saved={rows.flatMap(row => row.parts ?? [])} live={view?.run && !view.run.end ? view.run.parts : []} /></DiffLayoutContext.Provider>;
    if (sh.type === 'data') return <><pre className="data-view">{JSON.stringify(sh.data, null, 2)}</pre><button className="pill" onClick={() => void attempt(async () => { await copy(JSON.stringify(sh.data, null, 2)); inform('Copied'); })}>Copy details</button></>;
    if (sh.type === 'text' || sh.type === 'confirm') return <EditSheet key={sh.title} sheet={sh} busy={busy} vimEnabled={vimEnabled} onDirty={onDirty} submit={(text) => void attempt(async () => {
      savingEdit.current = sh.type === 'text' && text !== (sh.initial ?? '');
      setSheet(null);
      try { if (sh.type === 'text') await sh.apply(text); else await sh.apply(); }
      catch (e) { setSheet(existing => existing ?? sh); throw e; }
      finally { savingEdit.current = false; }
    })} close={() => setSheet(null)} />;

    if (sh.type === 'project') return <ProjectsManager connection={connection} onStateChange={managerStateChanged} projectFilter={projectFilter} onFilterChange={name => {
      setProjectFilter(name); setSheet(null); setSidebar(true); setOverlay(innerWidth <= 760);
    }} onProjectsLoaded={projects => { if (connection) workspace.adoptProjects(connection, projects); }} onProjectUnregistered={name => setProjectFilter(current => current === name ? '' : current)} />;
    if (sh.type === 'memories') return <MemoriesManager connection={connection} onStateChange={managerStateChanged} />;
    if (sh.type === 'tasks') return <TasksPanel state={tasks.state} onRetry={tasks.retry} />;
    if (sh.type === 'tools') return connection && selected ? <ToolInventory connection={connection} id={selected} /> : <p className="muted">Open a conversation to see its tools and permissions.</p>;
    if (sh.type === 'model') return <SettingsModelPicker key="composer-model" model={model} models={workspace.models} onKeyDown={pickerKeys}
      onSelect={reference => { setModel(reference); setSheet(null); focusComposer(); }} />;
    if (sh.type === 'commands') return <div className="form" onKeyDown={pickerKeys}><input aria-label="Filter commands" autoFocus data-dialog-autofocus placeholder="Find a command…" value={quickText} onChange={event => setQuickText(event.target.value)} />
      <div className="picker">{commandResults.map(([cmd, about]) => <button key={cmd} onClick={() => { setSheet(null); executeSlash(cmd); }}><code>{cmd}</code><span>{about}</span></button>)}</div></div>;
    return <div className="form" onKeyDown={pickerKeys}><input aria-label="Search conversations" autoFocus data-dialog-autofocus value={quickText} placeholder="Search by title or project…" onChange={event => setQuickText(event.target.value)} />
      <div className="picker">{filteredThreads.map(t => <button key={t.id} onClick={() => select(t.id)}><MessageCircle size={16} /><span>{t.title}</span><small>{t.archived ? 'Archived' : t.project ?? ''}</small></button>)}{!filteredThreads.length && <p className="muted">No conversations found.</p>}</div></div>;
  }

  const composer = <div className={`composer glass ${drag ? 'drop-active' : ''}`} onDragOver={event => { event.preventDefault(); if (event.dataTransfer.types.includes('Files')) setDrag(true); }} onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDrag(false); }} onDrop={event => { event.preventDefault(); setDrag(false); void addFiles(event.dataTransfer.files); }}>
    {draft.files.length > 0 && <div className="attachments">{draft.files.map((file, i) => <AttachmentChip key={`${file.path}:${i}`} name={file.path} remove={() => updateDraft({ files: (draftsRef.current[key]?.files ?? []).filter(attachment => attachment !== file) })} />)}</div>}
    {vimEnabled ? <VimEditor key={key} ref={vimComposer} startInInsertMode={!selected} label="Message Hey" placeholder={running ? 'Send a follow-up…' : 'Message Hey…'} value={draft.text} onChange={text => updateDraft({ text })} onSend={submitComposer} onFiles={files => void addFiles(files)} onLeave={focusReading} onCursor={setMentionCursor} onModeChange={setComposerMode} onPickerKey={mentionKeydown} picker={picker} />
      : <textarea ref={textarea} aria-label="Message Hey" placeholder={running ? 'Send a follow-up…' : 'Message Hey…'} value={draft.text} onChange={event => { updateDraft({ text: event.target.value }); setMentionCursor(event.target.selectionStart); }} onSelect={event => setMentionCursor(event.currentTarget.selectionStart === event.currentTarget.selectionEnd ? event.currentTarget.selectionStart : null)} onBlur={() => setMentionCursor(null)} aria-autocomplete="list" aria-controls={picker?.id} aria-activedescendant={picker?.selectedId} onKeyDown={handleInput} onPaste={event => {
        if (event.clipboardData.files.length) { event.preventDefault(); void addFiles(event.clipboardData.files); }
      }} />}
    <div className="composer-bar">
      <input type="file" hidden multiple ref={fileInput} onChange={event => {
        const files = Array.from(event.target.files ?? []);
        const picked = fileMention.current;
        fileMention.current = null;
        if (files.length && picked?.key === key && draft.text.slice(picked.mention.from, picked.mention.to) === picked.mention.raw) {
          void addFiles(files, picked.mention);
        } else if (files.length) void addFiles(files);
        event.target.value = '';
      }} />
      <IconButton label="Attach files" onClick={() => { fileMention.current = null; fileInput.current?.click(); }}><Plus /></IconButton>
      <button className="model-button" onClick={() => setSheet({ type: 'model', title: 'Choose a model' })} title="Choose model"><span>{model || 'Model'}</span><SlidersHorizontal size={13} /></button>
      {currentPlan && <button className="mode-badge" onClick={() => void attempt(() => togglePlan(false))}>Plan mode</button>}
      {currentGoal && <button className="mode-badge" onClick={() => setGoal()} title={currentGoal}>Goal</button>}
      <span className="composer-spacer" />
      {view?.run?.tokens && <small className="context-count" title="Context tokens">{new Intl.NumberFormat(undefined, { notation: 'compact' }).format(view.run.tokens)} tokens</small>}
      {vimEnabled && <VimModeBadge mode={composerMode} />}
      <button id="composer-send" className={`send ${running && !hasDraft ? 'stop' : ''}`} type="button" disabled={busy || (!running && !hasDraft)} aria-label={running ? hasDraft ? 'Follow-up actions' : 'Stop response' : 'Send message'} title={running ? hasDraft ? 'Queue, steer, or interrupt' : 'Stop response' : 'Send message'} onClick={event => send(event)}><QueueIcon sending={busy} running={running} hasDraft={hasDraft} /></button>
    </div>
    {mentionOpen && <div className="mention-picker frosted"><div className="mention-heading">Mention or attach <span>↑ ↓ · Enter</span></div>
      <div id={picker?.id} role="listbox" aria-label="Mention suggestions" className="mention-list">
        {mentionItems.map((item, index) => <button type="button" role="option" id={mentionOption(index)} aria-selected={index === mentionSelected} key={item.value ?? item.kind} tabIndex={-1}
          onPointerDown={event => event.preventDefault()} onClick={() => pickMention(item)}>
          {item.kind === 'local' ? <Plus /> : item.kind === 'thread' ? <MessageCircle /> : item.kind === 'skill' ? <Layers3 /> : <FileText />}
          <span>{item.label}<small>{item.detail}</small></span><i>{item.kind === 'local' ? 'File' : item.kind}</i>
        </button>)}
      </div>
      {(!known || !mentionItems.length || known.unavailable) && <div className="mention-heading" role="status">{!known ? 'Looking up host skills and shared files…' : !mentionItems.length ? 'No matching mentions' : 'Some host suggestions are unavailable'}</div>}
    </div>}
    {!mentionOpen && draft.text.startsWith('/') && !/\s/.test(draft.text) && draft.text.length <= 12 && <div className="slash-results frosted" aria-label="Slash commands">{baseCommands.filter(([name]) => name.startsWith(draft.text)).slice(0, 6).map(([name, desc]) => <button key={name} onClick={() => executeSlash(name, true)}><code>{name}</code><span>{desc}</span></button>)}</div>}
  </div>;

  return <div className={`workspace ${isMac ? 'mac' : 'native'} ${sidebar ? 'dock-open' : 'dock-closed'} ${overlay ? 'overlay-open' : ''} ${resizingRail ? 'resizing-rail' : ''}`} style={{ '--rail-width': `${railWidth}px` } as CSSProperties}>
    <div className="window-drag" data-tauri-drag-region />
    {overlay && <button className="sidebar-scrim" aria-label="Dismiss sidebar" onClick={() => setOverlay(false)} />}
    <button className={`icon-button sidebar-toggle ${docked ? '' : 'glass'}`} type="button" aria-controls="hey-sidebar" aria-expanded={docked || overlay} aria-label={docked || overlay ? 'Hide sidebar' : 'Show sidebar'} title={`${docked || overlay ? 'Hide' : 'Show'} sidebar (${mod}B)`} onClick={toggleSidebar}>
      {docked || overlay ? <PanelLeftClose /> : <PanelLeftOpen />}
    </button>
    <div className="sidebar-dock">
      <aside ref={sidebarView} id="hey-sidebar" className="sidebar" aria-label="Conversations" inert={!docked && !overlay}>
        <div className="sidebar-top" data-tauri-drag-region />
        <div className="sidebar-content">
          <button className={`sidebar-action ${!selected ? 'selected' : ''}`} onClick={() => select(null, true)}><SquarePen size={17} /> New conversation <kbd>{mod}N</kbd></button>
          <button className="sidebar-action" onClick={() => setSheet({ type: 'search', title: 'Find conversation' })}><Search size={17} /> Search <kbd>{mod}K</kbd></button>
          <button className={`sidebar-action secondary ${projectFilter ? 'selected' : ''}`} onClick={() => setSheet({ type: 'project', title: 'Host projects' })}><Folder size={17} /><span>{projectFilter || 'Projects'}</span></button>
          <button className="sidebar-action secondary" onClick={() => setSheet({ type: 'memories', title: 'Host memories' })}><Brain size={17} /><span>Memories</span></button>
          <div className="rail-separator" />
          <div className="thread-scroll">
            {recent.some(t => t.pinned) && <section><h2>Pinned</h2>{recent.filter(t => t.pinned).map(renderThread)}</section>}
            <section><h2>Recent</h2>{recent.filter(t => !t.pinned).map(renderThread)}{!recent.length && <p className="empty-rail">{!connection ? 'Connect to see your conversations.' : !workspace.listLoaded ? 'Conversation list not loaded.' : 'No recent conversations.'}</p>}</section>
            <section className="archive-section"><h2><button className="sidebar-action archive-toggle" aria-expanded={archiveOpen} aria-controls="archived-threads" onClick={() => setArchiveOpen(open => !open)}><Archive size={16} />Archived <span aria-hidden="true">{archived.length || ''}</span></button></h2>
              <div id="archived-threads" hidden={!archiveOpen}>{archived.map(renderThread)}{!archived.length && <p className="empty-rail">No archived conversations.</p>}</div>
            </section>
          </div>
        </div>
        <footer className="sidebar-footer">
          <button className="sidebar-action status-button" onClick={() => { setConnectError(''); setSheet(settingsSheet('connection', 'Connection settings')); }}><i className={workspace.online ? 'online' : connection ? 'reconnecting' : ''} /> <span>{connection ? new URL(connection.url).hostname : 'Disconnected'}</span></button>
          <IconButton label="Settings" onClick={() => setSheet(settingsSheet())}><Settings /></IconButton></footer>
      </aside>
    </div>
    {docked && <div className="rail-grip" role="separator" aria-label="Resize sidebar" aria-orientation="vertical" aria-valuemin={190} aria-valuemax={310} aria-valuenow={railWidth} tabIndex={0}
      onPointerDown={event => { if (event.button !== 0) return; event.currentTarget.setPointerCapture(event.pointerId); setResizingRail(true); }}
      onPointerMove={event => { if (event.currentTarget.hasPointerCapture(event.pointerId)) setRailWidth(clampRail(event.clientX)); }}
      onLostPointerCapture={() => setResizingRail(false)}
      onDoubleClick={() => setRailWidth(defaultRailWidth)}
      onKeyDown={event => {
        if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) return;
        event.preventDefault();
        setRailWidth(clampRail(event.key === 'Home' ? 190 : event.key === 'End' ? 310 : railWidth + (event.key === 'ArrowLeft' ? -10 : 10)));
      }}><span /></div>}
    <main className="main-pane" ref={mainPane} tabIndex={-1}>
      {!isMac && <div className="top-edge" aria-hidden="true" />}
      <header ref={toolbar} className="toolbar" data-underlap={isMac && selected && toolbarUnderlap ? 'true' : undefined} data-tauri-drag-region>
        <div className="history-arrows glass"><IconButton label="Back" disabled={navigation.index === 0} onClick={() => navigate(-1)}><ArrowLeft /></IconButton><IconButton label="Forward" disabled={navigation.index >= navigation.list.length - 1} onClick={() => navigate(1)}><ArrowRight /></IconButton></div>
        <div className="toolbar-title" data-tauri-drag-region>{selected ? thread?.title ?? 'Conversation' : 'Hey'}</div>
        <span className="toolbar-fill" data-tauri-drag-region />
        {selected && <IconButton label="Conversation tasks" className="glass" onClick={event => { event.currentTarget.focus({ preventScroll: true }); setSheet({ type: 'tasks', title: 'Conversation tasks' }); }}><ClipboardList /></IconButton>}
        {selected && running && workspace.online && <span className="running-indicator"><i /> <span>{view?.run?.status ?? 'Working'}</span></span>}
        {connection && <RefreshWorkspaceButton pending={workspace.refreshState === 'pending'} shortcut={`${mod}R`} onRefresh={() => void workspace.refreshWorkspace()} />}
        <SettingsButton expanded={!!menu && !!menu.anchor?.matches('[data-conversation-options]')} open={event => { if (menu?.anchor === event.currentTarget) { setMenu(null); return; } setMenu({ anchor: event.currentTarget, align: 'end', items: [
          { label: currentPlan ? 'Leave plan mode' : 'Enter plan mode', icon: <Layers3 />, run: () => void attempt(() => togglePlan()) },
          { label: 'Set conversation goal…', icon: <Pencil />, run: () => setGoal() },
          { label: 'Edit latest prompt…', icon: <Pencil />, disabled: !selected, run: () => void attempt(() => editLatest()) },
          { label: 'Tools and permissions', icon: <Terminal />, disabled: !selected, run: () => setSheet({ type: 'tools', title: 'Tools and permissions' }) },
          { label: 'Commands', icon: <MenuIcon />, run: () => setSheet({ type: 'commands', title: 'Commands' }) },
          { label: 'Settings…', icon: <Settings />, run: () => setSheet(settingsSheet()) },
          ...(thread ? threadMenu(thread) : []),
        ] }); }} />
      </header>
      {connection && <ConnectionStatus link={workspace.link} offline={offline} refresh={workspace.refreshState}
        onSettings={() => { setConnectError(''); setSheet(settingsSheet('connection', 'Connection settings')); }} />}
      {!signedIn ? <div className="welcome disconnected" data-testid="connection-status" data-connection-state={connecting ? 'connecting' : 'disconnected'}>
        <h1>{connecting ? 'Connecting…' : 'Not connected'}</h1>
        {offline && <p>Network appears offline.</p>}
        {!connecting && <button className="pill primary" onClick={() => { setConnectError(''); setSheet(settingsSheet('connection', 'Connect to hey')); }}>Connect to hey <ArrowUpRight size={16} /></button>}
      </div>
      : !selected ? <div className="welcome"><h1>New conversation</h1><div className="welcome-composer">{composer}</div></div>
      : <><div className="transcript-scroll" ref={scroll} tabIndex={0} aria-label="Conversation transcript" onScroll={event => updateScroll(event.currentTarget)}>
        <div className="transcript" ref={transcript}>
          {workspace.problem && <div className="error inline-error" role="status">{workspace.problem} Use Refresh to try again.</div>}
          {workspace.loading && !view && <div className="loading"><LoaderCircle className="spin" size={19} /> Opening conversation…</div>}
          {!!historyStart && <div key={selected} className="older" ref={historyBoundary} data-before={historyStart}>
            {paging && <span className="loading" role="status"><LoaderCircle className="spin" size={16} /> Loading older messages…</span>}
            {historyError && <div className="error inline-error" role="status">{historyError}<button className="pill" onClick={() => void loadMore()}>Retry older messages</button></div>}
          </div>}
          {view && !rows.length && !view.run && !workspace.loading && <div className="loading">No messages in this conversation yet.</div>}
          {rows.map(row => <Message key={row.key} row={row} inspect={inspect} onEdit={row.role === 'user' ? () => editMessage(row) : undefined} onFork={row.role === 'assistant' ? () => void attempt(() => fork(selected, row.index)) : undefined} />)}
          {view?.run && <><Message row={{ key: 'live-user', role: 'user', index: -1, text: view.run.prompt }} inspect={inspect} onEdit={() => void attempt(() => editLatest())} />
            <div className="message assistant live"><ReplyParts parts={view.run.parts} inspect={inspect} live={!view.run.end} />{!view.run.end && <div className="live-status">{workspace.online ? <><LoaderCircle size={14} className="spin" />{view.run.status}</> : 'Run status may be out of date.'}</div>}</div>
            {Object.entries(view.run.approvals).map(([id, ask]) => <ApprovalCard key={id} ask={ask} busy={busy} answer={decision => void attempt(async () => {
              const run = view.run?.id;
              if (!run) throw new Error('Wait for the connection to identify this run.');
              await api('POST', threadPath(selected, `/runs/${run}/approvals/${id}`), decision);
            })} />)}
          </>}
          {view?.notice && <div className="notice" role="status">{view.notice}</div>}
        </div>
      </div>
      <div className="composer-dock"><div className="dock-inner">
        {jump && <BottomJump onClick={jumpToBottom} />}
        {outbox && (outbox.paused || outbox.items.length > 0) && <div className="outbox frosted"><div className="outbox-header"><Layers3 size={15} /> <strong>{outbox.paused ? 'Queue paused' : 'Queued messages'}</strong>{outbox.paused && <button className="pill" onClick={() => void attempt(async () => { await api('PUT', threadPath(selected, '/outbox/pause'), false); await workspace.reloadQueue(); })}>Resume</button>}</div>
          {outbox.items.map(item => <div className="outbox-row" key={item.id}><span>{item.kind === 'steer' ? 'Steer' : 'Follow-up'}</span><div title={item.prompt}>{item.prompt}</div>{item.state !== 'pending' && <small>{item.state === 'claimed' ? 'sending' : item.state.replaceAll('_', ' ')}</small>}
            {item.state !== 'claimed' && <><IconButton label="Return to composer" disabled={hasDraft || busy} onClick={() => void attempt(async () => { await api('DELETE', threadPath(selected, `/outbox/${item.id}`)); updateDraft({ text: item.prompt, files: queuedFiles.current.get(item.id) ?? [] }, selected); queuedFiles.current.delete(item.id); await workspace.reloadQueue(); focusComposer(); })}><Pencil /></IconButton>
              <IconButton label="Remove from queue" disabled={busy} onClick={() => void attempt(async () => { await api('DELETE', threadPath(selected, `/outbox/${item.id}`)); await workspace.reloadQueue(); })}><X /></IconButton></>}
          </div>)}
        </div>}
        {composer}
      </div></div></>}
    </main>
    {menu && <Menu popup={menu} close={() => setMenu(null)} vimEnabled={vimEnabled} />}
    {sheet && <Dialog title={sheet.title} review={sheet.type === 'tool' || sheet.type === 'data'} close={() => { if (!connecting && !managerBusy.current && !managerDirty.current) setSheet(null); }}>{renderSheet(sheet)}</Dialog>}
    {exitRequest && <Dialog title={exitRequest === 'quit' ? 'Quit Hey?' : 'Close Hey?'} close={() => setExitRequest(null)}>
      <p>Unsaved work in this window will be lost.</p>
      <div className="dialog-buttons"><button type="button" className="pill" data-dialog-autofocus onClick={() => setExitRequest(null)}>Cancel</button>
        <button type="button" className="pill destructive" onClick={() => { setExitRequest(null); windowAction(exitRequest); }}>{exitRequest === 'quit' ? 'Quit Anyway' : 'Close Anyway'}</button></div>
    </Dialog>}
    {toast && <div className={`toast frosted ${toast.error ? 'danger' : ''}`} role={toast.error ? 'alert' : 'status'}>{toast.text}<IconButton label="Dismiss notification" onClick={() => setToast(null)}><X /></IconButton></div>}
  </div>;
}

function VimModeBadge({ mode }: { mode: string }) {
  return <span className="vim-mode-badge" role="status" aria-label="Vim mode" title="Vim mode">{mode[0].toUpperCase() + mode.slice(1)}</span>;
}

function EditSheet({ sheet, busy, submit, close, vimEnabled, onDirty }: { sheet: Extract<Sheet, { type: 'text' | 'confirm' }>; busy: boolean; submit: (value: string) => void; close: () => void; vimEnabled: boolean; onDirty: (dirty: boolean) => void }) {
  const initial = sheet.type === 'text' ? sheet.initial ?? '' : '';
  const [value, setValue] = useState(initial);
  const [vimMode, setVimMode] = useState('normal');
  useLayoutEffect(() => { onDirty(sheet.type === 'text' && value !== initial); });
  const onSubmit = (event: FormEvent) => { event.preventDefault(); submit(value); };
  return <form className="form" onSubmit={onSubmit}>
    {sheet.help && <p className="muted">{sheet.help}</p>}
    {sheet.type === 'text' && (sheet.multiline ? (vimEnabled ? <VimEditor autoFocus label={sheet.title} placeholder={sheet.placeholder} value={value} onChange={setValue} onLeave={close} onModeChange={setVimMode} /> : <textarea autoFocus data-dialog-autofocus aria-label={sheet.title} placeholder={sheet.placeholder} value={value} onChange={event => setValue(event.target.value)} rows={5} />) : <input autoFocus data-dialog-autofocus aria-label={sheet.title} placeholder={sheet.placeholder} value={value} onChange={event => setValue(event.target.value)} />)}
    <div className="dialog-buttons">{vimEnabled && sheet.type === 'text' && sheet.multiline && <VimModeBadge mode={vimMode} />}<button type="button" className="pill" onClick={close}>Cancel</button><button type="submit" className={`pill ${sheet.type === 'confirm' && sheet.danger ? 'destructive' : 'primary'}`} disabled={busy}>{sheet.type === 'confirm' ? sheet.label : 'Save'}</button></div>
  </form>;
}

trackFocusRing();
createRoot(document.getElementById('root')!).render(<App />);