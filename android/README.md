# hey for Android

This experimental native client opens existing hey threads, sends replies in them, follows terminal-started runs, and answers in-app questions and plan or directory requests. It uses the same server transcript as the terminal. Drafts are kept per thread while the app is running; you can draft during an active run and send once it finishes. The app opens to a fresh composer. Use **New** in the conversation drawer or **New conversation** in a conversation’s menu to return to it. Its draft stays on the phone while you browse older threads, and a new server thread is created only when you send. Drafts are kept in app memory, not across a process restart. Tool approvals that would allow execution remain in the terminal, where the arguments can be reviewed.

Replies show text and activity in order. Mermaid fences and LaTeX (`$…$`, `$$…$$`, `\(…\)`, or `\[…\]`) render locally once their reply section finishes streaming. Unsupported diagrams keep their source visible. Background steps use compact, non-expandable summaries. Tap a command or file-action group to open its output and change previews. Open the conversation drawer with the top-left icon; wide screens keep the list alongside the chat. The list shows a spinner for running work, an attention icon for questions, and a dot for unread replies. The composer uses one action slot: Send for a draft, Stop during an active reply with no draft, and Run for a slash command. Sending a draft during a reply opens a dialog to queue, steer, stop and send now, or stop and keep the draft. Queue multiple drafts in order; steering goes directly to the active reply without waiting for the queue. Stop and send now puts the draft ahead of the existing queue. Tap the outbox count to inspect, edit, or remove pending items. Stopping without sending pauses queued replies until you tap Resume. Pending messages stay visible in the app, and you can edit queued replies or take back steering that the model has not received yet. The local queue dispatches while its thread is open in the foreground. A proposed plan opens in a Markdown review sheet; approving it starts work, while requesting changes sends feedback without leaving Plan mode.

Type `/` at the start of the composer to see supported commands. Pick a suggestion to insert it without running it, then use **Run**. `/goal <condition>` sets the conversation’s goal on the host, for every client and for the current reply, without interrupting it. **Goal** shows at the top while one is set. Use `/goal clear` to clear it. `/compact [focus]` requests compaction during a reply, `/stop` stops a reply, and `/plan on` or `/plan off` changes Plan mode between replies. Use `//` to send a literal leading slash.

Tap **+**, or type a standalone `@` and choose **Attach a file or photo**, to open the attachment menu. **Photos** opens Android’s photo picker with multi-select, **Camera** takes a photo, and **Files** opens Android’s document picker with recent items and search. Selected photos and documents appear as removable previews in the composer. The app reads only the items you choose. Add a message before sending. UTF-8 text files, images, and PDFs up to 512 KiB are supported; large photos are reduced to fit the server request. PDF uploads require a protocol 2 host. An attachment stays with a queued draft, but the Android app does not send attachments as live steering.

Threads open at the newest 100 saved entries. As you scroll back, the app prefetches up to 100 more entries when you come within 24 visible transcript rows of the oldest loaded page. Use the down arrow above the composer to jump to the latest message. This does not change the conversation or what the model can see. On older servers, the app still displays history in pages, but downloads the full snapshot once per refresh because those servers cannot send partial history.

## Notifications

In the conversation drawer, open **Server settings** and switch on **Notifications**. Allow notifications when Android asks. When you are away from hey, it can show an OS alert if a run starts waiting for input or finishes with an unseen result. Nothing is shown if any hey client, on any device, was focused at that moment. Alerts don’t include conversation titles, messages, or tool arguments. Tapping one opens the conversation.

With push set up, the host sends these alerts, so they arrive even when the app is closed. Without it they are best-effort: hey follows activity for up to five minutes after you leave, and Android can suspend the app sooner. Old activity isn't replayed as alerts on reconnect.

The same switch registers the phone for push, which also carries the alerts hey sends with its `push_notify` tool. Tapping one opens the conversation it names. This needs a build with your Firebase project's `app/google-services.json` (ignored by git; without it the app builds with push off) and a host with [`fcm_key_file`](../GUIDE.md#notifications) set. Settings shows whether push is working. The alert's title and message pass through Google.

## Build and install

Use JDK 17+, Node.js 22.12+ with npm, and Android SDK Platform 37 with Build Tools installed. Gradle bundles the locked Mermaid and KaTeX dependencies into the APK; they are not downloaded at runtime. Configure `ANDROID_HOME` or Android Studio's local SDK path.

```sh
cd android
./gradlew assembleDebug testDebugUnitTest lintDebug assembleRelease
```

The release APK is unsigned by default. Sign with your own **release** key (keep it outside the repository), verify, then install the signed artifact:

```sh
apksigner sign --ks /path/to/hey-release.p12 --ks-key-alias hey-android \
  --out app/build/outputs/apk/release/hey-release.apk \
  app/build/outputs/apk/release/app-release-unsigned.apk
apksigner verify app/build/outputs/apk/release/hey-release.apk
adb install -r app/build/outputs/apk/release/hey-release.apk
```

## Connect

Use a trusted HTTPS endpoint. For a Cloudflare Tunnel protected by Access, create a service token and allow it in the Hey application's **Service Auth** policy. Enter the public HTTPS address and the **Token**, then expand **Cloudflare Access (optional)** and enter the service token's Client ID and Client Secret. The app sends all three credentials to that server only and does not follow redirects. No client VPN or inbound origin port is needed.

For a private endpoint, leave the Cloudflare fields blank. For example, on a Tailscale host with HTTPS Serve enabled and hey listening locally on `127.0.0.1:7700`:

```sh
sudo tailscale serve --bg --https=8443 http://127.0.0.1:7700
```

Use the tailnet HTTPS URL printed by Serve, connect the phone to that tailnet, and enter the server's hey bearer token. This is the token used by `hey --remote`, **not** a Cloudflare service credential. Do not use Tailscale Funnel or put the token into a URL, shell history, or a synced note. The app encrypts the Hey token and any Cloudflare credentials with Android Keystore and does not persist transcripts. Forgetting the server removes the phone's stored credentials, but does not revoke either token.

The phone uses the host's default model and thinking settings. New hosts recognize the Android surface; older v1 hosts can still serve threads and accept replies. Failed sends are never automatically retried; check the thread before resending an unconfirmed draft.

For approvals, the server must include `POST /v1/threads/{id}/runs/{run}/approvals/{approval}`. The app deliberately does not fall back to the older route: approval IDs can repeat across runs, so a delayed decision must name its run.

## Handoff smoke test

1. Open a shared thread on the phone and resume the same thread in the terminal.
2. Start a harmless run in the terminal and confirm the phone receives the prompt and answer.
3. While it streams, background the app or interrupt the phone's network. Return and verify the answer catches up without repeating text. After completion the app replaces the live tail with the saved transcript.
4. After the run ends, reply from the phone and verify the terminal shows the message and response in that same thread. Open another thread and return to check both history and draft isolation.
5. In a disposable thread, ask hey to call `ask_user` with “Continue?” and two benign choices. Answer on the phone and verify the terminal continues and the request disappears. Repeat with the terminal answering first to check that the phone is no longer waiting.

`HandoffTest` uses the same wire fixture checked against Rust serialization in `src/protocol.rs`, including an unsigned 64-bit run ID, a broken stream, a duplicate cursor, and a conflicting approval.
