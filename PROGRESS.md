# Android client

**Verified:** The signed 0.2.2 app on the physical Pixel 10 opened and continued two saved fermi threads over private HTTPS, and answered a terminal-started request after backgrounding. The emulator verified draft isolation and catching up after a network drop.

**Refined in 0.3.2:** Ordered live and saved replies with separate activity summaries and compact command/file-change groups that open a review sheet. Plan mode lives in thread Options; the Markdown proposal sheet supports feedback. Running indicators animate in the thread and list. Steering messages are inline, pending messages are editable, and active runs can be stopped or interrupted with a follow-up. Android keeps the current screen visible and gives reconnecting one second before displaying a warning on wake. The server dialog separates the default model from the network address. The signed release is installed on the Pixel; the live plan/feedback/approval flow and saved activity were exercised on the emulator.

**Verified in 0.3.3:** On the signed emulator release, opened saved thread A, switched to B and sent a context-dependent follow-up, returned to A and sent a different context-dependent follow-up, then reopened B and saw its saved reply. Each prompt appeared once under its original thread ID and no new thread was created. Also verified the slash picker, changing and clearing a goal on the same active run, and the Send dialog preserving a draft on cancel. The signed release was streamed to the physical Pixel; its accessibility inspector failed, so this release’s two-thread acceptance test is verified on the emulator, not the Pixel.

**Next:** Starting new threads, durable drafts and queues, and notification deep links are separate milestones.
