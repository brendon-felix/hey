import { useEffect, useRef } from 'react';
import { api, delay } from './protocol';
import type { Connection } from './protocol';

const client = crypto.randomUUID();
// The host forgets a focused client it has not heard from for 30 seconds.
const renewal = 10_000;

/**
 * Tells the host whether this window is focused and what it shows, so an answer
 * the user watched end is read at once and no other device alerts about it.
 */
export function usePresence(connection: Connection | null, selected: string | null) {
  const thread = useRef(selected);
  thread.current = selected;
  const wake = useRef(() => {});
  useEffect(() => { wake.current(); }, [selected]);
  useEffect(() => {
    if (!connection) return;
    let dead = false;
    let told = '';
    // One request at a time, so an older state never lands after a newer one.
    void (async () => {
      while (!dead) {
        const changed = new Promise<void>(resolve => { wake.current = resolve; });
        const focused = document.hasFocus();
        const presence = { client, focused, thread: focused ? thread.current : null };
        const next = JSON.stringify(presence);
        if (focused || next !== told) {
          await api('PUT', '/v1/presence', presence, true).catch(() => { /* Said again soon; an older host has no use for it. */ });
          told = next;
        }
        await Promise.race([changed, delay(renewal)]);
      }
    })();
    const change = () => wake.current();
    window.addEventListener('focus', change);
    window.addEventListener('blur', change);
    document.addEventListener('visibilitychange', change);
    return () => {
      dead = true;
      change();
      window.removeEventListener('focus', change);
      window.removeEventListener('blur', change);
      document.removeEventListener('visibilitychange', change);
    };
  }, [connection]);
}
