# Android handoff milestone

**Goal:** A signed native client opens a shared thread, follows a terminal run, recovers after a disconnect, and answers a request.

**Done:** Compose Material 3 Expressive app, searchable threads, saved and live transcripts, cursor replay and snapshot recovery, and in-app decisions bound to the exact run. Rust/Android share a wire contract fixture. Android build, tests and lint pass; a signed release was installed and launched on the Pixel 10.

**Next:** Enable private HTTPS Serve on fermi, deploy the run-scoped approval route, then complete the real-thread test on the Pixel. The existing public tunnel and credentials are unchanged. Keep later work (composer, rich transcript, and notification deep links) separate.
