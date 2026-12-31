# Hey Desktop

A Tauri 2 desktop client for a remote `hey --serve` host. Conversations, runs,
permissions, and the shared outbox live on the host. The desktop window does
not run a model or execute host tools locally.

## Install from source

Install Nushell 0.110+, Node.js 22.12+, Rust, and the [Tauri desktop prerequisites](https://v2.tauri.app/start/prerequisites/).
From the repository root:

```text
nu install.nu
```

- **macOS:** Builds and ad-hoc signs `Hey.app`, verifies the signature, and
  installs it into `~/Applications`. Quit Hey Desktop before reinstalling.
- **Windows:** Build from the MSVC Rust toolchain with Visual Studio Build
  Tools (Desktop development with C++) and WebView2. The script runs the NSIS
  installer for the current user, waits for it, and checks its exit status.
  Open **Hey** from the Start menu. No Bash or Unix tools are required.
- **Linux:** With the Tauri WebKitGTK dependencies installed, builds the binary
  and installs `~/.local/bin/hey-desktop`.

Use `--bundle-only` to build without installing, or `--offline` to reuse
installed npm dependencies and cached Cargo crates. On macOS, `--open` opens
Hey after installation. `nu desktop/install.nu` also works.

## Release checks

The Desktop workflow runs frontend tests in Firefox on Linux, WebKit on macOS,
and Chromium on Windows and exercises the Windows installer separately. The
browser suite mocks Tauri commands; it does not exercise the installed app,
platform webviews, the credential store, or OS notifications.

Before distributing a build, smoke-test the packaged app on macOS and Windows:

- Install from a clean account, launch from Finder or Start, and test updating
  over the previous build. Confirm uninstall behavior on Windows.
- Connect to a test host, restart to verify saved credentials, then disconnect
  and reconnect with a draft open. Confirm that sending and queueing are not
  reported as successful before the host accepts them.
- Check Settings, Tasks, and tool details at minimum window size with keyboard
  only. Verify focus restoration with VoiceOver and Narrator, and check Windows
  contrast themes and display scaling.
- Verify the signed release artifact on a machine without the development
  toolchain. Ad-hoc macOS signing in the source installer is not notarization.

## Connect

Hey reconnects to its saved server on launch. In **Connection settings**, enter
an HTTPS address and Hey token, plus Cloudflare Access credentials if required.
After verifying the connection, Hey saves the credentials in macOS Keychain,
Windows Credential Manager, or the Linux Secret Service. Stored secrets stay
in the native backend and are not returned to the WebView. Linux requires an
available Secret Service. Do not put credentials in the server URL.

If no saved connection exists, Hey tries the active CLI remote from `hey.toml`.
Choose **Use my hey CLI remote** explicitly to save that connection for future
launches. If its proxy headers depend on shell environment variables, launch
Hey from that shell for this initial import; later launches can use the saved
connection. CLI profiles that keep the token only in the CLI keychain are not
imported. **Forget saved connection** removes the desktop credential entry
without changing the CLI profile or interrupting the current session.

The default address in the manual form is `https://hey.felixb.dev`. The same
app can use any compatible trusted HTTPS origin (or HTTP on loopback for
server-token connections).

### Sign in with WorkOS (optional)

For a host configured for WorkOS, enter its HTTPS URL, select **Sign in with
WorkOS**, and start sign-in. Desktop discovers the public client ID from the
host; there is no ID to enter. Desktop opens your browser automatically so
you can confirm the prefilled code. If needed, use **Open WorkOS sign-in**
and **Copy code** in the app. The host still needs to allow your WorkOS account explicitly.
You can also choose **Use my hey CLI remote** for a profile with `workos = true`
(or the older `workos_client_id` setting). Desktop never starts a new device
sign-in automatically.

If the host is behind Cloudflare Access, supply its service token as before.
Those headers go only to the hey host, not to WorkOS. Desktop verifies the
connection before saving it, keeps the WorkOS refresh token in the system
credential store, and keeps access tokens in the native backend. If the saved
session is no longer valid, sign in again from **Connection settings**.
**Forget saved connection** removes the local credential but does not revoke
the WorkOS session.

## Use

- **Settings** separates this device’s appearance, notifications, and keyboard
  behavior from the server connection and options sent with future requests.
- **Conversation tasks** in the toolbar shows the assistant’s current task list
  and progress. It’s read-only, scoped to the open conversation, and refreshes
  while visible. Update the host as well as the desktop app to use this view.
- **Memories** in the sidebar opens the connected host’s saved memories. Search,
  add, edit, or forget an entry. **Projects** shows registered machine locations
  and filters conversations. Unregistering removes the registry entry, not its
  files or conversations.
- Responses have visible copy and branch actions. Collapsible activity
  groups count tools and subagents and show progress and failures. Thinking shows status and timing
  when available, not the model’s internal reasoning text.

- **⌘/Ctrl+N** opens a blank conversation. **⌘/Ctrl+O** or **⌘/Ctrl+K** searches
  by title or project. **⌘/Ctrl+Shift+K** opens commands, **⌘/Ctrl+,** opens
  settings, **⌘/Ctrl+B** toggles the sidebar, and **⌘/Ctrl+R** refreshes without
  reloading the window or clearing drafts.
- Move back or forward in conversation history with **⌘[ / ⌘]** on macOS or
  **Alt+Left / Alt+Right** on Windows and Linux. Use **F6 / Shift+F6** to cycle
  focus between the sidebar, transcript, and composer. **F1** or **⌘/Ctrl+?**
  opens the shortcut guide, with Vim on or off.
- On macOS, **⌘W** closes the window without quitting or discarding drafts;
  click Hey in the Dock to bring it back. **⌘M** minimizes, **⌘H** hides the
  app, and **Ctrl+⌘F** toggles full screen. On Windows and Linux, use
  **Alt+F4** to close and **F11** for full screen. **⌘/Ctrl+Q** quits.
  Hey only asks for confirmation if closing would discard local work, such as
  an unsent draft or unsaved edit. Messages already queued on the host are safe.
- Conversations open at the latest messages. Scroll up to load earlier history
  automatically without losing your place.
- Right-click a conversation or use its **…** button to rename, pin, assign a
  project, archive, restore, branch, or move it to Trash.
- Use **Enter** to send, **Shift+Enter** for a newline. During a response the
  composer opens Queue, Steer, and Interrupt choices. **⌘/Ctrl+Enter** queues
  a follow-up when the host supports it. Stop leaves a shared queue paused so
  you can review it; Interrupt and send is only offered on an empty, unpaused
  shared queue so it does not jump ahead of another client's work.
- Expand an activity summary to inspect inputs and output. Tool and question
  decisions go to the exact active run. Edit the latest prompt with host
  confirmation, or edit an earlier prompt in a new branch. Paste, drop, or pick
  UTF-8 files or PNG, JPEG, GIF, or WebP images (512 KB each).
- The current host exposes queued prompt text, not attachments, when another
  client takes a message back. Hey Desktop can restore its own queued
  attachments within the same app session.

### Desktop notifications

Turn on **Settings → Desktop notifications** to get native alerts when a
conversation needs your attention or a run finishes with an unseen result.
Alerts are off by default and only appear while Hey is running, connected, and
not focused, and only if no other hey client was focused either. They contain no conversation titles or content. Hey does not
replay missed alerts on reconnect or deliver push notifications while the app
is closed. Your OS notification settings can suppress delivery.

### Mentions and attachments

Type `@` in the composer (in Insert mode if Vim is enabled). Use the arrow
keys and **Enter** or **Tab** to pick a suggestion, or click it. Choose
**Attach a file…** to select a local file or image. Hey only reads files you
explicitly choose; it does not search your local filesystem.

Type `@skill:`, `@thread:`, or `@shared:` to browse or filter the host's skills,
saved conversations, or shared files. The picker inserts the same references as
the CLI, including quotes for shared paths with spaces. The host resolves these
references when it handles the message; you can also type a full reference by hand.

### Rich replies

Embedded raster images and image attachments appear in the transcript or tool
inspector. A remote HTTPS image shows a **Load image** button so opening a
conversation doesn’t contact its image host. A local path in Markdown is not an
attachment; attach the file to make its contents available across clients.

KaTeX renders `$…$`, `$$…$$`, `\(…\)`, `\[…\]`, and `math` fences locally.
Finished `mermaid` fences render as non-interactive diagrams, with the original
source available to copy. Invalid diagrams and unknown code languages retain
readable source. Recognized code fences highlight locally in light and dark mode.

### Vim and keyboard navigation

Vim is on by default. Turn it off under **Settings → Vim editing and navigation**
to use the standard text editor. The composer and multiline prompt edits use
Writeback's CodeMirror Vim engine: Normal, Insert, and Visual modes, counts,
operators and text objects (`ciw`, `di"`), undo, registers, and `.` repeat.
The composer initially takes focus in Insert mode. Press **Esc** for Normal
mode, then **Esc** again to return to the transcript without losing the draft.
In Insert mode **Enter** sends and **Shift+Enter** adds a newline;
**⌘/Ctrl+Enter** sends or queues from any mode.

**Ctrl+⌘I** and **Ctrl+⌘N** (**Ctrl+Alt+I** and **Ctrl+Alt+N** on Windows and
Linux) switch to Insert or Normal mode from any mode; assign them to custom
macOS Voice Control commands to change modes by voice. Text dictated in Normal
mode switches to Insert automatically.

On macOS, the **Conversation** menu has Send Message, Stop Response, Toggle
Plan Mode, Show Tasks, Insert Mode, and Normal Mode, so Voice Control can reach
them by name or from a custom command. Send Message queues or steers while a
response is running, as **⌘Enter** does.

Outside the editor, **h/l** move between sidebar, transcript, and composer;
**j/k**, **gg/G**, and **Ctrl+u/d** navigate or scroll the focused pane.
**l**, **o**, or **Enter** opens the focused sidebar conversation.
Menus also support **j/k**; search and command pickers support **Ctrl+n/p**.
Press **i** to get back to typing, or **?** outside an editor for the shortcut guide.

Desktop supports the remote conversation workflows; it does not yet replace
terminal-only facilities such as client-lent shell/MCP tools, native Git sync,
terminal pane controls, headless scheduling, or agent hooks configuration.

## Development

```text
cd desktop
npm ci
npm run tauri -- dev
npm test
npx playwright install firefox
npx playwright test
npx playwright install webkit
HEY_TEST_BROWSER=webkit npx playwright test
cargo test --locked --manifest-path src-tauri/Cargo.toml
```

The browser suite uses a fixture for Tauri IPC and never connects to a real
hey host. Regenerate the bundle icon with `npm run tauri -- icon public/hey.svg`.
