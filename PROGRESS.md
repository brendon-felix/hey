# Android handoff milestone

**Goal:** A signed native client opens and continues shared threads, follows a terminal run, recovers after a disconnect, and answers a request.

**Done:** Compose Material 3 Expressive app with searchable threads, Markdown history, live cursor recovery, per-thread drafts, and requests answered in the app. Fermi serves the Android run surface and run-scoped approvals behind bearer-authenticated private HTTPS. A signed release on the Pixel 10 emulator opened and switched between real fermi threads, kept drafts separate, sent a reply using saved context, and answered a terminal-started request after backgrounding. Screenshot review caught a hidden composer; the safe-drawing inset fix keeps it and Send above the keyboard.

**Next:** Fast-forward turing without disturbing its local changes, sign the updated build with the Pixel's existing release key, and repeat the handoff on the physical Pixel 10 (locked/Tailscale offline at last check). Notifications and brand-new threads are separate milestones.
