# Android client

**Verified:** The signed 0.2.2 app on the physical Pixel 10 opened and continued two saved fermi threads over private HTTPS, and answered a terminal-started request after backgrounding. The emulator verified draft isolation and catching up after a network drop.

**Refined in 0.3.1:** Expandable terminal-style response activity for live and saved turns, a Work/Plan control, a Markdown plan-review sheet with feedback, and distinct thread badges. Android keeps the current screen visible and gives reconnecting one second before displaying a warning on wake. The server dialog separates the default model from the network address. The signed release is installed on the Pixel; the live plan/feedback/approval flow and saved activity were exercised on the emulator.

**Next:** Starting new threads, durable drafts, and notification deep links are separate milestones.
