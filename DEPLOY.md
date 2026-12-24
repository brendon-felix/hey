# Live upgrades with a shared outbox

Build and stage the release before changing the running service. Do not copy a live session store into a test instance; use an isolated store for tests. The shared journal is `outbox.json` in the session store and must stay with that store across upgrades and rollback.

1. Check that the staged binary and rollback binary are available. Confirm that the clients in use have no entries left in their old, client-only queues; those entries cannot be migrated by restarting the host.
2. From an authenticated operator session, `PUT /v1/drain` with JSON `true`. `GET /v1/drain` returns `{ "draining": true, "active_runs": N }`. The count includes follow-ups that are settling a delivery claim. New runs and queued dispatch are blocked; existing streams, approvals and queue changes stay available.
3. Wait for `active_runs` to become zero. Do not stop or reject a pending approval just to deploy. If the wait times out, `PUT /v1/drain` with JSON `false`, leave the old binary serving, and report the blocker. If the current host does not yet support drain, coordinate a maintenance window, finish existing runs and stop clients from starting more before the initial upgrade.
4. From a process outside `hey.service` (for example a detached systemd unit), atomically swap in the staged binary and restart. Do not run the restart from a foreground agent tool inside the service. Start only one host against the store.
5. Check health, authenticated outbox reads, and that the replacement is serving. A clean restart resumes undispatched follow-ups. A claimed item whose delivery could not be confirmed is retained as **Needs review**, not resent. Steering for a dead run is retained for review, not injected into another run.

A system service has no user session, so `systemctl --user` fails in the agent's shell. If the service's user has lingering enabled (`loginctl enable-linger`), give the service `XDG_RUNTIME_DIR=/run/user/UID` and `DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/UID/bus` in a drop-in.

If rollback is necessary, keep the journal untouched. An older binary cannot read or dispatch the shared outbox. Do not send queued items manually on the old binary unless you have checked what was already delivered and reconciled the journal first.
