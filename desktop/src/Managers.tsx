import { ChevronDown, Folder, Plus } from 'lucide-react';
import { useCallback, useId, useLayoutEffect, useRef, useState } from 'react';
import type { FormEvent, KeyboardEvent, ReactNode } from 'react';
import { messageOf } from './protocol';
import type { Connection, Project } from './protocol';
import {
  changeMemory, filterMemories, filterProjects, loadMemories, loadProjects,
  managerConnectionKey, projectCanUnregister, projectLocations, unregisterProject,
} from './ManagersApi';
import type { RegisteredProjects } from './ManagersApi';
import './Managers.css';

// Data and pending responses belong to this mounted connection scope. Always
// reread after a mutation: the host normalizes, deduplicates, and can learn
// memories independently of this window.
function useManagerList<T>(load: () => Promise<T>, onLoaded?: (items: T) => void) {
  const [list, setList] = useState<{ items?: T; loading: boolean; error?: string }>({ loading: true });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const lifetime = useRef(0);
  const requested = useRef(0);
  const locked = useRef(false);
  const loaded = useRef(onLoaded);
  useLayoutEffect(() => { loaded.current = onLoaded; }, [onLoaded]);
  const reload = useCallback(async () => {
    const scope = lifetime.current;
    const request = ++requested.current;
    setList({ loading: true });
    let items: T;
    try {
      items = await load();
    } catch (failure) {
      if (request === requested.current && lifetime.current === scope) {
        setList({ loading: false, error: messageOf(failure) });
      }
      return;
    }
    if (request === requested.current && lifetime.current === scope) {
      setList({ items, loading: false });
      loaded.current?.(items);
    }
  }, [load]);
  useLayoutEffect(() => {
    void reload();
    return () => { lifetime.current++; };
  }, [reload]);

  async function mutate(run: () => Promise<void>, success: string, finished: () => void) {
    if (locked.current) return;
    const scope = lifetime.current;
    locked.current = true;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      await run();
    } catch (failure) {
      if (lifetime.current === scope) setError(messageOf(failure));
      return;
    } finally {
      locked.current = false;
      if (lifetime.current === scope) setBusy(false);
    }
    if (lifetime.current !== scope) return;
    setNotice(success);
    finished();
    void reload();
  }
  function clearFeedback() {
    setError('');
    setNotice('');
  }
  return { list, busy, error, notice, reload, mutate, clearFeedback };
}

function useManagerState(notify: MemoriesManagerProps['onStateChange'], busy: boolean, dirty = false) {
  useLayoutEffect(() => {
    notify?.(busy, dirty);
    return () => notify?.(false, false);
  }, [notify, busy, dirty]);
}

// Editors and confirmations take the place of the list (no nested modal).
// Return focus to the invoking control, or to search if the row disappeared.
function useManagerFocus(active: boolean) {
  const trigger = useRef<HTMLElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const wasActive = useRef(false);
  useLayoutEffect(() => {
    if (wasActive.current && !active) {
      const target = trigger.current;
      if (target?.isConnected && !target.matches(':disabled')) target.focus();
      if (!target || document.activeElement !== target) search.current?.focus();
    }
    wasActive.current = active;
  }, [active]);
  return { trigger, search };
}

function ListStatus({ loading, error, label, reload }: { loading: boolean; error?: string; label: string; reload: () => void }) {
  if (loading) return <p className="manager-status" role="status">Loading {label}…</p>;
  if (error !== undefined) return <>
    <p className="manager-error" role="alert">Couldn’t load {label}. {error}</p>
    <button type="button" className="pill" onClick={reload}>Retry</button>
  </>;
  return null;
}

function actionKeys(cancel: () => void, busy: boolean) {
  return (event: KeyboardEvent) => {
    if (event.key !== 'Escape' || event.nativeEvent.isComposing) return;
    event.preventDefault();
    event.stopPropagation();
    if (!busy) cancel();
  };
}

function ActionPane({ title, children, busy, disabled, error, confirm, destructive, cancel, submit }: {
  title: string; children: ReactNode; busy: boolean; disabled?: boolean; error: string;
  confirm: string; destructive?: boolean; cancel: () => void; submit: () => void;
}) {
  const id = useId();
  return <form className="manager-action" aria-labelledby={id} onKeyDown={actionKeys(cancel, busy)}
    onSubmit={(event: FormEvent) => { event.preventDefault(); if (!busy && !disabled) submit(); }}>
    <h3 id={id}>{title}</h3>
    {children}
    {error && <p className="manager-error" role="alert">{error}</p>}
    {busy && <p className="manager-status" role="status">{destructive ? 'Removing…' : 'Saving…'}</p>}
    <div className="manager-actions manager-actions-end">
      <button type="button" className="pill" autoFocus={destructive} disabled={busy} onClick={cancel}>Cancel</button>
      <button type="submit" className={`pill ${destructive ? 'destructive' : 'primary'}`} disabled={busy || disabled}>{confirm}</button>
    </div>
  </form>;
}

export interface MemoriesManagerProps {
  connection: Connection | null;
  onStateChange?: (busy: boolean, dirty: boolean) => void;
}

export function MemoriesManager({ connection, onStateChange }: MemoriesManagerProps) {
  return connection ? <MemoriesView key={managerConnectionKey(connection)} onStateChange={onStateChange} />
    : <p className="manager-status">Connect to a hey server to manage its memories.</p>;
}

type MemoryAction = { kind: 'add' } | { kind: 'edit' | 'forget'; original: string };

function MemoriesView({ onStateChange }: Pick<MemoriesManagerProps, 'onStateChange'>) {
  const { list, busy, error, notice, reload, mutate, clearFeedback } = useManagerList(loadMemories);
  const [query, setQuery] = useState('');
  const [action, setAction] = useState<MemoryAction>();
  const [text, setText] = useState('');
  const [expanded, setExpanded] = useState<string>();
  const { trigger, search } = useManagerFocus(!!action);
  const storageHint = useId();
  const shown = filterMemories(list.items ?? [], query);
  const dirty = action?.kind === 'add' ? !!text : action?.kind === 'edit' && text !== action.original;
  useManagerState(onStateChange, busy, dirty);

  function open(next: MemoryAction, source: HTMLElement) {
    trigger.current = source;
    clearFeedback();
    setText(next.kind === 'edit' ? next.original : '');
    setAction(next);
  }
  function close() {
    clearFeedback();
    setAction(undefined);
    setText('');
  }
  function submit() {
    if (!action) return;
    let run: () => Promise<void>;
    let success: string;
    if (action.kind === 'forget') {
      run = () => changeMemory({ kind: 'forget', original: action.original });
      success = 'Memory forgotten.';
    } else if (action.kind === 'edit') {
      run = () => changeMemory({ kind: 'edit', original: action.original, text });
      success = 'Memory updated.';
    } else {
      run = () => changeMemory({ kind: 'add', text });
      success = 'Memory added.';
    }
    void mutate(run, success, () => { setAction(undefined); setText(''); setExpanded(undefined); });
  }

  return <div className="manager">
    {action && (action.kind === 'forget' ?
      <ActionPane title="Forget this memory?" destructive confirm="Forget memory" busy={busy} error={error} cancel={close} submit={submit}>
        <p>Hey will no longer use this saved memory in future conversations.</p>
        <p className="manager-preview">{action.original}</p>
      </ActionPane> :
      <ActionPane title={action.kind === 'edit' ? 'Edit memory' : 'Add memory'} confirm={action.kind === 'edit' ? 'Save changes' : 'Add memory'}
        busy={busy} disabled={!text.trim() || (action.kind === 'edit' && text.trim() === action.original)} error={error} cancel={close} submit={submit}>
        <label className="manager-field">Memory text
          <textarea autoFocus value={text} readOnly={busy} onChange={event => setText(event.target.value)} rows={4} required aria-describedby={storageHint} />
        </label>
        <p id={storageHint} className="manager-description">Line breaks are saved as spaces.</p>
      </ActionPane>)}
    <div hidden={!!action}>
      <div className="manager-browse">
        <div className="manager-toolbar">
          <input ref={search} data-dialog-autofocus type="search" value={query} onChange={event => setQuery(event.target.value)}
            aria-label="Search memories" placeholder="Search memories…" />
          <button type="button" className="pill primary" disabled={list.loading} onClick={event => open({ kind: 'add' }, event.currentTarget)}><Plus size={16} aria-hidden="true" />Add memory</button>
        </div>
        {notice && <p className="manager-notice" role="status">{notice}</p>}
        <ListStatus loading={list.loading} error={list.error} label="memories" reload={() => { search.current?.focus(); void reload(); }} />
        {list.items && (shown.length ? <ul className="manager-list" aria-label="Saved memories">
          {shown.map(memory => <MemoryRow key={memory} memory={memory} open={open} expanded={expanded === memory} toggle={() => setExpanded(current => current === memory ? undefined : memory)} />)}
        </ul> : <p className="manager-status" role="status">{list.items.length ? 'No memories match your search.' : 'No memories are saved on this server yet.'}</p>)}
      </div>
    </div>
  </div>;
}

function MemoryRow({ memory, open, expanded, toggle }: { memory: string; expanded: boolean; toggle: () => void; open: (action: MemoryAction, source: HTMLElement) => void }) {
  const id = useId();
  return <li className="manager-row manager-memory">
    <button className="memory-disclosure" type="button" aria-expanded={expanded} aria-controls={`${id}-actions`} onClick={toggle}>
      <span id={id}>{memory}</span><ChevronDown size={16} aria-hidden="true" />
    </button>
    <div id={`${id}-actions`} className="manager-actions" hidden={!expanded}>
      <button type="button" className="pill" aria-label="Edit memory" aria-describedby={id} onClick={event => open({ kind: 'edit', original: memory }, event.currentTarget)}>Edit</button>
      <button type="button" className="pill manager-danger" aria-label="Forget memory" aria-describedby={id} onClick={event => open({ kind: 'forget', original: memory }, event.currentTarget)}>Forget…</button>
    </div>
  </li>;
}

export interface ProjectsManagerProps {
  connection: Connection | null;
  /** The current conversation filter; an empty string means all projects. */
  projectFilter: string;
  onStateChange?: MemoriesManagerProps['onStateChange'];
  onFilterChange: (name: string) => void;
  /** Can refresh the workspace's copy of the registry without reconnecting. */
  onProjectsLoaded?: (projects: RegisteredProjects) => void;
  /** Can clear a removed project's filter immediately, even if refresh fails. */
  onProjectUnregistered?: (name: string) => void;
}

export function ProjectsManager({ connection, ...props }: ProjectsManagerProps) {
  return connection ? <ProjectsView key={managerConnectionKey(connection)} {...props} />
    : <p className="manager-status">Connect to a hey server to manage its projects.</p>;
}

function ProjectsView({ projectFilter, onFilterChange, onProjectsLoaded, onProjectUnregistered, onStateChange }: Omit<ProjectsManagerProps, 'connection'>) {
  const { list, busy, error, notice, reload, mutate, clearFeedback } = useManagerList(loadProjects, onProjectsLoaded);
  const [query, setQuery] = useState('');
  const [expanded, setExpanded] = useState<string>();
  const [confirm, setConfirm] = useState<string>();
  const { trigger, search } = useManagerFocus(confirm !== undefined);
  const shown = filterProjects(list.items ?? {}, query);
  useManagerState(onStateChange, busy);

  function close() {
    clearFeedback();
    setConfirm(undefined);
  }

  return <div className="manager">
    {confirm !== undefined && <ActionPane title="Unregister this project?" destructive confirm="Unregister project" busy={busy} error={error}
      cancel={close} submit={() => void mutate(() => unregisterProject(confirm), `Unregistered ${confirm}.`, () => {
        trigger.current = null;
        setExpanded(undefined);
        setConfirm(undefined);
        onProjectUnregistered?.(confirm);
      })}>
      <p><strong>{confirm}</strong> and its saved locations and settings will be removed from this server’s registry. This won’t delete any files or conversations.</p>
    </ActionPane>}
    <div hidden={confirm !== undefined}>
      <div className="manager-browse">
        <p className="manager-description">Choose a project to filter your conversations.</p>
        <div className="manager-toolbar">
          <input ref={search} data-dialog-autofocus type="search" value={query} onChange={event => setQuery(event.target.value)}
            aria-label="Search projects" placeholder="Search by project, machine, or path…" />
          <button type="button" className="pill" disabled={list.loading} onClick={() => { search.current?.focus(); clearFeedback(); void reload(); }}>Refresh</button>
          <button type="button" className="pill" aria-current={!projectFilter ? 'true' : undefined} onClick={() => onFilterChange('')}>All projects</button>
        </div>
        {notice && <p className="manager-notice" role="status">{notice}</p>}
        <ListStatus loading={list.loading} error={list.error} label="projects" reload={() => { search.current?.focus(); void reload(); }} />
        {list.items && (shown.length ? <ul className="manager-list" aria-label="Registered projects">
          {shown.map(([name, project]) => <ProjectRow key={name} name={name} project={project}
            current={projectFilter === name} expanded={expanded === name} select={() => onFilterChange(name)}
            toggle={() => setExpanded(open => open === name ? undefined : name)}
            unregister={source => { trigger.current = source; clearFeedback(); setConfirm(name); }} />)}
        </ul> : <p className="manager-status" role="status">{Object.keys(list.items).length ? 'No projects match your search.' : 'No projects are registered on this server.'}</p>)}
      </div>
    </div>
  </div>;
}

interface ProjectDetailsProps {
  name: string;
  project: Project;
  unregister: (source: HTMLElement) => void;
}

function ProjectRow({ name, project, current, expanded, select, toggle, unregister }: ProjectDetailsProps & {
  current: boolean; expanded: boolean; select: () => void; toggle: () => void;
}) {
  const details = useId();
  return <li className="manager-row manager-project">
    <div className="manager-project-summary">
      <h3><Folder size={17} aria-hidden="true" /><span>{name}</span></h3>
      <div className="manager-actions">
        <button type="button" className="pill" aria-label={`Show conversations for ${name}`} aria-current={current ? 'true' : undefined} onClick={select}>Show conversations</button>
        <button type="button" className="pill manager-project-toggle" aria-label={`Details for ${name}`} aria-expanded={expanded}
          aria-controls={details} onClick={toggle}>Details <ChevronDown size={14} aria-hidden="true" /></button>
      </div>
    </div>
    <div id={details} hidden={!expanded}>
      {expanded && <ProjectDetails name={name} project={project} unregister={unregister} />}
    </div>
  </li>;
}

function ProjectDetails({ name, project, unregister }: ProjectDetailsProps) {
  const locations = projectLocations(project);
  const branch = typeof project.branch === 'string' ? project.branch : '';
  const hostCopy = project.host_copy === 'granted' ? 'Allowed' : project.host_copy === 'never' ? 'Not allowed'
    : project.host_copy === 'unasked' ? 'Not set' : '';
  return <div className="manager-project-details">
    <div className="manager-project-section">
      <h4>Saved locations</h4>
      {locations.length ? <dl className="manager-locations">
        {locations.map(([machine, path]) => <div key={machine}><dt>{machine}</dt><dd>{path}</dd></div>)}
      </dl> : <p className="manager-description">No saved locations.</p>}
    </div>
    {(branch || hostCopy) && <div className="manager-project-section">
      <h4>Registry settings</h4>
      <dl className="manager-project-metadata">
        {branch && <div><dt>Git branch</dt><dd>{branch}</dd></div>}
        {hostCopy && <div><dt>Host copy</dt><dd>{hostCopy}</dd></div>}
      </dl>
    </div>}
    {projectCanUnregister(name) && <div className="manager-actions">
      <button type="button" className="pill manager-danger" aria-label={`Unregister ${name}`} onClick={event => unregister(event.currentTarget)}>Unregister…</button>
    </div>}
  </div>;
}
