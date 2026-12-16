# Android handoff milestone

**Goal:** A signed native client opens and continues shared threads, follows a terminal run, recovers after a disconnect, and answers a request.

**Verified:** The signed 0.2.2 app on the physical Pixel 10 opened and switched between two saved fermi threads over private HTTPS, sent a follow-up that recalled earlier context, displayed the Markdown reply, and answered a request in a terminal-started run after backgrounding. The prompt was saved once in the same thread. Pixel screenshots confirmed the composer and Send stay above the keyboard. The signed emulator run also verified per-thread draft isolation and catching up after a network drop without duplicate text.

**Next:** Starting new threads, durable drafts, and notification deep links are separate milestones. Existing public hosting and credentials were not changed.
