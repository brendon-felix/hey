import { type ReactNode, useLayoutEffect, useRef } from 'react';
import { Bell, Cpu, Keyboard, Monitor, Plug } from 'lucide-react';
import './Settings.css';

export type SettingsSection = 'appearance' | 'notifications' | 'keyboard' | 'connection' | 'models';
export type AppearanceMode = 'system' | 'light' | 'dark';

const groups = [
  { id: 'device', label: 'This device', items: [
    { id: 'appearance', label: 'Appearance', icon: Monitor },
    { id: 'notifications', label: 'Notifications', icon: Bell },
    { id: 'keyboard', label: 'Keyboard shortcuts', icon: Keyboard },
  ] },
  { id: 'host', label: 'Hey host', items: [
    { id: 'connection', label: 'Connection settings', icon: Plug },
    { id: 'models', label: 'Model & reasoning', icon: Cpu },
  ] },
] as const;

const descriptions: Record<SettingsSection, string> = {
  appearance: 'Choose how Hey looks on this device.',
  notifications: 'Manage desktop alerts on this device.',
  keyboard: 'Configure editing and look up shortcuts for this device.',
  connection: 'Choose which Hey host this window uses and how you sign in.',
  models: 'Choose what this window sends on future requests. These choices do not change the host’s configuration.',
};

export function SettingsLayout({ section, navigate, connecting, connectionForm, children }: {
  section: SettingsSection; navigate: (section: SettingsSection) => void; connecting: boolean;
  connectionForm: ReactNode; children: ReactNode;
}) {
  const heading = useRef<HTMLHeadingElement>(null);
  const pane = useRef<HTMLElement>(null);
  useLayoutEffect(() => {
    if (pane.current) pane.current.scrollTop = 0;
    // A command palette can switch routes without remounting the open dialog.
    // When the dialog opens from scratch it handles initial focus itself.
    if (heading.current?.closest('dialog[open]')) heading.current.focus();
  }, [section]);
  const group = groups.find(group => group.items.some(item => item.id === section));
  const label = group?.items.find(item => item.id === section)?.label;
  return <div className="settings-layout">
    <nav className="settings-nav" aria-label="Settings sections">
      {groups.map(group => <div key={group.id} role="group" aria-labelledby={`settings-nav-${group.id}`}>
        <p id={`settings-nav-${group.id}`} className="settings-scope">{group.label}</p>
        <ul>{group.items.map(({ id, label, icon: Icon }) => <li key={id}>
          <button type="button" aria-current={section === id ? 'page' : undefined} aria-controls="settings-pane"
            disabled={connecting && section !== id} onClick={() => navigate(id)}><Icon size={16} aria-hidden="true" />{label}</button>
        </li>)}</ul>
      </div>)}
    </nav>
    <section ref={pane} className="settings-pane" id="settings-pane" aria-labelledby="settings-heading">
      <header className="settings-heading">
        <p className="settings-scope">{group?.label}</p>
        <h3 ref={heading} id="settings-heading" tabIndex={-1} data-dialog-autofocus>{label}</h3>
        <p>{descriptions[section]}</p>
      </header>
      {/* Preserve unfinished sign-in fields while browsing other settings. */}
      <div hidden={section !== 'connection'}>{connectionForm}</div>
      {children}
    </section>
  </div>;
}

export function AppearanceSettings({ mode, onChange }: { mode: AppearanceMode; onChange: (mode: AppearanceMode) => void }) {
  return <div className="form settings-card">
    <div className="settings-row">
      <div><label htmlFor="settings-appearance">Appearance</label><p id="settings-appearance-help">Follow system updates Hey when your system appearance changes.</p></div>
      <select id="settings-appearance" aria-describedby="settings-appearance-help" value={mode} onChange={event => onChange(event.target.value as AppearanceMode)}>
        <option value="system">Follow system</option><option value="light">Light</option><option value="dark">Dark</option>
      </select>
    </div>
  </div>;
}

function SettingsSwitch({ id, label, help, checked, onChange }: { id: string; label: string; help: string; checked: boolean; onChange: (value: boolean) => void }) {
  return <div className="form settings-card">
    <div className="settings-row">
      <div><label htmlFor={id}>{label}</label><p id={`${id}-help`}>{help}</p></div>
      <button id={id} type="button" className="settings-switch" role="switch" aria-checked={checked} aria-describedby={`${id}-help`} onClick={() => onChange(!checked)}><span aria-hidden="true" /></button>
    </div>
  </div>;
}

export function NotificationSettings({ enabled, onChange }: { enabled: boolean; onChange: (enabled: boolean) => void }) {
  return <SettingsSwitch id="settings-notifications" label="Desktop notifications" checked={enabled} onChange={onChange}
    help="Get alerts when a conversation needs your attention or a run ends, while Hey is open, connected, and not focused." />;
}

export function KeyboardSettings({ isMac, vimEnabled, onChange }: { isMac: boolean; vimEnabled: boolean; onChange: (enabled: boolean) => void }) {
  const mod = isMac ? '⌘' : 'Ctrl+';
  const windowKeys = [
    [`${mod}N`, 'New conversation'], [`${mod}O / ${mod}K`, 'Open a conversation by title or project'],
    [isMac ? '⌘[ / ⌘]' : 'Alt+← / Alt+→', 'Go back or forward in conversation history'],
    ['F6 / Shift+F6', 'Focus the next or previous pane'], [`${mod}B`, 'Toggle the sidebar'],
    [`${mod}Shift+K`, 'Open the command palette'], [`${mod},`, 'Open settings'], [`${mod}R`, 'Refresh conversations without reloading the window'],
    [isMac ? '⌘W' : 'Alt+F4', 'Close the window'],
    ...(isMac ? [['⌘M / ⌘H', 'Minimize the window or hide Hey']] : []),
    [isMac ? 'Ctrl+⌘F' : 'F11', 'Toggle full screen'], [`${mod}Q`, 'Quit Hey'], [`F1 / ${mod}?`, 'Show keyboard shortcuts'],
  ];
  const vimKeys = [
    ['h / l', 'Move between the sidebar, transcript, and composer; l opens the focused conversation.'],
    ['j / k', 'Move through the sidebar or scroll the transcript. Prefix with a count, e.g. 5j.'],
    ['gg / G', 'Go to the top or bottom.'], ['Ctrl+u / Ctrl+d', 'Move up or down half a page.'],
    ['Ctrl+n / Ctrl+p', 'Move through search, model, and command results without leaving the keyboard.'],
    ['i', 'Focus the composer in Insert mode.'], ['Esc', 'Return to Normal mode; press again to leave the editor.'],
    ['w b e 0 $ f t', 'Move by word, to a line edge, or to a character in the editor.'],
    ['d c y p u .', 'Delete, change, yank, put, undo, or repeat an edit; v selects.'],
  ];
  const composerKeys = [
    ['Enter / Shift+Enter', `Send${vimEnabled ? ' in Insert mode' : ''} / insert a newline`], [`${mod}Enter`, 'Send or queue'],
    ['@', 'Attach local files or mention a host skill, conversation, or shared file'],
  ];
  const list = (title: string, keys: string[][]) => <div className="settings-card">
    <h4>{title}</h4>
    <dl className="shortcut-guide">{keys.map(([key, description]) => <div key={key}><dt><kbd>{key}</kbd></dt><dd>{description}</dd></div>)}</dl>
  </div>;
  return <>
    <SettingsSwitch id="settings-vim" label="Vim editing and navigation" checked={vimEnabled} onChange={onChange}
      help="Use Vim modes in the editor and Vim keys to move around Hey." />
    {list('Window and navigation', windowKeys)}
    {list('Composer', composerKeys)}
    {vimEnabled && list('Vim', vimKeys)}
  </>;
}
