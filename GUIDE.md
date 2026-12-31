# hey user guide

[Back to the README](README.md)

## Features

- Any model [rig](https://rig.rs) supports: OpenAI, Anthropic, Gemini, Ollama, OpenRouter, and more
- Built-in tools to read, list, search, write, edit, move and delete files and run shell commands, with
  live command output
- Background processes: servers, watchers and long builds the agent starts, reads and stops,
  killed when hey exits
- Images: `@shot.png` or Ctrl+V attaches one to a message, and `read` shows the model an image file
- Editors: `hey --acp` speaks the [Agent Client Protocol](https://agentclientprotocol.com), so
  [Zed](https://zed.dev/docs/ai/external-agents#custom-agents) and other editors can host hey
- Headless: `hey --print` answers a script or cron job with the reply alone, or JSON events
- Web tools: `fetch` reads a page as Markdown in a fraction of a second, and `web_search` searches
  with Brave
- [MCP](https://modelcontextprotocol.io) servers, local (stdio) or remote (streamable HTTP)
- [Agent Skills](https://agentskills.io): instructions for particular tasks that the model loads
  when a task calls for one, or that you invoke with `/name`
- Per-tool permissions: allow, confirm, or deny
- Plan mode: the agent only looks around until you approve its plan
- A todo list the agent keeps of its work, and questions it asks you with choices to pick from
- Subagents that work on tasks in parallel
- With a remote, tools that run on the server or on your own machine, in the directories you let
  them into
- Conversations saved automatically, with a list that shows which are answering and which have an
  answer you have not seen, to open, archive, delete or fork them
- Memory across conversations: save and recall personal notes and relevant project decisions
- Compaction: a long conversation's older messages are replaced by a summary, on its own past a
  token threshold, or when you `/compact` or the agent asks
- Checkpoints: `/undo` puts back the files the latest answer changed, and earlier ones in turn
- Hooks: your commands run at points of a conversation, to block a tool call or add to what
  the model reads
- Goals: `/goal` keeps the agent working until a cheap model judges a condition met
- Remote hosting: run the agent and keep conversations on a server, and pick them up from any
  machine, even while an answer is in progress
- Syntax highlighting via [syntect](https://github.com/trishume/syntect), with bat's themes
- A rich input editor via [reedline](https://github.com/nushell/reedline): Emacs, Vi or Helix mode,
  command completion with descriptions, a status line, history search, and composing in `$EDITOR`
- Typing while it answers: steer the answer, queue messages for after it, send one now, or run
  commands
- `@` mentions that attach files, directories, saved conversations and skills to a message

## Installation

```bash
cargo install hey-rs
```

Set the API key for your model's vendor, for example:

```bash
export OPENAI_API_KEY=your_api_key_here
```

GitHub Copilot needs no key: sign in once with `hey --login copilot`, then use its models as
`copilot/<model>`, such as `copilot/claude-sonnet-4.6`.

## Usage

```bash
hey                                   # interactive REPL
hey who was Ada Lovelace?             # one answer, then exit
hey and his daughter?                 # follows on, in the same terminal
hey -i explain this repo              # answer, then stay in the REPL
hey -r what did we decide?            # continue the most recent conversation
hey -l                                # list conversations to open, archive, delete or fork
hey --memories                        # list memories to write, edit or forget
hey -m anthropic/claude-opus-5-5 hi   # use another model
hey -t high prove it                  # set the thinking level (off, minimal…max)
hey -p ~/prompts/reviewer.txt         # system prompt from a file
hey --plan refactor the parser        # start in plan mode
hey --remote fermi                    # run the agent on a remote host
hey --serve                           # be a remote host
hey --acp                             # be an ACP agent for an editor, on stdin and stdout
hey --check-config                    # validate the config and exit
hey --login copilot                   # sign in to GitHub Copilot
hey --mcp-login SERVER                # sign in to an HTTP MCP server with OAuth
hey --mcp-logout SERVER               # clear local OAuth credentials for that server
hey -P summarize @CHANGELOG.md        # print the reply alone, for scripts
```

### Commands

Type `/` or press Tab to see commands and skills; the status line describes the one you are typing.

| Command | Description |
| --- | --- |
| `/help`, `/h` | Show commands and shortcuts |
| `/new`, `/reset`, `/r` | Start a new conversation |
| `/threads`, `/load`, `/l` | List conversations to view, open, archive, delete or fork |
| `/resume [thread]` | Continue the newest other conversation that is not archived, or the one named; while a response is in progress, `/resume` alone resumes it if paused |
| `/pause` | Pause the response; only while one is in progress, see [Typing while it answers](#typing-while-it-answers) |
| `/stop` | Stop the response, as Ctrl+C does; only while one is in progress |
| `/fork` | Continue in a copy of this conversation, leaving the original as it is |
| `/outline [agent]`, `/o`, `/view` | Outline this conversation full-screen (Ctrl+X), or one of its subagents; see [The outline](#the-outline) |
| `/edit`, `/rewind` | Edit a message you sent, in a fork or in place, or fork from any point; see [The outline](#the-outline) |
| `/copy` | Copy the latest reply as Markdown |
| `/copy-all` | Copy this conversation as Markdown |
| `/open [path]`, `/export` | Open the conversation's live Markdown file in `$VISUAL`/`$EDITOR`; with a path, save a copy there instead; see [Markdown files](#markdown-files) |
| `/compact [focus]` | Replace older messages with a summary, keeping above all what `focus` names |
| `/undo` | Put back the files the latest answer changed; again for the one before |
| `/plan` | Enter or leave plan mode |
| `/goal [condition]` | Keep working until `condition` is met; without one, clear it |
| `/model [vendor/model]`, `/m` | Show the current model and switch; without a name, pick from the models the host can use |
| `/host [name]` | Show the host the agent runs on, or switch to `local` or a host from `[remotes]`; switching starts a new conversation |
| `/think [level]` | Set thinking: `off`, `minimal`…`max`, or `default` |
| `/theme [theme]`, `/t` | Switch theme; without one, pick with a live preview |
| `/tools` | List tools, their permissions and MCP servers |
| `/skills` | List skills and why any did not load |
| `/agents` | List the kinds of subagent the agent may start and why any did not load |
| `/<skill> [message]` | Invoke a skill, with the rest of the line as your message |
| `/mcp:<server>:<prompt> [args]` | Send an MCP server's prompt; see [MCP servers](#mcp-servers) |
| `/memories`, `/mem` | List memories to write, edit or forget |
| `/init` | Have the model explore the repository and write or update its `AGENTS.md` |
| `/paste` | Attach the clipboard's image to the next message |
| `/clear`, `/c` | Clear the screen |
| `/exit`, `/quit`, `/q`, `/x` | Exit |

`/model`, `/think` and `/theme` save their choice to the config file, so later sessions start
with it; `--model` and `--think` apply to one run only.

### Commands by asking

Every command above can be asked for in plain language ("switch to a cheaper model", "fork this
and go on in the copy", "undo what you just did"); the agent has a tool for each, and sees the
values they take with `catalog`:

| Tool | Does what | Asks by default |
| --- | --- | --- |
| `compact` | `/compact` | no |
| `threads` | `/threads`, `/resume`, `/fork`, `/new` and `/open`: list, read, resume, fork, start and export conversations. `export` with `detail` writes every message a conversation ever held, compacted parts and tool calls included, for the agent to search after a compaction | no |
| `thread_message` | Starts a new conversation, or messages an existing one, whose agent answers on its own and can message back; with `wait` it returns the reply | yes |
| `terminal` | `/copy`, `/copy-all`, `/open`, `/clear`, `/exit`, and copying text it wrote; done once the answer ends | no |
| `clipboard` | Reads the clipboard, on the machine the call names | no |
| `undo_changes` | `/undo`, with a preview of what each answer changed | yes |
| `enter_plan` | `/plan` (leaving it is `exit_plan`) | no |
| `goal` | `/goal`: set, show and clear | no |
| `settings` | `/model`, `/think`, `/theme`, and the model and thinking subagents use | no |
| `catalog` | The models, thinking levels, themes, host, tools, MCP servers, skills, subagent kinds and projects, and the commands | no |
| `subagent_view` | `/outline <agent>`: list subagents and read what they did | no |
| `init_agents_md` | `/init` | no |
| `project` | `/projects`: list, where, status, adopt, record, forget a location, host copy consent, per-project tool rules, remove | `adopt` and changes ask the user themselves |

Changes to the model, thinking and theme apply to the terminal, so they need the interactive REPL;
they last for the session unless the agent is told to save them. Plan mode lets the read-only ones
run; set any of them in `[tools.permissions]` like other tools.

`/model` and its Tab completion list the models the host can use, with their names, context
windows, whether they think, and prices in USD per million input/output tokens. Models come
from rig's catalog for each vendor with an API key set, and from the vendor itself where they
depend on your setup: those an Ollama daemon has pulled, and those your Copilot plan offers once
signed in. `/model` fetches the list afresh and says why any vendor's could not be listed.

`/resume` takes a conversation's id, which Tab completes from their dates and titles, or any
part of its date or title, opening the best match.

`/copy` and `/copy-all` copy the Markdown the model wrote, not how it shows: without the
terminal's line wrapping, reasoning or tool calls. `/copy` takes the latest reply, all the model
wrote in answer to one message; `/copy-all` heads each message `## User` or `## Assistant`, leaving out
what mentions attached. Over SSH, or where there is no system clipboard, they ask the terminal
to set its machine's clipboard (OSC 52), which most modern terminals do.

### Notifications

The [Desktop](desktop/README.md#desktop-notifications) and [Android](android/README.md#notifications)
apps have opt-in OS alerts for live conversation activity. These are separate from the tools below
and do not arrive when the app is closed, except on Android with `fcm_key_file` set (below).

None of these alerts, nor the terminal's, are sent if any hey client was focused when the answer ended
or the question was asked, even if it showed another conversation. An answer counts as read once a
focused client shows it. A client that crashes or loses its connection counts as focused for up to 30
seconds. A terminal that doesn't report focus counts as focused for five minutes after your last key.
In tmux, set `focus-events on`. Alerts an agent sends with `desktop_notify` or `push_notify` are explicit
and always sent.

Use the `desktop_notify` built-in to ask hey to alert you only when something needs attention.
For example: “Check the registry and notify me only if it went stale or recovered. Keep details in
this thread.” The tool takes a short `title` and `message`. It submits a native desktop alert, not
terminal output, so a terminal doesn't need to be open on the machine running the tool. A remote
agent can target your machine by name while its hey client is following the run; it can't notify
that machine once the client disconnects. The target needs a desktop notification session, and
OS notification settings still apply. Keep notification text suitable for a lock screen.

The tool follows normal tool permissions. To enable it for unattended work with the default
confirmation policy, set `desktop_notify = "allow"` under `[tools.permissions]`.

For **phone alerts even when no hey client is connected**, subscribe to a private topic in
[ntfy](https://docs.ntfy.sh/subscribe/phone/) and put its URL in the **hey host's** config:

```toml
[notifications]
ntfy_url = "https://ntfy.example.com/hey-alerts"

[tools.permissions]
push_notify = "allow" # optional: lets unattended runs send without asking
```

Merge these into existing tables rather than declaring them twice. Use an access-controlled topic;
if it requires a token, set `HEY_NTFY_TOKEN` in the host process's environment (for `hey --serve`,
the service's environment). Use HTTPS; plain HTTP is accepted only with a loopback IP address.
Restart the host to load the settings. Ask hey to send a one-off test using `push_notify`, then
check your phone. The tool reports whether ntfy accepted the alert, not whether the phone displayed
it. It does not send automatically on turn completion, accept replies, or send transcripts. The
short title and message go through ntfy and may appear on your lock screen, so keep them neutral.

To send through the **hey Android app** instead of ntfy, set `fcm_key_file` to a Firebase service
account key, readable only by the host's user, and restart the host. Set it or `ntfy_url`, not both.
Then turn on Notifications in an app built with the same Firebase project. `hey --serve` then also
alerts the phone by itself when a conversation finishes unseen or waits for you, with fixed text that
says nothing of the conversation, unless a hey client was focused. A script that sends its own alert
can submit with `--background --no-alert` to skip the one for the end of the answer. `push_notify` can also
name the conversation that tapping the alert opens. Scripts can send with `POST /v1/push` and a JSON
`title`, `message` and optional `thread`, using the host's token. Keep this text neutral too: it goes
through Google and may appear on your lock screen.

Answers don't notify on completion by default. To opt in, set `[display] notify_after_secs` to a
positive number. Approval requests still ring the terminal's bell and ask it for a desktop
notification (OSC 9, or OSC 777 in VTE terminals, foot and urxvt; wrapped for tmux). These terminal
notifications are separate from `desktop_notify`.

hey also reports turn status using the [OSC 7501 Program Status Protocol](https://www.superlogical.com/rex/docs/build/program-status).
Run `hey` directly in a [Paneflow](https://paneflow.dev/docs/reference/program-status) pane to see
when a turn is working, waiting for a question or approval, done, or failed in the pane header.
This also works with a remote hey host: the client following the turn sends the status. No hooks
are needed for the pane header; Paneflow's agent sidebar requires separate runtime recognition.

Status is sent only for terminal sessions, not for redirected output or `--print`/`--json`. A
multiplexer between hey and the terminal may drop the reports if it doesn't support OSC 7501.

### Mentions

Type `@` to attach something to your message; a menu suggests, fuzzy-matched, files and
directories from your working directory, then `@shared:` lists the host's shared files,
`@thread:` its saved conversations and `@skill:` its skills.

| Mention | Attaches |
| --- | --- |
| `@src/main.rs` | The file's contents, up to 50 KiB, from your working directory |
| `@shot.png` | The image, PNG, JPEG, GIF or WebP up to 3.75 MB, which a vision model sees |
| `@report.pdf` | A PDF up to 512 KiB, uploaded to the host for page-by-page inspection |
| `@src/` | A listing of the directory, skipping what git ignores |
| `@"my notes.md"` | A path with spaces |
| `@shared:guide.md` | A file or directory from the host's shared repository, `[shared] dir` |
| `@thread:<id>` | A summary of that conversation, written by the model answering |
| `@skill:<name>` | The skill's instructions, as `/<name>` does, anywhere in the message |

With a remote, plain mentions still attach from the machine you type on, while `@shared:`,
`@thread:` and `@skill:` attach from the host, so every machine sees the same shared files. The model
gets your message as typed, followed by what it mentions. A mention that names nothing, like
`@property`, is sent as plain text. Mentions are highlighted once they name something, and
work in one-shot messages too: `hey review @src/main.rs`.

When images fit the inline budget, attachments and tool results get media handles. The agent can
call `compare_images` with two to eight handles to see the selected snapshots together, or pass
only the necessary handles in `spawn_agents` or `resume_agent`. A handle cannot read a different
file or open a URL. Handles are cached in the host process for their conversation and can expire
on eviction, edit, rewind, or restart. Known text-only models receive an omission notice instead
of image bytes; choose a vision model for visual comparison.

Attach a PDF with `@report.pdf` or the desktop or Android file picker. The host gives the
model a PDF handle, not the source bytes. `inspect_pdf` can extract selectable text from
up to eight pages or work on one page at a time: `render` presents a PNG to a vision model,
and `ocr` returns text even for a text-only model. Install Poppler (`pdftotext`, `pdftoppm`)
on the host, plus Tesseract and its default language data for OCR. Reattach the PDF after
its handle expires. For a larger file already on a machine, use `read_pdf` there to read
its selectable text. PDF uploads use host/client protocol 2; update the host and clients together.

### Keys

| Keys | Action |
| --- | --- |
| Tab | Complete commands, models, themes and `@` mentions |
| Ctrl+R | Search input history |
| Ctrl+O | Write the message in `$EDITOR` |
| Alt+Enter | Insert a newline |
| Enter | Send; while an answer is in progress, ask whether to steer it or queue the message |
| Ctrl+Q | Queue the message for after the answer |
| Ctrl+S | Send now, stopping the answer |
| Alt+Up | Manage waiting messages: reorder, edit, remove |
| Ctrl+V | Attach the clipboard's image, as a mention of it saved in hey's cache |
| Ctrl+X | Outline the conversation full-screen, and close it again; see [The outline](#the-outline) |
| Ctrl+G | Edit the latest message in place, discarding its response |
| Ctrl+C | Stop a running answer, or exit |
| Ctrl+D | Exit |

`[editor] mode` sets how text is edited everywhere hey asks for it: this prompt, answers to the
agent's questions, waiting messages, and the filters and fields of pickers and lists. In Vi and Helix
mode, Esc goes to normal mode first; from there it closes or cancels, and `j`/`k` move in a list.

### Typing while it answers

The prompt stays at the bottom while an answer streams above it, so you can write the next message,
run commands such as `/theme` or `/model`, or `/exit`, which leaves an answer on a remote host
running. A message sent meanwhile is held above the prompt until the answer takes it:

- **Enter** asks whether to steer or queue, or does one always with `[editor] send_while_answering = "steer"` or `"queue"` (default `"ask"`). Steering: the model is handed the message with the next result of a tool call,
  so it can change course without starting over; an answer that ends first takes it as its next
  prompt. It shows in the conversation where the model read it.
- **Ctrl+Q** queues it without asking, to be sent once the answer ends; queued messages go one per answer, in
  order.
- **Alt+Up** opens one list of every waiting message, steering first and then queued, in the order
  they are delivered. ↑/↓ select, Shift+↑/↓ (or J/K) move a message, Enter edits it (Esc leaves it as it was), `d`
  removes it, Esc applies and Ctrl+C cancels. Kinds belong to places in the list, so moving a message
  across the boundary turns a queued message into a steering one or back. A steering message the
  model has already been handed is gone from the list.
- **Ctrl+S** sends it now: the answer stops, and the message is sent at once. With nothing typed,
  it sends the first queued message.

`/pause` holds the response where it is, on every client: no more of it shows, and no new model or
tool call starts, in subagents either. A tool call already running finishes, and the model may finish
the step it is writing, which shows once you `/resume`. A paused response stays paused until you
`/resume` or `/stop` it, or the host restarts. These commands need the host to be as new as the
terminal.

Ctrl+C or `/stop` stops the answer and puts what was queued, or steering but not yet handed over, back in the
input, as does an answer that fails or is stopped elsewhere. Commands run only with Enter.

### Conversations

`hey -l` or `/threads` lists conversations, newest first, with what each is doing:

| Mark | Meaning |
| --- | --- |
| spinner | Answering, whether or not any terminal is following it |
| `?` | Waiting for a tool call to be approved |
| `●` | Finished an answer you have not seen yet |

An answer carries on if you close the terminal that asked; its conversation shows `●` until you
open it. Opening a conversation that is still answering follows the answer live. An answer you
stop with Ctrl+C, or that fails, keeps what it said up to then: its tool calls and results, and
the reply it was writing.

| Keys | Action |
| --- | --- |
| ↑ ↓, `j` `k`, `g` `G` | Move |
| Enter, `v` | View the conversation, then come back to the list |
| `o` | Open the conversation, to continue it in this terminal |
| `a` | Archive it, or restore it among the archived |
| `d` | Delete it, after you confirm with `y` |
| `f` | Fork it: a copy to continue apart |
| Tab | Switch between the conversations and the archived ones |
| `/` | Filter by title, or `agent` for those an agent started; Esc clears it |
| `?` | Show every key |
| `q`, Esc | Close the list |

With a remote, the list is the host's, so every machine sees the same conversations and marks.
`hey -r` skips archived conversations.

### The outline

Ctrl+X, `/outline` (or `/o`, `/view`), or Enter in `/threads` shows a whole conversation
full-screen as an outline, a tree as Zed's project panel shows files; Ctrl+X again closes it.
From the REPL, Ctrl+X and `/outline` open the current or latest turn at its activity, favoring
failures that are already visible to the outline. Press Space on a tool call to see its details.

With compact output, fast reads and searches are grouped, while file changes and command exit
statuses stay in scrollback. Failed commands show one diagnostic when available; expand the call
in the outline for its retained output.

Folded all the way, the outline shows what you said, and under each message a line of what the response
did (files edited and read, commands run, other tool calls, subagents, failures) over the end of
its reply. A response opens into its parts — thinking, replies, tool calls, subagents — each of
which opens in turn. It keeps up with an answer in progress as it streams, and with one that
starts while you look, whichever terminal sent it. Looking changes nothing: tool calls for your
machine and approvals stay with the terminal following the conversation, so one that waits for
you says so in the title.

Opened, a tool call shows its arguments and what it gave back: a command's output, a file's
contents, an edit's lines removed and added. A subagent's card shows its task, its latest steps
and its report, and opens its own conversation. `/outline <agent>` opens a subagent's directly, by
the id Tab completes or part of its label. The host keeps subagents' conversations until it
restarts. What opens or closes keeps the selection where it is on screen, and what opens below
scrolls into view, its top first when it is taller than the screen.

**Ctrl+G** at an empty prompt reopens your latest message without entering the outline.
If the answer is under 10 seconds old and hasn't started tool or hook work, hey stops it and
puts your original message back in the input immediately. Otherwise, hey asks before discarding
an in-progress or saved response. Files and other side effects are not undone.

To edit an earlier message, select it in the outline and press Enter. This edits in place by
default, dropping what followed from the conversation (it stays in the log). Set
`[editor] outline_edit = "fork"` to make Enter edit in a fork instead. `F` always forks at the
selection: before a message you sent, putting it in the prompt, or after anything else. `r`
always edits the selected prompt in place. `/edit` opens the outline on your latest message.
Files are never changed back; `/undo` can restore checkpointed changes.

| Keys | Action |
| --- | --- |
| ↑ ↓, `j` `k` | Move, through a tall item a half screen at a time |
| →, `l` | Open; open already, into its first part |
| ←, `h` | Close; closed already, up to the response, closing it |
| `-` | Up to the response, leaving it open |
| Space, Tab, `za` | Open or close |
| `e`, `zO` | Open the selection and all in it |
| `c`, `zC` | Close the response the selection is in, and all in it |
| `E` `C`, `zR` `zM`, Alt+→ Alt+← | Open or close everything |
| `{` `}`, `[` `]` | Previous or next message you sent |
| Enter | On your message, edit it; on a subagent, open its conversation; else open or close |
| `F` | Fork here |
| `r` | Edit the selected message in place |
| `gg` `G`, Home End | First; the end, following what is added |
| PgUp PgDn, `b` `f`, Ctrl+U Ctrl+D, Ctrl+Y Ctrl+E | Scroll; the mouse wheel and trackpad scroll too |
| `zz` `zt` `zb` | Put the selection in the middle, at the top or at the bottom |
| `o` | From `/threads`: open the conversation to continue it here |
| Esc | Back from a subagent's conversation, else close |
| `?` | Show every key |
| Ctrl+X, `q` | Close |

### One-off messages

`hey MESSAGE` answers and exits, and the messages sent so in one terminal go on one conversation:
the first in a terminal starts it, and each later one follows on from what came before. It is a
conversation like any other, so `hey -r` or `hey -l` opens it in the REPL, and messages sent from
the terminal afterwards carry on from there. `hey -r MESSAGE` sends to the most recent
conversation instead, and `-i`, or `interactive = true` in the config, stays in the REPL after
answering, in a conversation of its own.

A terminal is told apart by the shell it started (on Windows, the shell hey is typed in), so a
new tab, window or tmux pane starts a new conversation, while a shell or script started inside
the terminal keeps its conversation. hey forgets a terminal once it is closed.

### Plan mode

`/plan`, or `hey --plan`, puts the conversation in plan mode: only tools that change nothing run
(`read`, `list`, `search`, `process_output`, `process_list`, `fetch`, `web_search`, `skill`, `compact`, `todo`, `ask_user`, `tool_search`, `mcp_resources`, `mcp_read_resource` and
`spawn_agents`, whose subagents are held to it too). Any other call is refused, and the model is
told to present a plan instead. It does so with its `exit_plan` tool: the plan shows in every
terminal following the conversation, which asks whether to carry it out. **Yes** leaves plan mode
and the agent goes on with the work; **No** keeps planning, as does telling it what to change.
`/plan` again leaves plan mode at any time. The right of the prompt shows `plan` while it lasts.
Plan mode belongs to the conversation, on the host, so every terminal showing it sees the same.

### Todo list and questions

For work of several steps, the agent keeps a todo list with its `todo` tool, shown as it changes:
`☐` pending, `◐` in progress, `✔` done. The list belongs to the conversation and outlasts
compaction: every summary ends with it as it is then.

With `ask_user`, the agent asks you a question when it needs your decision, offering choices to
pick from; you can always type another answer. The question shows in every terminal following
the conversation, as permission questions do.

### Headless

`hey --print MESSAGE` (`-P`) answers without the terminal, for scripts and cron: the final
reply, after the last tool call, goes to stdout as the model wrote it, and anything else, such
as notices, to stderr. The message may come on stdin instead: `git diff | hey -P review this`
takes the arguments, `hey -P < prompt.md` stdin. `--json` writes every event of the run to
stdout as a line of JSON instead, as `hey --serve` streams them. Each run is a new conversation,
or with `-r` the most recent one; it is saved like any other.

Nothing asks: a tool call whose permission is `confirm` is declined, and the model told so,
unless `--yes` (`-y`) allows every such call. `deny` still denies. A failed or interrupted
answer exits with status 1.

```bash
hey -P -y "run the tests and summarize failures" > report.md
hey --json what changed today? | jq -r 'select(.event == "text") | .text'
```

### Local background work

On macOS, Linux, and Windows, hey automatically starts a local worker when no remote is
selected. It uses a private Unix socket or an owner-only Windows named pipe, not a network
listener, and continues answering after the terminal closes. `/threads` or `hey --threads`
with the same config shows running, waiting and completed threads;
open a running thread to follow it or answer any pending approval. Ctrl+C while following
an answer still stops the answer explicitly.

For cron, launchd, Windows Task Scheduler, or an unattended dotfiles hook, submit a prompt
without waiting for its reply:

```sh
hey --local --background 'Review the latest test failures and summarize them.'
hey --local --threads
```

A Nushell scheduled-hook list can include a closure such as
`{ ^hey --local --background 'Summarize changes in this checkout.' }`.
Use an absolute path to `hey` if the scheduler does not have it on `PATH`, and set the hook's
working directory to the project you want the agent to work in. From a systemd user timer,
hey starts a new worker in its own user scope so the timer can exit without killing it.
`--background` also accepts stdin and prints the thread ID after submission. It does not
grant tool permissions: calls requiring
confirmation wait for you to open the thread. Use `--print` instead if the script needs the reply
or exit status of the answer itself.

`--local` overrides a configured remote; use it for both submission and browsing if your default
is a remote. The worker inherits the environment of the command that first starts it, so make
sure scheduled invocations can access your provider credentials. `hey --stop-local` shuts down
the worker; interrupted answers resume when hey next starts it. Alternate configurations sharing
a `sessions.dir` use the same conversation store and cannot run separate hosts over it; set a
distinct `sessions.dir` for independent profiles. Keep that directory private to your OS
account. Stop the worker and launch hey again after changing its configuration or environment.

### Compaction

A long conversation is compacted: its older messages are replaced by a summary the model writes of
them (the goal, progress, decisions, next steps, and exact names, paths and errors), and the newest
stay as they are, so it fits the model's window and each call reads less. It happens:

- **On its own**, when a call would exceed `threshold` (400,000 tokens by default) or 90% of
  the model's input limit, whichever is lower. If that limit is unknown, hey uses 128,000 tokens.
  If the assembled request exceeds the local budget, hey can also compact and continue the reply.
- **With `/compact [focus]`**, at any time. While an answer is in progress it compacts before the
  model's next step; otherwise at once, followed like an answer. `focus` says what the summary
  should keep above all.
- **When the agent asks**, with its `compact` tool, such as between unrelated tasks.

The summary shows where it was made, in every terminal following the conversation, as
`[display] tool_output` shows what a tool gave back, and the outline shows it as an entry that
unfolds. A later compaction folds the
earlier summary into the new one. What a summary replaced stays in the conversation's log, and the
conversation keeps its title.

```toml
[compaction]
threshold = 600000                 # compact later
model = "openai/gpt-5.4-mini"      # a cheaper model to write summaries
# auto = false                     # only /compact and the agent's tool compact
```

### Checkpoints

Before an answer changes a file under the working directory, hey keeps it as it was. `/undo` puts
back the files of the latest answer that changed any, and lists those restored and those it
removed because the answer created them; each `/undo` after goes one answer further back. It
undoes files only: the conversation stays as it is, so tell the model what you undid if it
matters. It waits while an answer is in progress.

`write`, `edit`, `edit_many`, `move` and `delete` keep the files they name. `shell` takes a snapshot of the
working directory just before and just after each command, keeps what changed, and reports it
under the call as the file tools do. In a git work tree the snapshot is a git tree in a private
index, so the repository is never written to; elsewhere it is a scan, skipped in a tree of more
than 20,000 files. Files git ignores, files over 16 MiB and anything outside the working
directory are not kept.

Checkpoints are kept in the host's data directory, under `hey/checkpoints`, per conversation, and
removed with it. With a remote, `/undo` runs on the host and puts back the host's files; calls the
agent runs on your machine are not kept.

```toml
[checkpoints]
enabled = false                    # keep nothing; /undo says it is off
```

### Goals

`/goal all tests pass` sets a condition each answer works toward. The host keeps it with the
conversation, so every client shows and uses the same goal, and it outlasts restarts. You can set,
replace or clear a goal while the agent is replying; the change applies when that reply is judged.
After an answer, a model reads its latest reply and judges whether the condition is met; if not,
the agent is sent back to work with the judge's reason, up to `max_rounds` times for one message.
The judge is `[goal] model`, else `[compaction] model`, else the conversation's. The status at the
right of the prompt shows `goal` while one is set, and `/goal` alone clears it.

```toml
[goal]
model = "openai/gpt-5.4-mini"
max_rounds = 10
```

### Hooks

Hooks are commands the config runs at points of a conversation, on the machine the agent runs on
(with a remote, the host). Each runs with `sh -c`, given what happened as JSON on stdin: the
`event`, `conversation_id` and `cwd`, and what the event concerns, such as `tool_name`,
`tool_input` and `tool_response`, `prompt` or `last_reply`.

| Event | Runs | Blocking it |
| --- | --- | --- |
| `SessionStart` | Before a conversation's first answer | — |
| `UserPromptSubmit` | Before a message is answered | Fails the answer with the reason |
| `PreToolUse` | Before a tool call, before it is asked about | Denies the call, telling the model why |
| `PostToolUse` | After a tool call | Adds the reason to the result |
| `Stop` | Once an answer ends | Sends the agent back to work with the reason, at most 8 times in a row |
| `PreCompact` | Before a summary is written | Leaves the conversation as it is |
| `SubagentStop` | Once a subagent replies | Sends the subagent back to work with the reason |

A hook blocks by exiting with 2, its stderr the reason, or by exiting with 0 and printing
`{"decision": "block", "reason": "..."}`. Printing `{"additional_context": "..."}` adds text for the
model: to a `SessionStart` or `UserPromptSubmit` message, or to a `PostToolUse` result. Any other
exit is a failure, shown as a notice, which blocks nothing. `matcher`, a regex matching the whole
tool name, limits `PreToolUse` and `PostToolUse` hooks to some tools; `timeout_secs` (60) bounds
each run. Subagents' tool calls run the same hooks.

```toml
[[hooks.PreToolUse]]
matcher = "shell"
command = "jq -e '.tool_input.command | test(\"rm -rf\") | not' >/dev/null || { echo 'no rm -rf' >&2; exit 2; }"

[[hooks.Stop]]
command = "cargo test -q >/dev/null 2>&1 || echo '{\"decision\": \"block\", \"reason\": \"the tests fail\"}'"
```

## Configuration

`hey` reads a TOML file, if present:

- **Linux**: `~/.config/hey/hey.toml`
- **macOS**: `~/Library/Application Support/hey/hey.toml`
- **Windows**: `%APPDATA%/hey/hey.toml`

Every option, with its default, is documented in [`defaults.toml`](./defaults.toml). An example:

```toml
model = "ollama/qwen3.8:latest"
thinking = "low"

[providers.ollama]
base_url = "https://ollama.example.com/v1"

[editor]
mode = "vi"

[tools.permissions]
shell = "allow"
"mcp:github" = "allow"

[mcp_servers.github]
command = "github-mcp-server"
args = ["stdio"]
env = { GITHUB_PERSONAL_ACCESS_TOKEN = "${GITHUB_TOKEN}" }
```

### Retries

A model call that fails for a reason that may pass, such as a lost connection, a rate limit or an
overloaded provider, is made again up to 4 times, after the wait the provider asks for or 5, 10,
20 and 40 seconds. A reply cut short is kept and the model asked to go on from it. A failure that
will not pass, such as a refused API key or a conversation too long for the model, ends the answer
at once, as does a provider asking to wait longer than a minute. Ctrl+C stops the waiting.

### Logs

hey logs what it does to a file a day in the cache directory's `hey/logs` (`[log] dir`): runs
starting and ending, warnings for whatever failed along the way (runs, retries, compaction,
memory, attachments, hooks, and every error shown to you), errors that end hey and panics, each
tool call with the machine it ran on and why it failed, and rig's
[spans](https://rig.rs/docs/concepts/observability) for agent runs, model calls and tool calls,
with their timing and token usage. `[log] filter` or `HEY_LOG` sets what is logged, as `tracing`
filter directives, and `[log] content = true` adds what is said. A host logs on its machine, and
each client on its own.

### Tool permissions

Each tool call is shown as it happens. Whether it runs depends on its permission:

- `allow` runs it.
- `confirm` asks first, and offers to allow that tool for the rest of the conversation.
- `deny` tells the model it is not allowed.

`read`, `list`, `search`, `process_output`, `process_list`, `skill`, `spawn_agents`, `compact`,
`todo`, `ask_user`, `exit_plan` and `tool_search` are allowed by default; everything else asks. Rules are
keyed by tool name, or `mcp:<server>:<tool>` and `mcp:<server>` for MCP tools, which the model sees
as `mcp__<server>__<tool>`.

To run every tool without asking, ignoring all rules:

```toml
[tools]
allow_all = true
```

### The shell

The agent's `shell` and `spawn_process` run commands with `sh -c`, or PowerShell (else `cmd`) on
Windows. To use another shell, give its program and arguments; the command line comes last:

```toml
[tools]
shell = ["nu", "-c"]
```

The agent is told which shell each machine uses. A client uses its own config's; put the setting
under `[on.NAME.tools]` where machines sharing a config differ. Hooks keep the default shell.

### Background processes

`shell` waits for its command to end, so the agent starts what runs on, such as a dev
server, a watcher or a long build, with `spawn_process`: it runs in the same shell, in a process
group of its own, with no stdin, and the call returns its id at once. `process_output` reads
what it printed, stdout and stderr together, from an offset or its last lines, waiting up to
two minutes for more if asked; `process_list` lists them, and `process_kill` stops one and all
it started. The latest 256 KiB of each one's output is kept in memory, and all of it in a file
the model can `read` or `search`. Every one ends when hey does; with a remote, when the
host, or the client the process runs on, exits.

`spawn_process` and `process_kill` ask, as `shell` does; `process_output` and `process_list`
are allowed. With a remote, they run on either machine, as the call's `machine` says, and a
process is known only to the machine it runs on.

### Subagents

The agent can hand tasks to subagents with its `spawn_agents` tool, several at once. Each works
on one task with the agent's own tools and replies with a report, which is all the agent sees;
its tool calls show under its label as it works, and are permitted as the agent's are. The agent
can follow up with `resume_agent` using the agent ID. A subagent remembers its earlier work until
hey (or, with a remote, the host) restarts. When its model fails for a reason that may pass, such
as a lost connection, it tries again and goes on from its last step, as the agent does; one that
fails for good can still be followed up with.

`spawn_agents` and `resume_agent` wait for reports by default. Set `wait: false` to get a task ID
for each job while it runs, and call `join_agents` with those `task_ids` to wait for the reports
(or set `wait: false` there to check their status). Each follow-up has its own task ID. Workers use
the parent turn's tools and permissions, so an agent that ends its reply while some still work is
sent back to join them, up to 8 times. Work left unfinished when the turn ends or is stopped is
interrupted; it is not replayed after a restart. Interrupting a task does not undo its tool calls.
Completed reports, failures, and interrupted task receipts stay available in the originating
conversation across host restarts. Call `join_agents` without IDs to discover receipts, newest
first; use `offset` for older ones. This saves reports, not the workers' full conversation histories.

Subagents cannot start subagents. The outline shows each
subagent as a card in its conversation, which opens the subagent's own; see
[The outline](#the-outline).
`[subagents] model` picks a cheaper model for them, and `enabled = false` turns them off.

#### Agent types

A named kind of subagent is a Markdown file, `<name>.md`, whose front matter names and describes
it and whose body is its system prompt, in place of the generic one. `hey` finds them as it finds
skills: in `~/.agents/agents/` for every project, and in `.agents/agents/` in the working
directory and each directory above it up to the repository root, the nearer of two with one name
winning. The `spawn_agents` tool lists each one's name and description, and the agent starts one
by giving a task its `type`; a follow-up keeps its agent's type.

| Field | |
|---|---|
| `name` | Lowercase letters, digits and hyphens, as the file is named |
| `description` | When to use it, for the agent to choose by |
| `model` | Its model, as `vendor/model`; unset, the one subagents use otherwise |
| `tools` | The only tools it has, by name; unset, all a subagent has |
| `thinking` | `off`, `minimal`…`max`; unset, its parent's. A level its model does not take is left out, with a notice |

A file that breaks these, or has fields besides them, is not loaded; `/agents` lists the types and
why any did not load. They are read afresh for every answer, from the host with a remote. An agent
without `write`, `edit`, `edit_many` and `shell` cannot change anything, such as this reviewer, saved as
`.agents/agents/reviewer.md`:

```markdown
---
name: reviewer
description: Reviews code changes for bugs, risks and unclear code, without changing anything.
tools: [read, list, search]
thinking: high
---
You review code. Read the changes you are given and the code around them, then report concrete
problems: bugs, unhandled errors, races, security holes and code that is hard to follow. Name
each by file and line, say why it matters and how to fix it, most serious first. You cannot
edit files or run commands; do not offer to. If you find nothing worth fixing, say so.
```

### Your machine's tools, with a remote

With a remote, the agent and its subagents run on the host, but they can call your machine's
tools too: its built-in tools, its web tools and its MCP servers, run inside your `hey`. A tool
both machines have takes a `machine` argument, which every call to it names: the host or your
machine. One only your machine has, such as an MCP server only your config lists, runs there.
Calls show the machine they run on, as `● read on laptop …`, in every terminal following the
conversation.

Such a call needs a terminal on your machine showing the conversation; without one, or if that
terminal closes during the call, the call fails and the agent is told why, as with any other
failed tool call. It runs under your config's `[tools]` permissions, and its questions show in
every terminal following the conversation.

Before a call uses a directory on your machine, your machine checks its rules, keyed by its name
(`hostname -s`, or `HEY_MACHINE`), so one config can serve every machine:

```toml
[machines.laptop]
allow = ["~/Projects"]
exclude = ["~/Projects/secrets", "~/.ssh"]
```

A directory inside one in `allow` is used at once. One inside `exclude` is refused, and file
tools refuse anything in an excluded directory, even within an allowed one. For any other, you
are asked: **No**, **Yes** for this conversation, or **Always**, which adds it to `allow` in
that machine's config. A path inside the directory you ran `hey` in asks for that directory.
`tools.allow_all` does not skip the question. Shell commands start in an allowed directory, but
what they do is not confined, so keep `shell` on `confirm` if that matters. MCP and web tools
have no directory to check; their permissions alone decide them.

### One config for every machine

A host and its clients can read the same `hey.toml`. Each uses what applies to it and ignores
the rest, and a `remote` that names the machine itself runs the agent there instead of
connecting to itself. Where machines differ, put the difference in `[on.NAME]`, merged over the
top level on the machine called `NAME` (`hostname -s`, or `HEY_MACHINE`) or running that
system (`linux`, `macos`, `windows`):

```toml
remote = "fermi"
[remotes.fermi]
url = "https://hey.example.com"
[server]
listen = "127.0.0.1:7700"

[on.windows.display]
theme = "gruvbox-light"
[on.fermi.mcp_servers.nu]
command = "nu"
args = ["--mcp"]
```

### Web

`fetch` downloads a page and gives the model its main content as Markdown, found as Firefox's
Reader View finds it, or the whole page when asked. It takes about as long as the download, but
does not run JavaScript, so pages built by their scripts come back nearly empty; an MCP server
such as Firecrawl's can render those.

`web_search` is offered when `BRAVE_API_KEY` is set to a
[Brave Search API](https://brave.com/search/api/) key. It uses Brave's LLM Context endpoint, which
answers with passages already taken from the pages it found, so one call often does without a
`fetch`. Brave includes $5 of searches a month, about 1,000.

`image_search` finds original image URLs, thumbnail links, and source pages. It searches Brave
Image Search when the key has access, and falls back to Wikimedia Commons without a key or if
Brave fails. Check the source page for reuse terms and attribution.

`download` saves an HTTP(S) file (up to 64 MiB) to a path on the host or a named connected
client. It never replaces an existing path. When saving an image, the agent can require an image
response so it does not save an HTML landing page by mistake. For example: “Find a photo of a
red panda and save the original to `~/Downloads/red-panda.jpg` on my Mac.” Both machines need a
version of hey that offers `download` to route it to the client.

These tools ask before each call unless allowed:

```toml
[tools.permissions]
fetch = "allow"
web_search = "allow"
image_search = "allow"
# download = "allow" # Optional: permits writing new files without asking.
```

### MCP servers

A server is local (`command`, `args`, `env`) or remote (`url`, `headers`). Entries copied from
other clients may keep their `type` key. For HTTP servers that accept an API key, set it in
`headers`, for example:

```toml
[mcp_servers.firecrawl]
url = "https://mcp.firecrawl.dev/v2/mcp"
headers = { Authorization = "Bearer ${FIRECRAWL_API_KEY}" }
tools = ["firecrawl_search", "firecrawl_scrape"]
```

#### OAuth for HTTP servers

Set `oauth = true` on the server and, if needed, list the scopes to request at sign-in.
Do not set a static `Authorization` header on the same entry.

```toml
[mcp_servers.docs]
url = "https://example.com/mcp"
oauth = true
# oauth_scopes = ["docs:read"]
```

In the hey terminal, run `/mcp-login docs`. With `hey --remote fermi`, this signs in to the
`docs` server configured on fermi, but opens your default browser here. If the browser does
not open, copy the printed link into a browser on the same machine as your hey client. The
browser returns to a temporary `127.0.0.1` listener on your machine; the hey client relays the
callback over the authenticated HTTPS connection. The hey host saves the credentials and
reconnects the MCP server for subsequent turns. No public callback or SSH tunnel is needed.

The standalone `hey --mcp-login docs` still signs in on the machine where you invoke it and
opens that machine's browser by default. For a headless host or an older hey server, you can
forward a fixed callback port over SSH and open the printed link manually. Run the first command
on your machine, then run the second in the resulting SSH session as the hey host account:

```bash
ssh -L 127.0.0.1:8765:127.0.0.1:8765 fermi
hey --mcp-login docs --mcp-callback-port 8765
```

Hey stores credentials in the host account's private hey data directory and refreshes them
automatically. Tool calls never prompt for sign-in or request additional scopes. Run
`hey --mcp-logout docs` to clear local credentials; this does not revoke the grant at the OAuth
provider.

#### Tools, prompts and resources

Stock hey loads its common built-ins directly and discovers other built-ins and all MCP tools
on demand. The model sees each MCP server's name and a short summary, not its inventory.
`tool_search` returns a few relevant schemas, with built-ins first. `mcp_call` uses the called
tool's own rules, including `mcp:<server>:<tool>` for MCP. Known MCP equivalents of built-ins
cannot be used in place of the built-in. One that runs a different shell is not an equivalent:
`nu:evaluate` is refused only on a machine whose `[tools] shell` is Nushell.

A server's `tools` setting still limits which of its tools hey can discover. The legacy
`deferred` and `[tools] defer_mcp_above` settings are accepted but no longer affect exposure.

A server's prompts are commands: `/mcp:<server>:<prompt>`, or `/<server>:<prompt>`, followed by
`key=value` arguments or text taken as the first, sends the prompt's text with what you typed.
Servers that offer resources give the model `mcp_resources` to list them and `mcp_read_resource`
to read one. A result longer than `[tools] result_bytes`
(16 KiB) is cut, and kept whole in a file the model can `read` or `search`; so is a `fetch` or
`web_search` result.

## Skills

A skill is a folder of instructions for a particular task, in the
[Agent Skills](https://agentskills.io/specification) format other agents share: a `SKILL.md`
with a `name` and `description`, and any scripts, references or templates it refers to.

```markdown
---
name: release
description: Cut a release of this project. Use when asked to release or publish a version.
---

1. Bump the version in Cargo.toml…
```

`hey` finds skills where the agent works:

- `~/.agents/skills/<name>/SKILL.md`, for every project
- `.agents/skills/<name>/SKILL.md` in the working directory and each directory above it up to
  the repository root; the nearer of two skills with one name wins, so a project can replace
  a global skill

The model sees every skill's name and description, and loads one's instructions with its
`skill` tool when a task matches; it reads the files a skill refers to as it needs them. You
invoke one yourself with `/<name>`, the rest of the line being your message, or `@skill:<name>`
anywhere in a message; built-in commands win over skills of the same name. A skill with
`disable-model-invocation: true` is left out of what the model sees, so only you start it.

Skills are read afresh for every answer, so adding or editing one takes effect at once. One
whose `SKILL.md` breaks the spec, such as a `name` that is not lowercase-hyphenated or differs
from its folder's, is not loaded; `/skills` lists the skills and why any did not load. With a
remote, skills are the host's, from where `hey --serve` runs, and subagents have the same.

## Working on Git projects without a remote

Open an updated hey client from the repository, on the branch that hey should
use as its base, and ask hey to adopt the project. The approval identifies the
branch and the exact commit it will seed, taken when you opened the client. The
client sends that commit's reachable history, including files deleted in later
commits, over the existing authenticated hey connection. No GitHub account,
SSH setup, or `[sync]` entry is needed. Both sides need native Git sync.

The host can keep working when the client goes offline. Adoption allows hey to
create separate `hey/<topic>` task worktrees from the latest synced base without
another adoption prompt. While a client is open in the original repo, it
exchanges commits on connection and then periodically (normally every five
seconds), retrying after interruptions.
Your original branch remains yours to edit; host commits appear as `hey/<topic>`
remote-tracking refs. For example, inspect a task with
`git log HEAD..hey/<topic>` and integrate it when you're ready.

Sync never copies uncommitted changes, merges branches, propagates branch
deletions, or overwrites a non-fast-forward tracking ref. `project status` can
flag paths changed by both sides; a shared path isn't necessarily a merge
conflict. After seeding, the client only sends fast-forwards from a base both
sides know; a rewrite or a merge of unrelated histories stops that upload.
Transfers are capped at 64 MiB. Native sync requires the original repository
without any Git remote and does not support shallow repositories. Projects
with a Git remote still use that remote, and `[sync]` remains one-way file sync.

## Project instructions

`hey` gives the model the [AGENTS.md](https://agents.md) files other agents share, which tell it
how a project is built, tested and written:

- `~/.agents/AGENTS.md`, for every project
- `AGENTS.md` in each directory from the repository root, the nearest holding `.git`, down to
  the working directory; a directory with none offers its `CLAUDE.md` instead. Outside a
  repository, only the working directory's.

They are appended to the system prompt farthest first, each under its path, at most
`[instructions] max_bytes` (32 KiB) of them together. They are read when a conversation starts
and kept for the whole of it, so the provider's prompt cache keeps working; edits count from the
next conversation. `/init` asks the model to explore the repository and write its `AGENTS.md`,
or update the one there. With a remote, instructions are the host's, from where `hey --serve`
runs.

```toml
[instructions]
# enabled = false                  # give the model no AGENTS.md
# max_bytes = 65536
```

## Memory

The model calls `recall_memory` when it needs earlier context. Nothing is put into its prompt
by default. The tool can search all visible memory or select one scope:

- **User**: lasting personal facts, preferences, machines, and projects that are useful across
  conversations. Add or edit these with `/memories`, or start a prompt with `User memory: <note>`.
  Only that first line is sent to the background learner, which can add or revise personal facts.
  Ordinary task prompts are never promoted to the personal list. Existing personal memories stay
  as they are until edited or forgotten.
- **Project**: start a prompt with `Project decision: <decision>` to make the decision searchable
  across conversations in the current Git workspace. Checkouts with the same unambiguous network
  remote share decisions; other checkouts are scoped by machine and repository location. If no
  workspace is known (for example, in a remote conversation started without project metadata),
  the decision stays in the task.
- **Task**: short excerpts of earlier user prompts in the current conversation and workspace.
  Start a prompt with `Task decision: <decision>` to label it as a decision without sharing it
  with other conversations. A marker applies only to the text on its first line.

Project and task results are keyword matches, labeled with the original thread and run. The
index takes short quotes from newly answered user prompts, not assistant text, tool results,
attachments, or steering. The bounded index (`memory-history-v1.json` in the sessions directory)
is local to the host and is not backfilled from old transcripts. Compaction leaves it intact.
Rewinding, reopening a saved prompt for editing, or deleting a thread invalidates that thread's
index entries. The index is a search aid, not a way to archive decisions permanently. Like the
rest of the host, it has one user identity; all clients with the shared token act as that user.

Personal memories closest in meaning to the query are found by vector search (up to `recall`).

Embeddings come from a local [Ollama embedding model](https://ollama.com/search?c=embedding),
`qwen3-embedding:0.6b` by default (`ollama pull qwen3-embedding:0.6b`), on the daemon
`[providers.ollama]` names, else `OLLAMA_API_BASE_URL`'s, else `localhost:11434`. Each memory is
embedded once, the first time a search needs it. Until there are more memories than `recall`,
every recall gives all of them and nothing is embedded; if the model cannot be reached, a
recall gives the newest and says why.

Memories are kept as a Markdown list (`memories.md` in hey's data directory) that you can read and
edit, with their embeddings beside it in `memories.vectors.json`. With a remote, they are the
server's.

`hey --memories` or `/memories` lists them, newest first:

| Keys | Action |
| --- | --- |
| ↑ ↓, `j` `k`, `g` `G` | Move |
| Enter, `e` | Edit the memory in place; Enter saves it, Esc leaves it as it was |
| `n` | Write a new memory |
| `d` | Forget it, after you confirm with `y` |
| `/` | Filter; Esc clears it |
| `q`, Esc | Close the list |

Text is edited with the keys of `[editor] mode`; see [Keys](#keys). A memory hey forgets while you edit it is saved anew with your words.

```toml
[memory]
embedding_model = "ollama/embeddinggemma"   # another embedding model
model = "openai/gpt-5.4-mini"               # a cheaper model to decide what to remember
recall = 20
# enabled = false                           # turn memory off
```

## Editor integration

Run `hey --acp` as an [Agent Client Protocol](https://agentclientprotocol.com) agent in
[Zed](https://zed.dev/docs/ai/external-agents#custom-agents) or another ACP-compatible editor.

## Desktop client

The [Tauri desktop app](desktop/README.md) connects to a hey host from macOS,
Windows, or Linux. It shares conversations and the outbox with other clients,
streams replies and tool activity, and supports plan review and prompt editing.
From the repository root, build and install it with `nu install.nu`.

## Android client

The experimental [native Android client](android/README.md) opens existing remote
threads, sends replies in them, follows terminal-started runs, and answers in-app requests.
It connects to a hey host over private HTTPS.

## Remote hosting

`hey` can run the agent on another machine, such as a home server, which keeps the conversations.
Start a conversation on your laptop, close it, and continue it from your desktop. A running answer
carries on without a client. Opening the conversation elsewhere replays the answer so far, then
follows it live. Tool calls that need confirming wait until any client answers them.

Every terminal showing a conversation shows each answer in it as it streams, whichever terminal
asked, and the messages any of them steers it with. Several conversations can answer at
once. The status at the right of the prompt counts the others: a spinner for those answering, and
a blue dot for those that finished while no terminal was showing them. `/threads` marks them the
same way.

On the server, set the address and run `hey --serve` in the directory the agent should work in:

```toml
[server]
listen = "0.0.0.0:7700"
```

The first start generates a token and says where it saved it, `hey/server-token` in the data
directory (`~/.local/share` on Linux). Clients need that token.

On each client, name the server and make it the default:

```toml
remote = "fermi"

[remotes.fermi]
url = "http://fermi:7700"
```

The first time a client connects, it asks for the token and keeps it in the system keychain. Where
there is none, as on a server without a desktop session, it keeps it in a private file in the data
directory.

To manage the token yourself, set `token_file` on both sides, or `token`, which may name
environment variables. A `token_file` in a folder synced between your machines needs no copying:
the server generates the token there, and clients read it from their copy.

```toml
[server]
token_file = "~/Sync/hey-token"    # or token = "${HEY_TOKEN}"

[remotes.fermi]
url = "http://fermi:7700"
token_file = "~/Sync/hey-token"
```

With a remote, everything about the agent comes from the server's config and environment: model
API keys, tools and their permissions, MCP servers and where conversations are saved. The client
chooses the model and thinking level per run (`/model`, `/think`, which then last only the session,
since the server's config sets the defaults) and keeps its own display and editor settings.
`hey --local` runs the agent on the client instead.

The model is told that its tools act on the server, and which machine and directory you are on,
so it does not look for your files on the server; mention them with `@` to attach them.

The server runs tools for anyone holding the token and does not use TLS. Reach it over a private
network such as Tailscale, WireGuard or an SSH tunnel, or behind an HTTPS reverse proxy.

A proxy that wants its own credentials, such as Cloudflare Access in front of a Cloudflare Tunnel,
gets them from `headers`, sent with every request. Like `token`, they may name environment
variables. A quiet stream carries a blank line every 30 seconds, so proxies keep it open through
long tool calls. When the stream of a run breaks, or stays silent for a minute, the client follows
the run again from the last event it got, retrying for about a minute; the server keeps a finished
run for 5 minutes for a client that comes back late.

```toml
[remotes.fermi]
url = "https://hey.example.com"
headers = { CF-Access-Client-Id = "${HEY_ACCESS_ID}", CF-Access-Client-Secret = "${HEY_ACCESS_SECRET}" }
```

A run lives in the server's memory until it finishes and is saved. Restarting the server loses an
answer in progress, but not the conversation before it.

### Machine runners (pilot)

A hosted agent can read bounded text files from an enrolled macOS, Linux, or Windows machine
without an interactive client sharing the conversation. Shell commands require a separate opt-in.
Enable runners on the host with
`hey --serve --runner-registry FILE` and start the enrolled machine with `hey --machine-runner FILE`.
The broker listens separately on `127.0.0.1:7701` and uses a distinct runner token. See the
[machine runner guide](MACHINE-RUNNERS.md) for enrollment, HTTPS proxy setup, service examples, and
revocation.

## Markdown files

Every conversation is also kept as a Markdown file that hey redraws after each write to the
conversation's log, as the answer is saved, compacted or forked, so a file open in an editor, `bat`
or Obsidian (which opens Markdown outside a vault) follows the conversation. The log stays the
source of truth: the file holds what `/copy-all` copies, under YAML front matter (`title`, `thread`,
`started`, `tags`), and editing it changes nothing. Deleting a conversation deletes its file.

```toml
[sessions]
markdown = true                      # false keeps no files
markdown_dir = "~/Notes/hey"         # default: <data dir>/hey/markdown, named <thread id>.md
```

Point `markdown_dir` at an Obsidian vault folder to browse threads there. On a remote host the
files are on that host.

## License

[MIT](LICENSE)
