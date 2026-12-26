import type { Activity } from './protocol';

export type DesktopNotification = 'action' | 'completion';

// The activity endpoint sends full snapshots, including on reconnect and heartbeat.
// Compare only successive snapshots from the same subscription and show at most
// one alert per update, preferring something the user can act on.
export function activityNotification(before: Activity | undefined, after: Activity): DesktopNotification | undefined {
  if (!before) return;
  let completion = false;
  for (const [thread, next] of Object.entries(after)) {
    // Attended: some hey client had the focus when this happened.
    if (!next.run || next.archived || next.attended) continue;
    const prior = Object.hasOwn(before, thread) ? before[thread] : undefined;
    if (prior?.archived) continue;
    const sameRun = prior?.run === next.run;
    if (next.status === 'asking' && (!sameRun || prior.status !== 'asking')) return 'action';
    if (next.status === 'unseen' && (!sameRun || prior.status === 'running' || prior.status === 'asking')) completion = true;
  }
  if (completion) return 'completion';
}
