# Agent harness audit follow-through

## Desktop workspace UX

- [x] Group Settings by device and host; add Tasks, Memories, Projects, and a tools inventory; make response actions and activity easier to find.
- [x] Verify the task endpoint against an isolated worker and exercise the desktop flows in Playwright. Tasks require an updated host and are read-only.
- [x] Add connection recovery and cross-browser CI; refine connection setup, archive navigation, anchored menus, focus, and progressive disclosure in manager dialogs.
- [ ] Before release, prevent draft/attachment loss in edit, send, and queue withdrawal flows; exercise attachment round trips against a real host.
- [ ] Smoke-test the packaged app in macOS WKWebView and Windows WebView2, including VoiceOver/Narrator and Windows contrast settings. Set up signed, verifiable distribution and a host/desktop compatibility gate.

## Windows machine runner

- Goal: run an enrolled `hey --machine-runner` natively on Windows with bounded reads and separately opted-in shell execution.
- Reproduced: the previous Windows binary rejects runner mode before enrollment.
- Verification: Linux Rust checks, Windows-target checks, then a native Windows CI run and an enrolled `imkant` smoke test when its client can lend tools.

**Goal:** Make delegation, workspace routing, tools, artifacts, and continuity easier for models to use. Check each change against a recorded failure shape or a regression test. Keep approvals and undo intact; don't change the live host merely by changing the checkout.

- [x] Accept missing, null, empty, and whitespace-only subagent IDs as launches; preserve real follow-up IDs. Regression reproduced before the fix and passed afterward.
- [x] Canonicalize aliases before tool policy, client directory grants, and undo. Reproduced the grant and undo regressions and verified both fixes.
- [x] Isolate per-project tool rules and approvals, including for subagents, and refresh workspace instructions at run start.
- [x] Use lossless MCP permission identities, deny impossible gateway routes, and reserve `builtin`.
- [x] Preserve pending reconnect/restart work across startup failures; admit only the same pending wake.
- [x] Repack first native-sync task downloads against a verified local base without conflating it with the tracking ref.
- [x] Separate the model-facing launch and resume schemas; pass resolved project metadata to subagents. Live smoke on fermi after the user's deploy: three workers returned reports with nonempty IDs; exact-ID `resume_agent` returned the requested prior commit hash.
- [x] Save subagent task reports independently of conversation compaction and host restart. `spawn_agents` and `resume_agent` wait by default; `wait: false` returns task IDs for `join_agents`. Unfinished work is interrupted at parent turn end or restart, never replayed. Regressions cover waiting, storage failure, and report recovery.
- [x] Share selected image artifact references when launching or resuming a subagent; unselected media stays in the parent conversation.
- [x] Live Copilot Responses smoke on an isolated local worker: delegated one selected PDF with `wait: false`, joined the OCR report twice, then retrieved the saved report again after restarting only the test worker. Also compared two rendered PDF pages by image handle and read their distinct markers.
- [x] Guard against repeated unchanged reads and deterministic failures; deduplicate inline images, keep more distinct images within the byte cap, and remove reread-loop advice.
- [x] Fix desktop attachment draft races and prevent lossy image steering; unit, build, and Chromium regression tests passed.
- [x] Add bounded page-by-page text extraction for existing local PDFs via `read_pdf` and Poppler.
- [x] Compare selected images from attachments and admitted tool results via scoped, bounded artifact handles. Present images according to model and adapter capability without altering saved history.
- [x] Upload PDFs up to 512 KiB from terminal/editor and desktop/Android pickers. `inspect_pdf` reads selectable text, renders a vision-ready page, or runs Tesseract OCR; workers can inspect only PDFs explicitly shared with them. Protocol 2 requires updating host and clients together. Handles live in the host cache and must be reattached after expiry.
- [x] Verify Poppler rendering and Tesseract OCR end to end using a signed Fedora Tesseract 5.5.5 binary in the test path. Android unit, lint, and debug build passed with a protocol-2 immediate/queued PDF regression; desktop unit, build, Tauri, and Chromium checks passed. Physical-device PDF pickup and production rollout are not part of this verification.
- [x] Add bounded `read_many` using the single-file read policy and checking all requested directories.
- [x] Advertise object gateway arguments on Copilot Responses while keeping the legacy executor compatible. Live smoke: both object `mcp_call` and the typed tool activated by discovery read the same PDF marker.
- [x] Add bounded transactional `move_many`: validate all pairs before mutation, use atomic no-replace renames, and roll back in reverse order. Verified collisions, rollback interference, client directory scope and permissions, old-client routing, and host undo. Not crash-atomic; requires existing destination directories on the same filesystem.
- [x] Add explicit `write` modes and stale-edit recovery. Verified no-clobber creation (including concurrent requests), overwrite refusal for missing targets, stale refusal and reread/retry, client directory exclusions, legacy write rejection, and host undo. The final version check and rename are not a filesystem-wide compare-and-swap.
- [x] Activate typed deferred tools for the current run. Check underlying tool identity, permission, plan-mode eligibility, and concurrency at dispatch; preserve client checks and the legacy gateway.
- [x] Surface structured failure/refusal/skip codes from Rig's tool results; page oversized gateway and web text with `continue_output` instead of rerunning the originating tool. Pass the returned `continuation` object unchanged until it is absent. Each agent run keeps cursors for its last 32 spills; the full spill file remains available via the usual file tools and approvals. The limiter does not page image blocks or change intrinsically paged built-ins.
    - Activated MCP aliases use the existing `mcp__` prefix and share the output limiter with legacy gateway calls. Rig dispatch skips use the generic `skipped` code; legacy client-relayed string errors arrive as `other`.
- [x] Keep activated skill identities (owner, source, directory, and SKILL.md digest) across saved compactions. Resolve bundles on their owner without bypassing file approvals. Large catalogs use a prompt-ranked shortlist with paginated full discovery. Regressions cover repeated compaction, client exclusions, wrong-owner and stale-version rejection, and the full fallback.
- [x] Preserve memory provenance and continue learning with bounded fallback when embeddings are unavailable.
- [x] Scope recall to the host user's personal memory, the current Git project's explicit decisions, and the task's user excerpts/decisions. Use source-labeled, bounded history that survives compaction without searching raw logs; invalidate it when the source is edited, rewound, or removed.
- [x] Separate stable policy, workspace, and request-local context. Remove duplicate rendering and tool enforcement instructions; enforce image count, encoded image size, request bytes, and estimated input tokens at provider dispatch. Replayed the audit's unchanged-read workflow and checked cacheable prefixes and encoded payloads for Anthropic and Copilot Responses.
- [x] Run offline Anthropic/Copilot adapter replays and a bounded live benchmark on synthetic fixtures. Copilot Responses PDF delegation completed twice (8.17/8.63 s wall; 4,432 cached input tokens reported on each of four parent calls in both runs). Copilot GPT and Claude read-loop runs completed in 7.10/5.52 s, each with three executions and one blocked call. Timings are local end-to-end including provider calls, not network-only latency or a representative success-rate estimate. The first PDF run exposed a strict-tool skill placeholder loop; normalized the observed zero/blank placeholders and verified recovery. No production service was restarted for the new audit builds.

**Verify:** `cargo fmt --check`, `cargo build --locked`, `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings`, and client-specific checks when changing client behavior.

# Desktop client

**Goal:** A Tauri desktop workspace for the existing remote hey host, with the Subthread/Writeback window shell and the same conversation and outbox behavior as the other clients.

**Done:** macOS window clip and traffic lights match Writeback (29pt continuous corners, lights centered 27pt from the top, 20pt apart). The 8pt-inset sidebar has a single sliding toggle and a resizable dock. The transcript scrolls under a 64px feathered blur/tint. The workspace includes remote history and streaming, conversation management, tool input/output and diff review, draft isolation, edit/branch, model choices, attachment picking, approvals, and the shared queue. It builds and installs as `~/Applications/Hey.app` on turing.

**Verify:** `cd desktop && npm test && npm run build && npx playwright test && cargo test --locked --manifest-path src-tauri/Cargo.toml`. Native packaging: `nu desktop/install.nu`. The browser tests use mocked IPC; the app can connect to fermi using the turing CLI profile. Windows executes the NSIS installer in the Desktop Actions job.

**Conversation notifications:** Desktop has default-off OS alerts for live attention and unseen results while connected and unfocused. Frontend and Rust checks and Chromium Playwright tests passed. Actual OS banner delivery has not been verified. This is not closed-app push.

**Next:** Verify the Windows install job and collect hands-on feedback. Terminal-only facilities and persistence of GUI-entered credentials remain outside this milestone.

# Android client

**Verified:** The signed 0.2.2 app on the physical Pixel 10 opened and continued two saved fermi threads over private HTTPS, and answered a terminal-started request after backgrounding. The emulator verified draft isolation and catching up after a network drop.

**Refined in 0.3.2:** Ordered live and saved replies with separate activity summaries and compact command/file-change groups that open a review sheet. Plan mode lives in thread Options; the Markdown proposal sheet supports feedback. Running indicators animate in the thread and list. Steering messages are inline, pending messages are editable, and active runs can be stopped or interrupted with a follow-up. Android keeps the current screen visible and gives reconnecting one second before displaying a warning on wake. The server dialog separates the default model from the network address. The signed release is installed on the Pixel; the live plan/feedback/approval flow and saved activity were exercised on the emulator.

**Verified in 0.3.3:** On the signed emulator release, opened saved thread A, switched to B and sent a context-dependent follow-up, returned to A and sent a different context-dependent follow-up, then reopened B and saw its saved reply. Each prompt appeared once under its original thread ID and no new thread was created. Also verified the slash picker, changing and clearing a goal on the same active run, and the Send dialog preserving a draft on cancel. The signed release was streamed to the physical Pixel; its accessibility inspector failed, so this release’s two-thread acceptance test is verified on the emulator, not the Pixel.

**Verified in 0.3.4:** On the signed emulator release against the older live host, a 43-entry fixture opened at the newest reply and scrolling back exposed its earliest reply without changing the saved transcript. Repeated the two-thread switch/continue smoke successfully. Rust and Android wire tests cover server-sized pages, stable existing rows when older pages are inserted, and the fallback for older hosts. Deployed `ec6594f` to fermi on 2026-12-16. The live private endpoint returned 40 recent entries and five older entries for the 45-entry test thread; together they matched the unpaged snapshot exactly. On the physical Pixel 10 running signed 0.3.4, opening that thread issued `history_limit=40`, and scrolling issued a separate `history_before=5` request and rendered its original “Second track ready.” reply. The Pixel also switched across both saved threads via the list, continued each with a context-dependent reply (`maple` and `birch`), and reopened the first to display its new reply. Fermi saved each follow-up exactly once under its original thread ID and created no new thread.

**Refined in 0.3.5:** After inspecting ChatGPT on the Pixel and referencing Codex Remote and Happier, Android uses a slide-out conversation drawer, icon statuses, a quieter transcript, and a single composer action for Send, Stop, or Run. Plan mode stays available through `/plan`; the Options button is gone. The emulator verified switching through the drawer, retaining drafts, and moving between Stop and Send in the same position. Both + and `@` opened Android’s file picker; a text attachment sent through the live host produced the expected answer from its contents. The signed release was streamed to the Pixel. Android unit tests, lint, and release build passed.

**Photo delivery verified in 0.3.5:** In the signed emulator release against live fermi, selected two distinct PNG images through Android’s document picker. One was sent directly; the other stayed visibly queued while an active run waited for approval, then dispatched after that run finished. Fermi saved each image on its own user turn in the same thread, with SHA-256 matching the selected file. The model read the different codes visible only in the two images. No app or server changes were needed for this verification.

**Outbox verified in 0.3.8:** In the signed fermi emulator build against live fermi, three drafts queued while a run waited for approval. Two identical steering messages reached that original run before queued work started. The first queued reply then held for approval; Interrupt and send submitted the new draft before the two remaining queued replies, which kept their original order. Each submitted prompt was saved once in the existing thread. The queue is still local and dispatches when its thread is open in the foreground. Pixel installation of this build is pending.

**New chat verified in 0.3.9:** The signed emulator build opened directly to the new-chat composer with the drawer closed. Typing a draft, opening an existing conversation, and choosing New chat restored the draft without creating a server thread. Sending created a new thread on live fermi, saved one user prompt, and displayed the reply. Choosing New chat again opened a blank composer.

**Action review:** Android now presents shell output in a terminal panel, shows syntax-highlighted write/edit previews with diff markers, and opens individual tool calls from live or saved activity summaries. Android debug build, unit tests, and lint passed; visual verification is pending.

**Conversation notifications:** Android has default-off OS alerts for live attention and completion while backgrounded for up to five minutes. Debug and release builds, Android unit tests, and lint passed. No background service or push integration in the app; closed-app alerts still use host ntfy. Device delivery has not been verified.

**Next:** Durable drafts and queues, and notification deep links are separate milestones.
