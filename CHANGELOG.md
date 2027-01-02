# Changelog

Versions follow [Semantic Versioning](https://semver.org). See
[STABILITY.md](STABILITY.md) for what counts as the public interface.

## Unreleased

- Offer the agent `threads` from the start. It was often called before `tool_search` had activated it, which also stopped every other call sent along with it. Its permission is unchanged.
- Alert the hey Android app through Firebase when a conversation finishes unseen or waits for you, even when the app is closed. Before, those alerts stopped about five minutes after you left it. Update the host before the app; an older app can show an alert twice in those five minutes.
- Submit with `--background --no-alert` to skip the phone alert when the answer ends, for scripts that send their own. A question still alerts. Update the host as well as the client.
- Reach more of Hey Desktop with macOS Voice Control: a Conversation menu sends, stops, toggles plan mode, shows tasks and sets the Vim mode; conversation action buttons are always visible; and the composer is named "Message Hey", as it reads. Recognize more forms of dictated text in Vim's Normal mode.
- Keep the agent's initial toolbox smaller: `download`, `image_search`, `compare_images`, `inspect_pdf`, `runner_read` and `runner_exec` are now found with `tool_search` when needed, while `read_pdf` and `todo` are offered from the start. Their permissions are unchanged.
- Choose the shell the agent's `shell` and `spawn_process` use with `[tools] shell`, such as `["nu", "-c"]`. The agent is told which shell each machine uses. Update the host as well as the client before setting it on a client.
- Allow MCP tools that run a different shell from the built-in one, such as `nu:evaluate` where `shell` runs `sh`. They are refused only on a machine whose built-in shell is the same.
- Set what the terminal shows when starting with `welcome_message`, in place of "Hey!". Empty shows nothing; `greetings = false` still turns off both it and "Bye!".
- Pause, resume and stop a response in the terminal with `/pause`, `/resume` and `/stop`, offered only while one is in progress. `/resume` still continues another conversation when nothing is answering or a conversation is named. Update the host as well as the terminal.
- Stream subagents' replies, as the main agent's are. On Copilot, Claude subagents no longer report being done when they only said what they would do next, nor fail when a reply takes minutes. A subagent whose connection drops tries again up to 4 times and goes on from its last step, and one that still fails keeps its work for `resume_agent`.
- Stop subagents ending early. One whose model does not take the thinking level asked for runs at the model's default, with a notice, instead of failing at once; and an agent that ends its reply while subagents still work is sent back to join them, rather than interrupting them.
- Type everywhere in the terminal with the editor `[editor] mode` sets, Vi and Helix included: answers to the agent's questions, plan feedback, waiting messages, a remote's token, and the filters and fields of pickers and full-screen lists. In Vi and Helix mode, Esc leaves insert mode first and closes from normal mode.
- Alert only when no hey client is focused. The terminal, Hey Desktop and Android tell the host whether they are focused and which conversation they show. An answer that ends in front of you is read at once on every device, and one that ends while you look elsewhere stays new until you open it. Update the host and all clients to get this.
- Edit up to 16 files in one call with `edit_many`. It checks every edit before writing anything, names every file that needs fixing, and puts back earlier files if a write fails. It uses the `edit` permission and supports host undo. Hooks match whole tool names, so add `edit_many` to a matcher such as `write|edit`.
- Send push alerts to the hey Android app through Firebase, even when it is closed, and open the conversation an alert names. Set `[notifications] fcm_key_file` on the host.
- Run up to 16 jobs at once on a machine runner, so one conversation's command no longer holds up another's. Update hey on both the host and the runner; with either older, jobs still run one at a time.
- Recover from more tool calls that were nearly right. Pause a shell command only when it is a lone one a built-in tool can fully replace, never a script, pipeline or redirection; name a missing working directory and the machine that has it; accept `machine` naming the host and point to `runner_exec` for an enrolled runner; ignore empty optional arguments; show the current lines when an edit is refused because the file changed; accept a shortened skill digest; and say why a tool search found nothing.
- Say what to do when a call names something that is not there: activate a deferred tool called before `tool_search` found it, suggest the closest skills or conversations, and tell apart a subagent that is still working, one no longer in memory and an ID that never existed. Skip an edit that changes nothing instead of refusing the others with it, and ignore optional arguments that hold only spaces.
- Show agents the real IDs of conversations in `threads`, `thread_message` and the messages they send each other, not only the time each started, which could not be used to find them.
- Fix `tool_search` finding nothing when `server` is empty.
- Keep syntax colors in file changes, marking added and removed lines with colored signs and a background tint. Show them side by side with `[display] diff_layout = "split"`, or in Hey Desktop under Settings → Appearance.
- Keep the outline responsive with long responses open: as an answer streams, only its new lines are highlighted and wrapped, and only rows that changed are redrawn.
- Keep each conversation's goal on the host: the terminal, Hey Desktop, Android and ACP show and use the same one, wherever it was set, and it outlasts restarts. A new or resumed conversation no longer inherits the goal of the one shown before.
- Show Hey Desktop focus rings only during keyboard navigation. The composer's ring clears on typing or Vim motions, and the conversation pane and Settings headings no longer have one.
- Show each queued or steering message exactly once in every client: it stays in the queue until the conversation shows it, and leaves the queue in the same update.
- Make Hey Desktop tool details compact and readable: adjacent calls of a kind open together, inputs sit with their output, and running calls stream live. Match parallel results to the call they answer.
- Simplify the Android app: a plain new-conversation screen, shorter setup, settings and plan review, and quieter pending messages.
- Simplify the terminal: `/help` groups commands by task, the outline and conversation list show fewer labels and keys, and `?` lists every key.
- Surface failed calls in desktop activity and organize the tool inspector around its target, outcome, and output.
- Use theme-aware tool labels and quieter paths across the REPL, outline, desktop activity, and Android action review.
- Support native Windows machine runners for bounded reads and separately enabled shell commands.

- Give Hey Desktop wider, soft-wrapped tool inspectors and expandable activity groups, including readable reasoning and nested live subagent actions.

- Keep Copilot replies going when it rejects an MCP tool schema: normalize open dictionaries and retry rejected direct tools through the existing gateway.

- Open WorkOS sign-in directly from Hey Desktop and use the prefilled confirmation link when available.

- Add opt-in WorkOS device sign-in for CLI remotes, restricted to an explicit host-side user allowlist.
- Sign in to OAuth MCP servers on the active hey host with `/mcp-login SERVER`: hey opens your local browser and reconnects the MCP server after sign-in, without SSH forwarding.
- Sign in to Streamable HTTP MCP servers with OAuth using `hey --mcp-login` and remove local credentials with `hey --mcp-logout`.
- Confirm queued follow-ups and steering from the saved conversation, even if the answer stopped or the host restarted before clearing its queue.
- Refresh Hey Desktop on macOS with system window corners, a flush sidebar, and a compact title bar that frosts on interaction or when content scrolls behind it.
- Soften the macOS title bar's frost so more of the content behind it remains visible.
- Shorten the README and move the full reference to the user guide.
- Compact and continue when an assembled model request exceeds hey's local context budget, if summarizing older history makes it fit.
- Use Copilot's reported model limits when available instead of falling back to a generic context budget.
- Fix `install.nu` failing to find the built Windows installer when the bundle path contains backslashes.
- Let agents distinguish the turn's reported submission origin from live tool-capable conversation followers and separately enrolled runners.
- Add separately approved, time- and output-bounded shell commands on machine runners that opt in on both the host and the runner.
- Pilot opt-in, read-only machine runners for hosted agents. An enrolled macOS or Linux runner can serve bounded text reads without joining a conversation. See the [machine runner guide](MACHINE-RUNNERS.md).
- Start subagents when a model supplies a blank optional agent ID instead of omitting it.
- Apply file-tool argument aliases before checking client directory grants and capturing undo state.
- Keep project tool rules and approvals scoped to their workspace, and refresh workspace instructions when a conversation resumes.
- Keep MCP permissions under the original server and tool identity; reject the reserved server name `builtin` and impossible gateway routes.
- Activate typed tools found by `tool_search` for the current run. Check the actual tool's permissions and concurrency classification, with `mcp_call` still available for older clients and as a fallback.
- Separate subagent launch from follow-up (`resume_agent`) and share the resolved project context with workers.
- Keep subagent task reports across restarts and let the parent opt into nonblocking task handles with `join_agents`.
- Preserve loaded skill identities across compaction, resolve bundled resources on their owning machine, and shortlist large catalogs without hiding full discovery. Accept empty optional skill placeholders from strict adapters.
- Recall indexed, source-labeled decisions and user excerpts within the current project or task. Require an explicit note to learn personal memory; learning still uses a bounded recent view when embeddings fail.
- Stop repeating unchanged reads and deterministic failures, and retain more distinct images within the same request byte budget.
- Compare image artifacts together by handle, explicitly share selected media with subagents, and present images only to models that can accept them.
- Keep workspace and per-turn details out of the system prompt and check request size, image count, and estimated input tokens before contacting the model.
- Merge asynchronous desktop attachment picks into the latest draft and keep image drafts out of steering, where images cannot be delivered.
- Preserve automatic continuation requests until a run is admitted, without letting stale requests consume newer ones.
- Keep the first native Git task download incremental when the client already has its verified base.
- Read excerpts from up to eight files in one call with `read_many`, using the same permission and directory checks as `read`.
- Extract bounded, page-labeled text from local PDFs with `read_pdf` and Poppler on the machine that has the file.
- Upload small PDFs in chat and inspect selectable text, rendered pages, or OCR by handle. This adds host/client protocol 2 for PDF attachments.
- Accept ordinary JSON objects for gateway arguments on Copilot Responses, with a legacy string fallback elsewhere.
- Give models structured tool failure codes and page through large gateway and web results without rerunning the tool.
- Move up to 32 files with `move_many`, which checks the whole batch, refuses overwrites, and rolls back earlier moves on failure. It uses the `move` permission and supports host undo.
- `write` defaults to non-clobbering `create`; use `mode: overwrite` to replace an existing text file. `edit` and `overwrite` refuse stale content on the machine executing the tool and explain how to reread and retry. Client-side writes from updated hosts require an updated client.
- Find original image URLs with `image_search` and save images or other files with `download` on the host or a connected client.

- Keep queued replies and pending steering on the host, visible across updated terminal and Android clients, and drain work before live upgrades.
- Remove follow-ups and steering from the visible queue as soon as the host takes them for delivery, without waiting for the reply to finish.
- Ask before quitting Hey Desktop only if unsaved local work would be discarded, not for unchanged forms or messages already queued on the host.

- On Android, keep fully received events when the next stream line ends mid-message so reconnect can resume from the last complete event.
- On Android, show terminal-style command output and syntax highlighting for file reads, code search matches, and file change previews. A small bottom-sheet icon marks summaries that open details. Tap an activity summary or long-press it and choose **View details** to inspect the individual calls.
- On Android, show expandable response activity, a dedicated plan review sheet, and distinct thread status colors. Give the connection a second to recover on wake before showing a warning.
- Add an experimental native Android client for following and continuing shared threads and answering in-app requests over private HTTPS.
- Add opt-in OS alerts for live conversation activity in Hey Desktop and Android, separate from push.
- Add opt-in `push_notify` alerts through ntfy that work without a connected hey client.
- Launch Windows stdio MCP servers without opening terminal windows.
- Keep local Windows runs alive after the terminal closes using a detached
  worker and a private named pipe. `--background` also works locally on Windows.
- Let agents send selective native alerts with `desktop_notify`, even without an
  open terminal on the desktop running the tool. Automatic answer-completion
  notifications are now opt-in; approval notifications are unchanged.
- Keep local runs alive after the REPL closes on macOS and Linux. Submit work
  from scripts and scheduled hooks with `--background`, and reopen it in `--threads`.
- A host and its clients announce a protocol version (`x-hey-protocol`) and
  refuse one that differs, with a message saying which side to update.
  Peers from 0.4 and before announce none and are still accepted.
- Removed GitHub Actions. Run checks locally; tags no longer build and
  attach release binaries automatically.
- Fixed every clippy warning; `cargo clippy -- -D warnings` is clean.
- Added SECURITY.md, CONTRIBUTING.md and STABILITY.md.
- Show the full, wrapped plan before asking for approval in the terminal.
- Load up to 14 stock tool schemas directly, including `project` and
  `spawn_agents`. Discover the rest on demand and prefer built-ins over
  equivalent MCP tools.
- Rank deferred tool search results across built-ins and MCP, favoring exact
  names and supporting `server:tool` queries and common built-in aliases.
- Preserve deferred tool arguments under strict schemas and keep machine
  routing out of host-only calls.
- Give each working subagent its own terminal preview, with its label in the
  header instead of on every activity line.
- Sync Git projects without a remote over the hey connection after explicit
  approval of the seed commit; keep host tasks in separate worktrees.
- Keep streamed previews out of interactive scrollback without hiding warnings,
  and show the latest todo list after the answer.
- Let agents list and load skills on connected clients through the `skill` tool,
  with a file-reading fallback for older clients.
- Apply terminal `/goal` changes to the reply already in progress, without
  waiting for another user message.
- Ask Copilot GPT models on the Responses API for reasoning summaries. In Outline,
  explain when no summary is available instead of showing an empty `0ms` block.
- Delay terminal REPL preview boxes for five seconds by default
  (`[display] preview_after_secs`) and fold quick activity into the summary
  without printing stray result footers.
- Keep routine REPL activity grouped, with a `Ctrl+X` hint for the outline.
  Show file-change outcomes and command exit status in compact scrollback,
  and make failed commands easy to find in the outline.

## 0.4.0

- Calls can name machines whose clients join a conversation after it started.
- Project discovery matches remotes across clients and merges duplicates.
- One config file serves a host and its clients: `[on.NAME]` overlays.
- Built-in tools run on Windows.
- MCP servers connect with `server/discover`, falling back to `initialize`.

Earlier versions: see the
[GitHub releases](https://github.com/brendon-felix/hey/releases).
