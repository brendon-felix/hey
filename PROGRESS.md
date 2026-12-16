# Android handoff milestone

**Goal:** A signed native client opens a shared thread, follows a terminal run, recovers after a disconnect, and answers a request.

**Done:** Compose Material 3 Expressive app, searchable threads, Markdown history, live streaming with cursor recovery, in-app decisions tied to a run, and a per-thread composer that sends through the host without automatically retrying writes. Rust/Android share a wire fixture. A signed release has already launched on the Pixel 10. Fermi has a bearer-authenticated HTTPS listener on its tailnet via Nginx loopback and Tailscale TCP forwarding.

**Next:** Deploy the Android surface and run-scoped approval endpoint, then verify viewing and continuing real threads on the Pixel. Leave the existing public tunnel and credentials unchanged. Notifications and brand-new threads are separate milestones.
