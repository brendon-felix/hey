import { expect, test } from '@playwright/test';

const run = '18446744073709551615';

test.beforeEach(async ({ page }, testInfo) => {
  await page.addInitScript(({ runId, vim, failHistory, platform }) => {
    type Listener = (data: { index: number; message: unknown } | { event: string; id: number; payload: string }) => void;
    const windowActions: string[] = [];
    const notifications: string[] = [];
    let activity: Record<string, { run?: string; status: string; goal?: string }> = { alpha: { run: runId, status: 'running' } };
    const goals: Record<string, string | null> = {};
    let emitActivity = (_message: typeof activity) => {};
    let disconnectActivity = () => {};
    let activitySubscriptions = 0;
    Object.defineProperty(window, 'heyActivitySubscriptions', { get: () => activitySubscriptions });
    Object.defineProperty(window, 'heyNotifications', { value: notifications });
    Object.defineProperty(window, 'heyActivity', { value: (status: string, reconnect = false) => {
      activity = { alpha: { run: runId, status } };
      if (reconnect) disconnectActivity(); else emitActivity(activity);
    } });
    // Another client sets the goal while nothing runs.
    Object.defineProperty(window, 'heySetGoal', { value: (id: string, goal: string | null) => {
      goals[id] = goal;
      activity = { ...activity, [id]: { status: 'idle', ...goal ? { goal } : {} } };
      emitActivity(activity);
    } });
    const desktopEvent = 'hey-desktop-action';
    let desktopListener: number | undefined;
    const pending = new Map<string, () => void>();
    const callbacks = new Map<number, Listener>();
    const requests: { method: string; path: string; body: any }[] = [];
    const historyQueries: string[] = [];
    const threads = [
      { id: 'alpha', title: 'Alpha project', status: 'running' },
      { id: 'beta', title: 'Beta notes', status: 'idle' },
      { id: 'rich', title: 'Rich content', status: 'idle' },
      { id: 'long', title: 'Long conversation', status: 'idle' },
    ];
    const tasks = { alpha: [{ text: 'Review desktop changes', status: 'done' }, { text: 'Verify the compact layout', status: 'in_progress' }] };
    Object.defineProperty(window, 'heyChangeTaskStatus', { value: () => { tasks.alpha[1].status = 'done'; } });
    const memories = ['Prefer concise release notes.'];
    const projects: Record<string, unknown> = { 'desktop-demo': { locations: { fermi: '/work/desktop-demo' } } };
    const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jR1cAAAAASUVORK5CYII=';
    const histories: Record<string, unknown[]> = {
      long: Array.from({ length: 225 }, (_, index) => ({
        role: index % 2 ? 'assistant' : 'user', content: [{ type: 'text', text: `Saved message ${index + 1}` }],
      })),
      rich: [{ role: 'user', content: [{ type: 'text', text: 'Render this' }, { type: 'image', data: { type: 'base64', value: png }, media_type: 'png' }] },
        { role: 'assistant', content: [{ type: 'text', text: [
          String.raw`Dollars $x^2$ and brackets \(y^2\).`, '', String.raw`\[\frac{a}{b}\]`, '', '$$z^2$$', '',
          '```rust', 'fn main() { println!("hello"); }', '```', '', '```made-up', '<script>bad()</script>', '```', '',
          '```mermaid', 'flowchart TD', '    A[Start] --> B[Finish]', '```', '',
          '```mermaid', '%%{init: {}}%%', 'flowchart TD', '    A --> B', '```', '',
          `![Inline image](data:image/png;base64,${png})`, '', '![Remote example](https://images.example/example.png)', '',
          '![Unsafe image](data:image/svg+xml;base64,PHN2Zy8+)',
        ].join('\n') }] }],
      alpha: [{ role: 'user', content: [{ type: 'text', text: 'Previous alpha prompt' }] }],
      beta: [{ role: 'user', content: [{ type: 'text', text: 'Beta prompt' }] },
        { role: 'assistant', content: [{ type: 'reasoning', text: 'Saved reasoning text.' }, { type: 'text', text: 'A **formatted** response.' }] }],
    };
    const remote = { url: 'https://test.example/', defaults: { model: 'fake/everyday', thinking: null } };
    let completeDeviceSignIn = () => {};
    let cancelDeviceSignIn = () => {};
    Object.defineProperty(window, 'heyCompleteDeviceSignIn', { value: () => completeDeviceSignIn() });
    const queue: { id: string; kind: string; prompt: string; state: string }[] = [];
    const delivered: string[] = [];
    let paused = false;
    Object.defineProperty(window, 'heyOutbox', { value: {
      ids: () => queue.map(item => item.id),
      claim: (id: string) => { queue.find(item => item.id === id)!.state = 'claimed'; },
      save: (id: string) => { queue.splice(queue.findIndex(item => item.id === id), 1); delivered.push(id); },
    } });
    let alphaRunning = true;
    let failPage = failHistory;
    let callback = 0;
    let endAlpha = () => {};
    let alphaEvent = (_event: object) => {};
    Object.defineProperty(window, 'heyAlphaEvent', { value: (event: object) => alphaEvent(event) });
    Object.defineProperty(navigator, 'platform', { value: platform });
    Object.defineProperty(window, 'heyWindowActions', { value: windowActions });
    Object.defineProperty(window, 'heyDesktopEvent', { value: (payload: string) => {
      if (desktopListener === undefined) throw new Error('No desktop action listener');
      callbacks.get(desktopListener)?.({ event: desktopEvent, id: desktopListener, payload });
    } });
    localStorage.setItem('hey.vim', vim ? 'on' : 'off');
    Object.defineProperty(window, 'heyTestRequests', { value: requests });
    Object.defineProperty(window, 'heyHistoryQueries', { value: historyQueries });
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {
      transformCallback(fn: Listener) { callbacks.set(++callback, fn); return callback; },
      unregisterCallback(id: number) { callbacks.delete(id); },
      invoke(command: string, args: any) {
        if (command === 'plugin:event|listen' && args.event === desktopEvent) { desktopListener = args.handler; return Promise.resolve(args.handler); }
        if (command === 'desktop_shortcuts_ready') return Promise.resolve();
        if (command === 'desktop_menu_state') { (window as any).heyMenuState = args.enabled; return Promise.resolve(); }
        if (command === 'desktop_window_action') { windowActions.push(args.action); return Promise.resolve(); }
        if (command === 'show_desktop_notification') { notifications.push(args.kind); return Promise.resolve(); }
        if (['connect_saved', 'connect_cli', 'import_cli', 'connect', 'connect_workos', 'cancel_workos', 'open_link', 'forget_saved_connection'].includes(command)) {
          requests.push({ method: 'IPC', path: command, body: args });
          if (command === 'connect_saved') return Promise.resolve(sessionStorage.getItem('mock-saved-connection') ? remote : null);
          if (command === 'forget_saved_connection') { sessionStorage.removeItem('mock-saved-connection'); return Promise.resolve(); }
          if (command === 'open_link') return Promise.resolve();
          if (command === 'cancel_workos') { cancelDeviceSignIn(); return Promise.resolve(); }
          if (command === 'connect_workos') return new Promise((resolve, reject) => {
            completeDeviceSignIn = () => { sessionStorage.setItem('mock-saved-connection', 'yes'); resolve(remote); };
            cancelDeviceSignIn = () => reject('WorkOS sign-in cancelled.');
            callbacks.get(args.onPrompt.id)?.({ index: 0, message: { verification_uri: 'https://workos.example/activate?user_code=ABCD-EFGH', prefilled: true, user_code: 'ABCD-EFGH' } });
          });
          if (command === 'import_cli' || command === 'connect') sessionStorage.setItem('mock-saved-connection', 'yes');
          return Promise.resolve(remote);
        }
        if (command === 'cancel_stream') { pending.get(args.id)?.(); return Promise.resolve(); }
        if (command === 'api_stream') {
          const to = callbacks.get(args.onEvent.id);
          let index = 0;
          const emit = (message: unknown) => to?.({ index: index++, message });
          const keep = () => new Promise<void>(resolve => pending.set(args.id, resolve));
          const url = new URL(args.path, remote.url);
          const id = url.pathname.split('/')[3];
          if (url.pathname === '/v1/activity') {
            activitySubscriptions++;
            emitActivity = emit;
            disconnectActivity = () => pending.get(args.id)?.();
            emit(activity);
            return keep();
          }
          const history = histories[id] ?? [];
          const before = url.searchParams.get('history_before');
          const end = before === null ? history.length : Number(before);
          const limit = Number(url.searchParams.get('history_limit') ?? history.length);
          const start = Math.max(0, end - Math.min(100, limit));
          const snapshot = { messages: history.slice(start, end), history_start: start, plan: false, goal: goals[id], running: id === 'alpha' && alphaRunning ? { prompt: 'Current run' } : null };
          if (id === 'long') historyQueries.push(url.search);
          if (before !== null) {
            if (failPage) { failPage = false; return Promise.reject('History page unavailable'); }
            return new Promise<void>(resolve => setTimeout(() => { emit(snapshot); resolve(); }, 100));
          }
          emit(snapshot);
          if (args.firstOnly || id !== 'alpha' || !alphaRunning) return Promise.resolve();
          emit({ event: 'began', at: 0, run: runId });
          emit({ event: 'tool_call', at: 1, name: 'shell', args: '{"command":"git status"}' });
          emit({ event: 'output', at: 2, text: 'working tree clean' });
          emit({ event: 'tool_result', at: 3, result: { content: [{ type: 'text', text: 'Done' }] } });
          emit({ event: 'text', at: 4, text: 'I checked the repository.' });
          alphaEvent = event => emit({ at: index - 1, ...event });
          endAlpha = () => { emit({ event: 'end', at: 5, saved: 1, ending: { outcome: 'interrupted' } }); pending.get(args.id)?.(); };
          return keep();
        }
        if (command !== 'api_request') return Promise.reject('Unexpected command');
        const { method, path, body } = args;
        requests.push({ method, path, body });
        if (path === '/v1/threads') return Promise.resolve(threads);
        if (path === '/v1/models') return Promise.resolve({ models: [] });
        if (path === '/v1/projects') return Promise.resolve({ ...projects });
        if (path.endsWith('/tasks') && method === 'GET') {
          const id = path.split('/')[3];
          if (id === 'rich') return Promise.reject('404 Not Found');
          return Promise.resolve({ tasks: id === 'alpha' ? tasks.alpha.map(item => ({ ...item })) : [] });
        }
        if (path === '/v1/memories') {
          if (method === 'GET') return Promise.resolve([...memories]);
          if (method === 'POST') { memories.push(body); return Promise.resolve(null); }
          if (method === 'DELETE') { const i = memories.indexOf(body); if (i >= 0) memories.splice(i, 1); return Promise.resolve(null); }
          if (method === 'PUT') { const i = memories.indexOf(body.old); if (i >= 0) memories[i] = body.new; return Promise.resolve(null); }
        }
        if (path === '/v1/skills') return Promise.resolve({ skills: [{ name: 'review', description: 'Review changes' }] });
        if (path === '/v1/shared') return Promise.resolve(['docs/Quick Start.md']);
        if (path.endsWith('/outbox') && method === 'GET') return Promise.resolve({ items: queue.filter(item => item.state !== 'claimed'), paused });
        if (path.endsWith('/outbox?claimed=true') && method === 'GET') {
          return Promise.resolve({ items: queue.map(item => ({ ...item })), paused, delivered: [...delivered] });
        }
        if (path.endsWith('/outbox/pause')) { paused = body; return Promise.resolve(null); }
        if (path.endsWith('/outbox') && method === 'POST') {
          queue.push({ id: body.id, kind: body.kind, state: 'pending', prompt: body.message?.prompt ?? body.request?.prompt }); return Promise.resolve(null);
        }
        if (path.includes('/outbox/') && method === 'DELETE') { const i = queue.findIndex(q => q.id === path.split('/').at(-1)); if (i >= 0) queue.splice(i, 1); return Promise.resolve(null); }
        if (path.endsWith('/goal')) { goals[path.split('/')[3]] = body; return Promise.resolve(null); }
        if (path.endsWith('/run') && method === 'DELETE') { alphaRunning = false; endAlpha(); return Promise.resolve(null); }
        if (path.endsWith('/run') && method === 'POST') {
          const id = path.split('/')[3];
          histories[id] = [...histories[id] ?? [], { role: 'user', content: [{ type: 'text', text: body.prompt }] }];
          return Promise.resolve(null);
        }
        if (path.endsWith('/archived')) { const t = threads.find(t => t.id === path.split('/')[3]); if (t) Object.assign(t, { archived: body }); return Promise.resolve(null); }
        if (path.endsWith('/title')) { const t = threads.find(t => t.id === path.split('/')[3]); if (t) t.title = body; return Promise.resolve(null); }
        if (path.endsWith('/edit-latest')) return Promise.resolve(body.confirmed ? { status: 'draft', text: 'Beta prompt' } : { status: 'confirm', reason: 'Edit the saved prompt', target: { kind: 'saved', count: 2 } });
        return Promise.resolve(null);
      },
    } });
  }, {
    runId: run, vim: /\bVim\b|Insert mode/.test(testInfo.title), failHistory: testInfo.title.includes('failed history page'),
    platform: testInfo.title.startsWith('Windows shortcuts') ? 'Win32' : 'MacIntel',
  });
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
});

test('desktop notifications are opt-in, persistent, and sent only for live changes', async ({ page }) => {
  const notify = () => page.evaluate(() => (window as any).heyNotifications);
  const activity = (status: string, reconnect = false) => page.evaluate(({ status, reconnect }) => (window as any).heyActivity(status, reconnect), { status, reconnect });
  const openSettings = () => page.getByRole('button', { name: 'Settings', exact: true }).click();
  const setting = page.getByRole('switch', { name: 'Desktop notifications' });
  await expect(page.getByRole('button', { name: 'Alpha project', exact: true })).toBeVisible();
  await openSettings();
  await page.getByRole('button', { name: 'Notifications', exact: true }).click();
  await expect(setting).not.toBeChecked();
  await activity('asking');
  expect(await notify()).toEqual([]);
  await setting.focus();
  await setting.press('Space');
  await expect(setting).toBeChecked();
  await activity('asking'); // Heartbeat still describes the same request.
  expect(await notify()).toEqual([]);
  await activity('unseen');
  await expect.poll(notify).toEqual(['completion']);
  await activity('asking', true); // The first snapshot on reconnect is a baseline.
  await expect.poll(() => page.evaluate(() => (window as any).heyActivitySubscriptions)).toBe(2);
  expect(await notify()).toEqual(['completion']);
  await activity('running');
  await activity('asking');
  await expect.poll(notify).toEqual(['completion', 'action']);
  await page.reload();
  await openSettings();
  await page.getByRole('button', { name: 'Notifications', exact: true }).click();
  await expect(setting).toBeChecked();
});

test('conversation options anchor to their trigger and return keyboard focus', async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 520 });
  const trigger = page.getByRole('button', { name: 'Conversation options' });
  await trigger.click();
  const menu = page.getByRole('menu');
  await expect(menu).toBeVisible();
  const a = (await trigger.boundingBox())!, m = (await menu.boundingBox())!;
  expect(Math.abs(a.x + a.width - m.x - m.width)).toBeLessThan(2);
  expect(m.y).toBeGreaterThan(a.y + a.height);
  await page.keyboard.press('Escape');
  await expect(trigger).toBeFocused();
});

test('archived conversations expand alongside Recent without closing the transcript', async ({ page }) => {
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
  const options = page.getByRole('button', { name: 'Conversation options' });
  await options.click();
  await page.getByRole('menuitem', { name: 'Archive', exact: true }).click();
  const archived = page.getByRole('button', { name: 'Archived', exact: true });
  await expect(archived).toHaveAttribute('aria-expanded', 'true');
  await expect(page.getByRole('button', { name: 'Alpha project', exact: true })).toBeVisible();
  const transcript = page.getByRole('region', { name: 'Conversation transcript' }).or(page.getByLabel('Conversation transcript'));
  await expect(transcript.getByText('formatted', { exact: true })).toBeVisible();
  await archived.click();
  await expect(page.locator('#archived-threads')).toBeHidden();
  await expect(transcript.getByText('formatted', { exact: true })).toBeVisible();
  await options.click();
  await page.getByRole('menuitem', { name: 'Restore', exact: true }).click();
  await expect(page.getByRole('button', { name: 'Beta notes', exact: true })).toBeVisible();
});

test('manual workspace refresh is read-only and preserves an unsent draft', async ({ page }) => {
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
  await expect(page.getByText('formatted', { exact: true })).toBeVisible();
  const draft = page.getByRole('textbox', { name: 'Message Hey' });
  await draft.fill('Keep this draft');
  const writes = () => page.evaluate(() => (window as any).heyTestRequests.filter((entry: any) => entry.method === 'POST').length);
  await expect.poll(writes).toBeGreaterThan(0);
  const before = await writes();
  await page.getByRole('button', { name: 'Refresh workspace' }).click();
  await expect(page.getByTestId('workspace-refresh-feedback')).toHaveText('Conversations refreshed.');
  await expect(draft).toHaveValue('Keep this draft');
  expect(await writes()).toBe(before);
});

test('settings navigate by keyboard at a compact width and restore focus', async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 600 });
  await page.keyboard.press('Meta+,');
  const dialog = page.getByRole('dialog', { name: 'Hey settings' });
  await expect(dialog.getByRole('heading', { name: 'Appearance' })).toBeFocused();
  await expect(dialog.getByRole('heading', { name: 'Appearance' })).toHaveCSS('outline-style', 'none');
  await expect(dialog.getByRole('option', { name: 'System', exact: true })).toHaveJSProperty('selected', true);
  await dialog.getByRole('button', { name: 'Keyboard shortcuts' }).click();
  await expect(dialog.getByRole('heading', { name: 'Keyboard shortcuts' })).toBeFocused();
  await expect(dialog.getByRole('switch', { name: 'Vim mode' })).not.toBeChecked();
  await expect(dialog).toContainText('Open settings');
  expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
});

test('conversation tasks update live and stay scoped to the current thread', async ({ page }) => {
  const open = async (name: string) => {
    await page.getByRole('button', { name, exact: true }).click();
    await page.getByRole('button', { name: 'Conversation tasks', exact: true }).click();
    return page.getByRole('dialog', { name: 'Conversation tasks' });
  };
  const alpha = await open('Alpha project');
  await expect(alpha.getByRole('status')).toHaveText('1 of 2 done · 1 in progress');
  await page.evaluate(() => (window as any).heyChangeTaskStatus());
  await expect(alpha.getByRole('status')).toHaveText('2 of 2 done');
  await page.keyboard.press('Escape');
  await expect(page.getByRole('button', { name: 'Conversation tasks', exact: true })).toBeFocused();
  const beta = await open('Beta notes');
  await expect(beta.getByText('Review desktop changes')).toHaveCount(0);
  await expect(beta.getByRole('status')).toHaveText('No tasks yet.');
  await page.keyboard.press('Escape');
  const old = await open('Rich content');
  await expect(old.getByRole('status')).toContainText('aren’t available');
});

test('manage host memories and browse registered project locations', async ({ page }) => {
  await page.keyboard.press('Meta+Shift+K');
  await page.getByRole('textbox', { name: 'Filter commands' }).fill('memories');
  await page.getByRole('textbox', { name: 'Filter commands' }).press('Enter');
  const memories = page.getByRole('dialog', { name: 'Host memories' });
  await expect(memories.getByRole('searchbox')).toBeFocused();
  await expect(memories.getByText('Prefer concise release notes.')).toBeVisible();
  await memories.getByRole('button', { name: 'Add memory' }).click();
  await memories.getByLabel('Memory text').fill('Review the changelog.');
  await page.keyboard.press('Meta+,');
  await expect(memories.getByLabel('Memory text')).toHaveValue('Review the changelog.');
  await memories.getByRole('button', { name: 'Add memory' }).click();
  const added = memories.getByRole('listitem').filter({ hasText: 'Review the changelog.' });
  await expect(added.getByRole('button', { name: 'Edit memory' })).toBeHidden();
  await added.getByRole('button', { name: 'Review the changelog.' }).click();
  await added.getByRole('button', { name: 'Edit memory' }).click();
  await memories.getByLabel('Memory text').fill('Review the release draft.');
  await memories.getByRole('button', { name: 'Save changes' }).click();
  const revised = memories.getByRole('listitem').filter({ hasText: 'Review the release draft.' });
  await revised.getByRole('button', { name: 'Review the release draft.' }).click();
  await revised.getByRole('button', { name: 'Forget memory' }).click();
  await expect(memories.getByRole('heading', { name: 'Forget this memory?' })).toBeVisible();
  await memories.getByRole('button', { name: 'Forget memory' }).click();
  await expect(revised).toHaveCount(0);
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Projects', exact: true }).click();
  const projects = page.getByRole('dialog', { name: 'Host projects' });
  await expect(projects.getByText('/work/desktop-demo')).toBeHidden();
  await projects.getByRole('button', { name: 'Details for desktop-demo' }).click();
  await expect(projects.getByText('/work/desktop-demo')).toBeVisible();
  await projects.getByRole('button', { name: 'Show conversations for desktop-demo' }).click();
  await expect(page.getByRole('button', { name: 'desktop-demo', exact: true })).toBeVisible();
});

test('imports a connection explicitly, restores it before the CLI, and can forget it', async ({ page }) => {
  const requests = () => page.evaluate(() => (window as any).heyTestRequests.filter((r: any) => r.method === 'IPC'));
  expect((await requests()).map((r: any) => r.path)).toEqual(['connect_saved', 'connect_cli']);
  expect((await requests())[1].body).toEqual({});
  const openSettings = () => page.getByRole('button', { name: 'test.example', exact: true }).click();
  await openSettings();
  await expect(page.getByRole('group', { name: 'Sign-in method' })).toBeHidden();
  await page.getByRole('button', { name: 'Change connection', exact: true }).click();
  await expect(page.getByRole('radio', { name: 'Use a hey CLI remote' })).toBeFocused();
  await page.getByRole('radio', { name: 'Use a hey CLI remote' }).check();
  await page.getByRole('button', { name: 'Use my hey CLI remote' }).click();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect((await requests()).at(-1).path).toBe('import_cli');
  await page.reload();
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
  expect((await requests()).map((r: any) => r.path)).toEqual(['connect_saved']);
  await openSettings();
  await page.getByRole('button', { name: 'Forget saved connection' }).click();
  await expect(page.getByText('Saved connection removed.', { exact: false })).toBeVisible();
  await page.reload();
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
  expect((await requests()).map((r: any) => r.path)).toEqual(['connect_saved', 'connect_cli']);
});

test('opts in to WorkOS, opens the device link, cancels and retries with Cloudflare headers', async ({ page }) => {
  const requests = () => page.evaluate(() => (window as any).heyTestRequests.filter((r: any) => r.method === 'IPC'));
  await page.getByRole('button', { name: 'test.example', exact: true }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('button', { name: 'Change connection', exact: true }).click();
  await dialog.getByRole('radio', { name: 'Browser sign-in (WorkOS)' }).check();
  await expect(dialog.locator('input[placeholder="Bearer token"]')).toHaveCount(0);
  await expect(dialog.getByLabel('WorkOS client ID', { exact: true })).toHaveCount(0);
  await dialog.getByText('Cloudflare Access service token').click();
  await dialog.getByLabel('Client ID', { exact: true }).fill('proxy-id');
  await dialog.getByLabel('Client secret', { exact: true }).fill('proxy-secret');
  const start = dialog.getByRole('button', { name: 'Sign in with WorkOS' });
  await start.click();
  await expect(dialog.getByRole('status')).toContainText('ABCD-EFGH');
  const request = (await requests()).findLast((r: any) => r.path === 'connect_workos');
  expect(request.path).toBe('connect_workos');
  expect(request.body).toMatchObject({
    url: 'https://test.example/',
    headers: { 'CF-Access-Client-Id': 'proxy-id', 'CF-Access-Client-Secret': 'proxy-secret' },
  });
  expect(request.body).not.toHaveProperty('token');
  await expect.poll(async () => (await requests()).at(-1)).toMatchObject({ path: 'open_link', body: { url: 'https://workos.example/activate?user_code=ABCD-EFGH' } });
  await expect(dialog.getByRole('button', { name: 'Copy code' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Cancel sign-in' }).click();
  await expect(dialog.getByRole('alert')).toHaveText('WorkOS sign-in cancelled.');
  await expect(dialog.getByRole('status')).toHaveCount(0);
  await start.click();
  await expect(dialog.getByRole('status')).toContainText('ABCD-EFGH');
  await page.evaluate(() => (window as any).heyCompleteDeviceSignIn());
  await expect(dialog).toHaveCount(0);
  const stored = await page.evaluate(() => JSON.stringify(localStorage));
  expect(stored).not.toMatch(/ABCD-EFGH|client_Test|proxy-secret/);
  await page.reload();
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
  expect((await requests()).map((r: any) => r.path)).toEqual(['connect_saved']);
});

test('show thinking status without reasoning text and inspect grouped activity', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
  await expect(page.getByText('Thinking complete', { exact: true })).toBeVisible();
  await expect(page.getByText('Saved reasoning text.', { exact: true })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Copy response', exact: true })).toBeVisible();

  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const line = '  '.concat('LongUnbrokenToken'.repeat(65));
  await page.evaluate(line => {
    const emit = (window as any).heyAlphaEvent;
    emit({ event: 'part_end' });
    emit({ event: 'reasoning', text: 'Live reasoning' });
    emit({ event: 'reasoning', text: ' is readable.' });
    emit({ event: 'thought' });
    emit({ event: 'tool_call', name: 'shell', args: '{"command":"example one"}', machine: 'fermi', call: 'one' });
    emit({ event: 'output', text: (line + '\n').repeat(25) });
    emit({ event: 'tool_result', result: { call_id: 'one', content: [{ type: 'text', text: (line + '\n').repeat(25) + '[exit code 17]' }] } });
    emit({ event: 'tool_call', name: 'shell', args: '{"command":"example two"}', call: 'two' });
    emit({ event: 'agent_started', agent: 'reader', label: 'Review files' });
    emit({ event: 'agent', agent: 'reader', step: { event: 'tool_call', name: 'read', args: '{"path":"README.md"}' } });
    emit({ event: 'agent', agent: 'reader', step: { event: 'tool_call', name: 'search', args: '{"pattern":"setup"}', machine: 'fermi' } });
    emit({ event: 'agent', agent: 'reader', step: { event: 'tool_call', name: 'edit', args: '{"path":"README.md"}' } });
    emit({ event: 'agent_ended', agent: 'reader' });
  }, line);
  const group = page.locator('.activity-group > summary').filter({ hasText: '2 commands · 1 subagent' });
  await expect(group.getByText('1 failed')).toBeVisible();
  await group.click();
  const tool = page.getByRole('button', { name: /shell.*example one/ });
  await expect(tool).toBeHidden();
  await page.getByText('2 commands', { exact: true }).click();
  await expect(tool).toBeVisible();
  await expect(tool.getByText('Exit 17')).toBeVisible();
  await page.getByText('Review files', { exact: true }).click();
  await page.getByText('1 file change · 1 file read · 1 search', { exact: true }).click();
  const read = page.getByRole('button', { name: /read.*README.md/ });
  const search = page.getByRole('button', { name: /search.*setup.*fermi/ });
  const edit = page.getByRole('button', { name: /edit.*README.md/ });
  await expect(read).toBeVisible();
  await expect(search).toBeVisible();
  await expect(edit).toBeVisible();
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme });
    const colors = await Promise.all([read, search, edit].map(row => row.locator('strong').evaluate(el => getComputedStyle(el).color)));
    expect(new Set(colors).size).toBe(3);
    await expect(search.locator('.action-machine')).toHaveCSS('color', await read.locator('.action-target').evaluate(el => getComputedStyle(el).color));
  }
  await expect(group.locator('..').getByText('Thinking complete', { exact: true })).toBeVisible();
  await expect(page.getByText('Live reasoning is readable.')).toHaveCount(0);
  await tool.click();
  const dialog = page.getByRole('dialog', { name: '2 commands' });
  const call = dialog.getByRole('region', { name: 'shell example one' });
  await expect(call.locator('.tool-command')).toHaveText('$ example one');
  await expect(call).toContainText('fermi');
  await expect(call).toContainText('Exit 17');
  await expect(call.getByText('Live output', { exact: true })).toHaveCount(0);
  await expect(dialog.getByRole('region', { name: 'shell example two' })).toContainText('Running');
  await call.getByRole('button', { name: /Show all \d+ lines/ }).click();
  const output = call.locator('.code-block pre');
  await expect(output).toHaveCSS('white-space', 'pre-wrap');
  expect((await output.textContent())!.trimEnd()).toBe((line + '\n').repeat(25).trimEnd());
  const bounds = (await dialog.boundingBox())!;
  expect(bounds.width).toBeLessThanOrEqual(740);
  expect(bounds.y).toBeGreaterThanOrEqual(32);
  await page.setViewportSize({ width: 640, height: 600 });
  expect((await dialog.boundingBox())!.width).toBeLessThan(640);
  const body = dialog.locator('.dialog-body');
  expect(await body.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight > el.clientHeight)).toBe(true);
  expect(await output.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true);
  await body.evaluate(el => { el.scrollTop = el.scrollHeight; });
  await expect(dialog.getByRole('button', { name: 'Close', exact: true })).toBeInViewport();
  await page.keyboard.press('Escape');
  await expect(tool).toBeFocused();
});

test('parallel reads open together and a running call streams into its dialog', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const emit = (...events: object[]) => page.evaluate(events => { for (const event of events) (window as any).heyAlphaEvent(event); }, events);
  const id = (name: string) => ({ provider: name });
  const result = (name: string, text: string) => ({ event: 'tool_result', result: { type: 'toolresult', call: id(name), content: [{ type: 'text', text }] } });
  await emit({ event: 'part_end' }, { event: 'text', text: 'Reading.' }, { event: 'part_end' },
    ...['one', 'two', 'three'].map(name => ({ event: 'tool_call', name: 'read', args: JSON.stringify({ path: `src/${name}.ts`, limit: 40 }), call: id(name) })),
    result('one', 'export const one = 1;'), result('two', Array.from({ length: 60 }, (_, i) => `const line${i} = ${i};`).join('\n')));
  await page.locator('.activity-group > summary').filter({ hasText: '3 file reads' }).click();
  await page.locator('.activity-branch > summary').filter({ hasText: '3 file reads' }).click();
  await page.getByRole('button', { name: /read.*src\/two.ts/ }).click();
  const reads = page.getByRole('dialog', { name: '3 file reads' });
  await expect(reads.getByRole('region', { name: 'read src/one.ts' })).toContainText('export const one = 1;');
  await expect(reads.getByRole('region', { name: 'read src/two.ts' })).toContainText('const line0 = 0;');
  await expect(reads.getByRole('region', { name: 'read src/two.ts' })).toBeInViewport();
  const third = reads.getByRole('region', { name: 'read src/three.ts' });
  await expect(third).toContainText('Running');
  await emit(result('three', 'third file'));
  await expect(third).toContainText('third file');
  await expect(third).toContainText('Completed');
  if (process.env.SHOTS) for (const [name, width, height] of [['normal', 1160, 800], ['compact', 620, 520]] as const) {
    await page.setViewportSize({ width, height }); await page.screenshot({ path: `${process.env.SHOTS}/reads-${name}.png` });
  }
  await reads.getByRole('button', { name: 'Collapse all' }).click();
  await expect(reads.getByText('third file')).toHaveCount(0);
  await page.keyboard.press('Escape');

  await emit({ event: 'text', text: 'Testing.' }, { event: 'part_end' }, { event: 'tool_call_start', name: 'shell' }, { event: 'tool_call_arguments', json: '{"command":"cargo te' });
  await page.locator('.activity-group > summary').filter({ hasText: '1 command' }).last().click();
  await page.getByRole('button', { name: /shell.*cargo te/ }).click();
  const shell = page.getByRole('dialog', { name: 'shell' });
  await expect(shell).toContainText('Preparing');
  await expect(shell.locator('.tool-command')).toHaveText('$ cargo te');
  await emit({ event: 'tool_call_arguments', json: 'st"}' }, { event: 'tool_call', name: 'shell', args: '{"command":"cargo test"}', call: id('test') }, { event: 'output', text: 'Compiling hey\n' });
  await expect(shell.locator('.tool-command')).toHaveText('$ cargo test');
  await expect(shell.locator('.tool-call-status')).toHaveText('Running');
  await expect(shell.locator('.spin')).toBeVisible();
  await expect(shell).toContainText('Compiling hey');
  await emit({ event: 'output', text: 'running 12 tests\n' });
  await expect(shell).toContainText('running 12 tests');
  if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/running.png` });
  await emit(result('test', 'Compiling hey\nrunning 12 tests\n[exit code 0]'));
  await expect(shell.locator('.tool-call-status')).toHaveText('Exit 0');
  await expect(shell.locator('.spin')).toHaveCount(0);
});

test('inspect tool output and queue, steer, or interrupt without swapping threads', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  await page.getByText('1 command', { exact: true }).click();
  await page.getByRole('button', { name: /shell.*git status/ }).click();
  await expect(page.getByRole('dialog')).toContainText('working tree clean');
  await page.keyboard.press('Escape');

  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  const submit = page.getByRole('button', { name: 'Follow-up actions' });
  await composer.fill('A queued reply');
  await submit.click();
  await page.getByRole('menuitem', { name: 'Queue after this reply' }).click();
  await expect(page.getByText('A queued reply', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Return to composer' }).click();
  await expect(composer).toHaveValue('A queued reply');

  await composer.fill('A steering note');
  await submit.click();
  await page.getByRole('menuitem', { name: 'Steer this reply' }).click();
  await expect(page.getByText('A steering note', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Remove from queue' }).click();
  await expect(page.getByText('A steering note', { exact: true })).toHaveCount(0);

  await composer.fill('Replace the active run');
  await submit.click();
  await page.getByRole('menuitem', { name: 'Interrupt and send' }).click();
  await expect(composer).toHaveValue('');
  const wire = await page.evaluate(() => (window as any).heyTestRequests);
  const actions = wire.filter((r: any) => r.method !== 'GET' && /outbox|\/run$/.test(r.path));
  expect(actions.find((item: any) => item.body?.kind === 'steer').body.run).toBe(run);
  expect(actions.slice(-4).map((item: any) => [item.method, item.path.split('/').at(-1), item.body?.request?.prompt ?? item.body])).toEqual([
    ['PUT', 'pause', true], ['DELETE', 'run', null], ['POST', 'outbox', 'Replace the active run'], ['PUT', 'pause', false],
  ]);
});

test('a steered message is in the queue or the conversation, never both or neither', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  for (let i = 0; i < 2; i++) {
    await composer.fill('Same note');
    await page.getByRole('button', { name: 'Follow-up actions' }).click();
    await page.getByRole('menuitem', { name: 'Steer this reply' }).click();
    await expect(page.locator('.outbox-row')).toHaveCount(i + 1);
    await expect(composer).toHaveValue('');
  }
  // Count both places after every change to the page, not only once it settles.
  await page.evaluate(() => {
    const seen = new Set<string>();
    const count = () => seen.add(`${document.querySelectorAll('.outbox-row').length}+${[...document.querySelectorAll('.transcript .bubble')].filter(node => node.textContent?.includes('Same note')).length}`);
    count();
    new MutationObserver(count).observe(document.body, { childList: true, subtree: true, characterData: true });
    Object.assign(window, { heyPlaces: seen });
  });
  const [first, second] = await page.evaluate(() => (window as any).heyOutbox.ids());
  await page.evaluate(id => (window as any).heyOutbox.claim(id), first);
  await expect(page.locator('.outbox-row').first()).toContainText('sending');
  // The host saves it, and a poll says so, before the event arrives.
  await page.evaluate(id => (window as any).heyOutbox.save(id), first);
  await page.waitForTimeout(2500);
  await expect(page.locator('.outbox-row')).toHaveCount(2);
  await page.evaluate(id => (window as any).heyAlphaEvent({ event: 'steered', prompt: 'Same note', queued: id }), first);
  await expect(page.locator('.outbox-row')).toHaveCount(1);
  // The event arrives before any poll notices the claim.
  await page.evaluate(id => (window as any).heyAlphaEvent({ event: 'steered', prompt: 'Same note', queued: id }), second);
  await expect(page.locator('.outbox-row')).toHaveCount(0);
  await page.waitForTimeout(2500);
  expect(await page.evaluate(() => [...(window as any).heyPlaces])).toEqual(['2+0', '1+1', '0+2']);
});

test('overlapping attachment reads merge without restoring removed files', async ({ page }) => {
  const input = page.locator('input[type="file"]');
  await input.setInputFiles({ name: 'remove.txt', mimeType: 'text/plain', buffer: Buffer.from('remove') });
  const remove = page.getByRole('button', { name: 'Remove remove.txt' });
  await expect(remove).toBeVisible();
  await page.evaluate(() => {
    const slow = new File(['slow'], 'slow.txt', { type: 'text/plain' });
    const original = slow.arrayBuffer.bind(slow);
    slow.arrayBuffer = () => new Promise(resolve => {
      (window as any).heyFinishFile = () => original().then(resolve);
    });
    const files = new DataTransfer();
    files.items.add(slow);
    document.querySelector('.composer')!.dispatchEvent(new DragEvent('drop', { bubbles: true, dataTransfer: files }));
  });
  await remove.click();
  await input.setInputFiles({ name: 'fast.txt', mimeType: 'text/plain', buffer: Buffer.from('fast') });
  await expect(page.getByRole('button', { name: 'Remove fast.txt' })).toBeVisible();
  await page.evaluate(() => (window as any).heyFinishFile());
  await expect(page.getByRole('button', { name: 'Remove slow.txt' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Remove fast.txt' })).toBeVisible();
  await expect(remove).toHaveCount(0);
});

test('an image and PDF draft can be queued but cannot steer or lose its attachments', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const pdf = Buffer.from('%PDF-1.6\n%%EOF');
  await page.locator('input[type="file"]').setInputFiles([
    { name: 'photo.png', mimeType: 'image/png', buffer: Buffer.from([0x89, 0x50]) },
    { name: 'brief.pdf', mimeType: 'application/pdf', buffer: pdf },
  ]);
  await expect(page.getByRole('button', { name: 'Remove photo.png' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Remove brief.pdf' })).toBeVisible();
  await page.getByRole('button', { name: 'Follow-up actions' }).click();
  await expect(page.getByRole('menuitem', { name: 'Steering unavailable with images or PDFs' })).toBeDisabled();
  await page.getByRole('menuitem', { name: 'Queue after this reply' }).click();
  await expect.poll(() => page.evaluate(() => (window as any).heyTestRequests.find((r: any) => r.method === 'POST' && r.body?.kind === 'follow_up')?.body.request.attachments)).toEqual([
    { kind: 'image', path: 'photo.png', media_type: 'png', data: 'iVA=' },
    { kind: 'pdf', path: 'brief.pdf', data: pdf.toString('base64') },
  ]);
});

test('a small upward scroll near the bottom pauses live follow until returning to latest', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const send = (text: string) => page.evaluate(text => (window as any).heyAlphaEvent({ event: 'text', text }), text);
  const transcript = page.getByLabel('Conversation transcript');
  const gap = () => transcript.evaluate(el => el.scrollHeight - el.clientHeight - el.scrollTop);
  await send('\n\n' + Array.from({ length: 60 }, (_, i) => `Streaming paragraph ${i + 1}.`).join('\n\n'));
  await expect(page.getByText('Streaming paragraph 60.', { exact: true })).toBeInViewport();
  await expect.poll(gap).toBeLessThan(2);

  await transcript.hover();
  await page.mouse.wheel(0, -28);
  await expect.poll(gap).toBeGreaterThan(10);
  expect(await gap()).toBeLessThan(72);
  const readingTop = await transcript.evaluate(el => el.scrollTop);
  await send('\n\nA new paragraph after the reader scrolled up.');
  await expect(page.getByText('A new paragraph after the reader scrolled up.')).toHaveCount(1);
  expect(Math.abs(await transcript.evaluate(el => el.scrollTop) - readingTop)).toBeLessThan(2);

  await page.getByRole('button', { name: 'Jump to latest' }).click();
  await send('\n\nFollowing the next paragraph again.');
  await expect(page.getByText('Following the next paragraph again.')).toBeInViewport();
  await expect.poll(gap).toBeLessThan(2);
  // Changes to the viewport should follow the bottom even without another stream event.
  const viewport = page.viewportSize()!;
  await page.setViewportSize({ width: viewport.width, height: viewport.height - 100 });
  await expect.poll(gap).toBeLessThan(2);
});

test('live updates leave an elastic scroll alone until the rebound settles', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  await page.evaluate(() => (window as any).heyAlphaEvent({ event: 'text', text: '\n\nExample output.\n\n'.repeat(60) }));
  const transcript = page.getByLabel('Conversation transcript');
  await expect.poll(() => transcript.evaluate(el => el.scrollTop)).toBeGreaterThan(100);
  const rebound = await transcript.evaluateHandle(el => {
    const writes: number[] = [];
    const end = el.scrollHeight - el.clientHeight;
    const scrollTop = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop')!;
    Object.defineProperty(el, 'scrollTop', {
      configurable: true,
      // WebKit can report an out-of-range scrollTop during a trackpad rebound.
      get: () => end + 20,
      set: top => { writes.push(top); scrollTop.set!.call(el, top); },
    });
    el.dispatchEvent(new Event('scroll'));
    (window as any).heyAlphaEvent({ event: 'context', tokens: 123 });
    return { el, end, writes };
  });
  await expect(page.getByText('123 tokens')).toBeVisible();
  expect(await rebound.evaluate(({ writes }) => writes)).toEqual([]);
  await page.evaluate(() => (window as any).heyAlphaEvent({ event: 'text', text: '\n\nMore text after the bottom edge.\n\nAnother line.' }));
  await expect(page.getByText('Another line.', { exact: true })).toHaveCount(1);
  await page.evaluate(() => new Promise<void>(resolve => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  expect(await rebound.evaluate(({ writes }) => writes)).toEqual([]);
  await expect(page.getByRole('button', { name: 'Jump to latest' })).toHaveCount(0);
  await rebound.evaluate(({ el, end }) => {
    Reflect.deleteProperty(el, 'scrollTop');
    el.scrollTop = end;
    el.dispatchEvent(new Event('scroll'));
  });
  await expect.poll(() => transcript.evaluate(el => el.scrollHeight - el.clientHeight - el.scrollTop)).toBeLessThan(2);
});

test('loads older messages near the top without moving the reader', async ({ page }) => {
  await page.getByRole('button', { name: 'Long conversation', exact: true }).click();
  const transcript = page.getByLabel('Conversation transcript');
  const message = (index: number) => transcript.getByText(`Saved message ${index}`, { exact: true });
  const queries = () => page.evaluate(() => (window as any).heyHistoryQueries as string[]);
  await expect(message(225)).toBeInViewport();
  await expect(message(126)).toHaveCount(1);
  await expect(message(125)).toHaveCount(0);
  expect(await queries()).toEqual(['?history_limit=100']);
  await expect(page.getByRole('button', { name: 'Load earlier messages' })).toHaveCount(0);

  const anchor = await transcript.evaluateHandle(el => {
    el.scrollTop = 450;
    const y = el.getBoundingClientRect().top + 100;
    const row = Array.from(el.querySelectorAll('article')).find(article => article.getBoundingClientRect().top >= y)!;
    return { row, top: row.getBoundingClientRect().top };
  });
  await expect(message(86)).toHaveCount(1);
  expect(await queries()).toEqual(['?history_limit=100', '?history_limit=40&history_before=125']);
  expect(await anchor.evaluate(({ row, top }) => Math.abs(row.getBoundingClientRect().top - top))).toBeLessThan(2);
  await expect(message(85)).toHaveCount(0);

  for (const index of [46, 6, 1]) {
    await transcript.evaluate(el => { el.scrollTop = 0; });
    await expect(message(index)).toHaveCount(1);
  }
  expect(await queries()).toEqual([
    '?history_limit=100', ...[125, 85, 45, 5].map(before => `?history_limit=40&history_before=${before}`),
  ]);
  await expect(transcript.locator('.older')).toHaveCount(0);
});

test('a failed history page can be retried without losing the loaded transcript', async ({ page }) => {
  await page.getByRole('button', { name: 'Long conversation', exact: true }).click();
  const transcript = page.getByLabel('Conversation transcript');
  await expect(transcript.getByText('Saved message 225', { exact: true })).toBeInViewport();
  await transcript.evaluate(el => { el.scrollTop = 0; });
  const retry = transcript.getByRole('button', { name: 'Retry older messages' });
  await expect(retry).toBeInViewport();
  await expect(transcript.getByText('History page unavailable')).toBeVisible();
  await expect(transcript.getByText('Saved message 126', { exact: true })).toHaveCount(1);
  await retry.click();
  await expect(transcript.getByText('Saved message 86', { exact: true })).toHaveCount(1);
  await expect(retry).toHaveCount(0);
});

test('Mac shortcuts open, navigate, move focus, and control the single window', async ({ page }) => {
  const press = (key: string) => page.keyboard.press(key);
  await press('Meta+o');
  const search = page.getByRole('textbox', { name: 'Search conversations' });
  await expect(search).toBeFocused();
  await search.fill('Beta');
  await press('Enter');
  await expect(page.getByText('Beta prompt', { exact: true })).toBeVisible();
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  await composer.fill('Draft stays in this conversation');
  await press('F6');
  await expect(page.getByRole('button', { name: 'Beta notes', exact: true })).toBeFocused();
  await press('F6');
  await expect(page.getByLabel('Conversation transcript')).toBeFocused();
  await press('F6');
  await expect(composer).toBeFocused();
  await press('Shift+F6');
  await expect(page.getByLabel('Conversation transcript')).toBeFocused();
  await press('Meta+n');
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
  await press('Meta+[');
  await expect(composer).toHaveValue('Draft stays in this conversation');
  await press('Meta+]');
  await expect(composer).toHaveValue('');
  await press('F1');
  await expect(page.getByRole('dialog', { name: 'Keyboard shortcuts' })).toContainText('Window and navigation');
  await press('Escape');
  await press('Meta+m');
  await press('Control+Meta+f');
  await press('Meta+w');
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['minimize', 'fullscreen', 'close']);
});

test('native quit skips confirmation for an unchanged edit', async ({ page }) => {
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Rename…' }).click();
  const edit = page.getByRole('textbox', { name: 'Rename conversation' });
  await expect(edit).toHaveValue('Beta notes');
  await edit.fill('Temporary title');
  await page.evaluate(() => (window as any).heyDesktopEvent('quit'));
  const quit = page.getByRole('dialog', { name: 'Quit Hey?' });
  await quit.getByRole('button', { name: 'Cancel' }).click();
  await expect(edit).toHaveValue('Temporary title');
  await edit.fill('Beta notes');
  await page.evaluate(() => (window as any).heyDesktopEvent('quit'));
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['show', 'quit']);
});

test('native quit skips confirmation with host-queued messages and a running reply', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  await composer.fill('Saved on the host');
  await page.getByRole('button', { name: 'Follow-up actions' }).click();
  await page.getByRole('menuitem', { name: 'Queue after this reply' }).click();
  await expect(page.getByText('Saved on the host', { exact: true })).toBeVisible();
  await expect(composer).toHaveValue('');
  await page.evaluate(() => (window as any).heyDesktopEvent('quit'));
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['quit']);
});

test('native quit protects an attachment-only draft', async ({ page }) => {
  await page.locator('input[type="file"]').setInputFiles({ name: 'draft.txt', mimeType: 'text/plain', buffer: Buffer.from('draft') });
  const attachment = page.getByRole('button', { name: 'Remove draft.txt' });
  await expect(attachment).toBeVisible();
  const quit = () => page.evaluate(() => (window as any).heyDesktopEvent('quit'));
  await quit();
  await page.getByRole('dialog', { name: 'Quit Hey?' }).getByRole('button', { name: 'Cancel' }).click();
  await attachment.click();
  await quit();
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['show', 'quit']);
});

test('native quit only warns about changed connection fields', async ({ page }) => {
  await page.getByRole('button', { name: 'Settings', exact: true }).click();
  await page.getByRole('button', { name: 'Connection settings' }).click();
  await page.getByRole('button', { name: 'Change connection', exact: true }).click();
  await page.getByRole('radio', { name: 'Server token' }).check();
  const token = page.locator('input[placeholder="Bearer token"]');
  await token.fill('unsaved-token');
  const quit = () => page.evaluate(() => (window as any).heyDesktopEvent('quit'));
  await quit();
  await page.getByRole('dialog', { name: 'Quit Hey?' }).getByRole('button', { name: 'Cancel' }).click();
  await token.clear();
  await quit();
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['show', 'quit']);
});

test('native quit checks drafts outside the visible conversation and honors cancel', async ({ page }) => {
  const send = (payload: string) => page.evaluate(action => (window as any).heyDesktopEvent(action), payload);
  await send('open');
  await page.getByRole('dialog', { name: 'Find conversation' }).getByRole('button', { name: 'Beta notes' }).click();
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  await composer.fill('Unsent elsewhere');
  await send('new');
  await expect(composer).toHaveValue('');
  const quit = page.getByRole('dialog', { name: 'Quit Hey?' });
  await send('quit');
  await expect(quit).toBeVisible();
  await quit.getByRole('button', { name: 'Cancel' }).click();
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['show']);
  await send('back');
  await expect(composer).toHaveValue('Unsent elsewhere');
  await send('quit');
  await quit.getByRole('button', { name: 'Quit Anyway' }).click();
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['show', 'show', 'quit']);
});

test('Windows shortcuts use Ctrl, Alt history, and F11; native close protects drafts', async ({ page }) => {
  await expect(page.locator('.top-edge')).toHaveCSS('height', '64px');
  await expect(page.locator('.toolbar')).toHaveCSS('height', '54px');
  await page.keyboard.press('Control+o');
  await page.getByRole('dialog', { name: 'Find conversation' }).getByRole('button', { name: 'Beta notes' }).click();
  await expect(page.getByText('Beta prompt', { exact: true })).toBeVisible();
  await page.getByLabel('Conversation transcript').focus();
  await page.keyboard.press('Alt+ArrowLeft');
  await expect(page.getByRole('heading', { name: 'New conversation' })).toBeVisible();
  await page.locator('main').focus();
  await page.keyboard.press('Alt+ArrowRight');
  await expect(page.getByText('Beta prompt', { exact: true })).toBeVisible();
  await page.keyboard.press('F11');
  await page.getByRole('textbox', { name: 'Message Hey' }).fill('Unsent Windows draft');
  await page.evaluate(() => (window as any).heyDesktopEvent('close'));
  await page.getByRole('dialog', { name: 'Close Hey?' }).getByRole('button', { name: 'Close Anyway' }).click();
  expect(await page.evaluate(() => (window as any).heyWindowActions)).toEqual(['fullscreen', 'show', 'close']);
});

test('Mac chrome uses a flush sidebar and a 52pt toolbar with aligned controls', async ({ page }) => {
  const toolbar = page.locator('.toolbar');
  const rail = page.getByRole('complementary', { name: 'Conversations' });
  const close = page.getByRole('button', { name: 'Hide sidebar' });
  await expect(page.locator('.top-edge')).toHaveCount(0);
  await expect(toolbar).toHaveCSS('height', '52px');
  await expect(toolbar).toHaveAttribute('data-tauri-drag-region', 'true');
  await expect(rail).toHaveCSS('border-radius', '0px');
  await expect(rail).toHaveCSS('border-right-width', '1px');
  expect(await rail.boundingBox()).toMatchObject({ x: 0, y: 0, width: 267 });
  await expect(close).toHaveCSS('left', '223px');
  for (const button of [close, ...await toolbar.getByRole('button').all()]) {
    expect(await button.boundingBox()).toMatchObject({ y: 8, height: 36 });
  }
  const splitter = page.getByRole('separator', { name: 'Resize sidebar' });
  await splitter.focus();
  await splitter.press('ArrowRight');
  await expect(close).toHaveCSS('left', '233px');
  await close.click();
  const open = page.getByRole('button', { name: 'Show sidebar' });
  await expect(open).toHaveCSS('left', '94px');
  expect(await open.boundingBox()).toMatchObject({ y: 8, height: 36 });
  await expect(toolbar).toHaveCSS('padding-left', '142px');

  await page.emulateMedia({ colorScheme: 'dark' });
  const surface = () => toolbar.evaluate(el => getComputedStyle(el, '::before').backgroundColor);
  const dark = await surface();
  await page.emulateMedia({ colorScheme: 'light' });
  await expect.poll(surface).not.toBe(dark);
});

test('Mac toolbar material appears only on interaction or transcript underlap', async ({ page }) => {
  const toolbar = page.locator('.toolbar');
  const material = () => toolbar.evaluate(el => getComputedStyle(el, '::before').opacity);
  await page.mouse.move(450, 180);
  await expect.poll(material).toBe('0');
  await toolbar.hover();
  await expect.poll(material).toBe('1');
  await page.mouse.move(450, 180);
  await expect.poll(material).toBe('0');

  await toolbar.getByRole('button', { name: 'Conversation options' }).focus();
  await expect.poll(material).toBe('1');
  await page.getByRole('textbox', { name: 'Message Hey' }).focus();
  await expect.poll(material).toBe('0');

  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  await page.evaluate(() => (window as any).heyAlphaEvent({ event: 'text', text: '\n\nExample output.\n\n'.repeat(60) }));
  const transcript = page.getByLabel('Conversation transcript');
  await expect.poll(() => transcript.evaluate(el => el.scrollTop)).toBeGreaterThan(100);
  await expect.poll(material).toBe('1');
  await transcript.evaluate(el => { el.scrollTop = 10; });
  await expect(toolbar).not.toHaveAttribute('data-underlap', 'true');
  await expect.poll(material).toBe('0');
});

for (const mode of ['docked', 'overlay'] as const) {
  test(`the ${mode} sidebar slides at full width in both directions`, async ({ page }) => {
    if (mode === 'overlay') await page.setViewportSize({ width: 720, height: 720 });
    const toggle = page.locator('.sidebar-toggle');
    const rail = page.locator('#hey-sidebar');
    await expect(toggle).toHaveAttribute('aria-expanded', mode === 'docked' ? 'true' : 'false');
    await expect(toggle).toHaveCSS('left', mode === 'docked' ? '223px' : '94px');
    const width = await rail.evaluate(el => el.getBoundingClientRect().width);
    expect(width).toBeGreaterThan(0);

    for (const expanded of [mode === 'overlay', mode === 'docked']) {
      const frame = await toggle.evaluate(async button => {
        button.click();
        await new Promise<void>(resolve => requestAnimationFrame(() => resolve()));
        const sidebar = document.querySelector<HTMLElement>('#hey-sidebar')!;
        const main = document.querySelector<HTMLElement>('main')!;
        const animations = button.closest('.workspace')!.getAnimations({ subtree: true })
          .filter(animation => animation instanceof CSSTransition);
        for (const animation of animations) {
          animation.pause();
          animation.currentTime = Number(animation.effect!.getComputedTiming().duration) / 2;
        }
        const { left, right, width } = sidebar.getBoundingClientRect();
        const { opacity, visibility } = getComputedStyle(sidebar);
        const mainLeft = main.getBoundingClientRect().left;
        for (const animation of animations) animation.finish();
        return { left, right, width, opacity, visibility, mainLeft };
      });
      expect(frame.width).toBeCloseTo(width);
      expect(frame.left).toBeLessThan(8);
      expect(frame.right).toBeGreaterThan(0);
      expect(frame.visibility).toBe('visible');
      expect(frame.opacity).toBe('1');
      if (mode === 'docked') expect(frame.right).toBeCloseTo(frame.mainLeft);
      else expect(frame.mainLeft).toBe(0);
      await expect(toggle).toHaveAttribute('aria-expanded', String(expanded));
      expect(await rail.evaluate(el => el.inert)).toBe(!expanded);
    }
  });
}

for (const mode of ['plain', 'Vim']) {
  test(`${mode} composer shows a focus ring only after Tab, until a key is used in it`, async ({ page }) => {
    const editor = page.getByRole('textbox', { name: 'Message Hey' });
    const ring = page.locator(mode === 'Vim' ? '.composer .cm-editor' : '.composer textarea');
    const tabIn = async () => {
      await page.keyboard.press('Shift+Tab');
      await expect(editor).not.toBeFocused();
      await page.keyboard.press('Tab');
      await expect(editor).toBeFocused();
      await expect(ring).toHaveCSS('outline-style', 'solid');
    };
    await editor.focus();
    await expect(editor).toBeFocused();
    await expect(ring).toHaveCSS('outline-style', 'none');
    await tabIn();
    await page.keyboard.type('a');
    await expect(ring).toHaveCSS('outline-style', 'none');
    if (mode === 'Vim') {
      await page.keyboard.press('Escape');
      await tabIn();
      await page.keyboard.press('h');
      await expect(ring).toHaveCSS('outline-style', 'none');
    }
    await tabIn();
    await editor.click();
    await expect(ring).toHaveCSS('outline-style', 'none');

    await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
    const transcript = page.getByLabel('Conversation transcript');
    await editor.focus();
    for (let i = 0; i < 20 && !await transcript.evaluate(el => el === document.activeElement); i++) await page.keyboard.press('Shift+Tab');
    await expect(transcript).toBeFocused();
    await expect(transcript).toHaveCSS('outline-style', 'none');
  });
}

test('Vim edits and undo stay inside the draft; pane motions do not type or send', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  await expect(editor).toBeFocused();
  await page.keyboard.type('alpha beta gamma');
  await page.keyboard.press('Escape');
  await page.keyboard.press('0');
  await page.keyboard.type('dw');
  await expect(editor).toHaveText('beta gamma');
  await page.keyboard.press('u');
  await expect(editor).toHaveText('alpha beta gamma');
  await page.keyboard.press('d');
  await page.keyboard.press('Escape');
  await expect(editor).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(editor).not.toBeFocused();
  await page.keyboard.press('h');
  await expect(page.getByRole('button', { name: 'Alpha project', exact: true })).toBeFocused();
  await page.keyboard.press('j');
  await expect(page.getByRole('button', { name: 'Beta notes', exact: true })).toBeFocused();
  await page.keyboard.press('l');
  await expect(page.getByLabel('Conversation transcript')).toBeFocused();
  await page.keyboard.press('i');
  await expect(editor).toBeFocused();
  await page.keyboard.type('beta draft');
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('second line');
  await expect(editor.locator('.cm-line')).toHaveCount(2);
  await page.keyboard.press('Escape');
  await page.keyboard.press('Meta+Enter');
  await expect(page.getByRole('article', { name: 'Your message' }).last()).toContainText('second line');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Meta+k');
  const search = page.getByRole('textbox', { name: 'Search conversations' });
  await search.focus();
  await page.keyboard.type('Beta');
  await expect(search).toHaveValue('Beta');
  await page.keyboard.press('Control+n');
  await expect(page.getByRole('dialog').getByRole('button', { name: 'Beta notes' })).toBeFocused();
  await expect(page.getByRole('dialog').getByRole('button', { name: 'Beta notes' })).toHaveCSS('outline-style', 'solid');
});

test('render rich content, fall back to source, and only request remote images on click', async ({ page }) => {
  let requests = 0;
  await page.route('https://images.example/example.png', route => {
    requests++;
    return route.fulfill({ contentType: 'image/png', body: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jR1cAAAAASUVORK5CYII=', 'base64') });
  });
  await page.getByRole('button', { name: 'Rich content', exact: true }).click();
  await expect(page.locator('.katex')).toHaveCount(4);
  await expect(page.locator('.katex-display')).toHaveCount(2);
  await expect(page.locator('.hljs-keyword').first()).toHaveText('fn');
  await expect(page.getByText('<script>bad()</script>', { exact: true })).toBeVisible();
  await page.getByRole('img', { name: 'Sent attachment' }).scrollIntoViewIfNeeded();
  await expect(page.getByRole('img', { name: 'Sent attachment' })).toHaveJSProperty('naturalWidth', 1);
  await expect(page.getByRole('img', { name: 'Mermaid diagram' })).toHaveJSProperty('complete', true);
  await expect(page.getByRole('img', { name: 'Mermaid diagram' })).not.toHaveJSProperty('naturalWidth', 0);
  await expect(page.getByText('Couldn’t render this diagram.', { exact: false })).toBeVisible();
  await expect(page.getByRole('img', { name: 'Inline image' })).toHaveJSProperty('naturalWidth', 1);
  await expect(page.getByText('Unsafe image · Image unavailable')).toBeVisible();
  expect(requests).toBe(0);
  await page.getByRole('button', { name: 'Load image · Remote example' }).click();
  await expect(page.getByRole('img', { name: 'Remote example' })).toHaveJSProperty('naturalWidth', 1);
  expect(requests).toBe(1);
});

test('Vim mode badges share existing controls without a permanent editor panel', async ({ page }) => {
  const badge = page.locator('.composer-bar').getByRole('status', { name: 'Vim mode' });
  const panel = page.locator('.composer .cm-vim-panel');
  await expect(badge).toHaveText('Insert');
  await expect(panel).toHaveCount(0);
  await page.keyboard.type('a draft');
  await page.keyboard.press('Escape');
  await expect(badge).toHaveText('Normal');
  await page.keyboard.press('v');
  await expect(badge).toHaveText('Visual');
  await expect(panel).toHaveCount(0);
  await page.keyboard.press('Escape');
  await page.keyboard.press(':');
  await expect(panel.locator('input')).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(panel).toHaveCount(0);
  await expect(page.getByRole('textbox', { name: 'Message Hey' })).toHaveText('a draft');

  await page.evaluate(() => (window as any).heyDesktopEvent('commands'));
  const commands = page.getByRole('dialog', { name: 'Commands' });
  await commands.getByRole('textbox', { name: 'Filter commands' }).fill('/goal');
  await commands.getByRole('button', { name: /\/goal/ }).click();
  const goal = page.getByRole('dialog', { name: 'Conversation goal' });
  const goalBadge = goal.locator('.dialog-buttons').getByRole('status', { name: 'Vim mode' });
  await expect(goalBadge).toHaveText('Normal');
  await expect(goal.locator('.cm-vim-panel')).toHaveCount(0);
  await goal.getByRole('textbox', { name: 'Conversation goal' }).press('i');
  await expect(goalBadge).toHaveText('Insert');
});

test('the goal badge follows the host, whichever client sets the goal', async ({ page }) => {
  const badge = page.locator('.composer').getByRole('button', { name: 'Goal', exact: true });
  const setElsewhere = (id: string, goal: string | null) => page.evaluate(({ id, goal }) => (window as any).heySetGoal(id, goal), { id, goal });
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
  await expect(page.getByText('Beta prompt')).toBeVisible();
  await expect(badge).toHaveCount(0);
  await setElsewhere('beta', 'all tests pass');
  await expect(badge).toHaveAttribute('title', 'all tests pass');
  await setElsewhere('beta', null);
  await expect(badge).toHaveCount(0);

  // A running conversation hears of it from the run it follows.
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  await page.evaluate(() => (window as any).heyAlphaEvent({ event: 'client', action: { action: 'set_goal', goal: 'lint is clean' } }));
  await expect(badge).toHaveAttribute('title', 'lint is clean');
});

test('Vim starts in Insert mode when returning to a new conversation', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const badge = page.locator('.composer').getByRole('status', { name: 'Vim mode' });
  await expect(editor).toBeFocused();
  await expect(badge).toHaveText('Insert');
  await page.keyboard.type('Keep this draft');
  await page.keyboard.press('Escape');
  await expect(badge).toHaveText('Normal');

  await page.getByRole('button', { name: 'Beta notes', exact: true }).click();
  await expect(badge).toHaveText('Normal');
  await page.getByRole('button', { name: 'Back', exact: true }).click();
  await expect(badge).toHaveText('Insert');
  await expect(editor).toHaveText('Keep this draft');

  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(editor).toBeFocused();
  await expect(badge).toHaveText('Insert');
});

test('Vim stays in Insert mode after sending the first message of a new conversation', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const badge = page.locator('.composer').getByRole('status', { name: 'Vim mode' });
  await expect(editor).toBeFocused();
  await page.keyboard.type('Start something new');
  // A real host answers after the key event, when React no longer renders synchronously.
  await page.evaluate(() => {
    const internals = (window as any).__TAURI_INTERNALS__;
    const invoke = internals.invoke;
    internals.invoke = async (command: string, args: any, options: any) => {
      if (args?.method === 'POST' && args.path?.endsWith('/run')) await new Promise(resolve => setTimeout(resolve, 50));
      return invoke(command, args, options);
    };
  });
  await page.keyboard.press('Enter');
  await expect(page.getByRole('heading', { name: 'New conversation' })).toHaveCount(0);
  await expect(editor.locator('.cm-placeholder')).toBeVisible();
  await expect(editor).toBeFocused();
  await expect(badge).toHaveText('Insert');
  await page.keyboard.type('and a follow-up');
  await expect(editor).toHaveText('and a follow-up');
});

test('Vim takes dictated text in Insert mode and switches modes by shortcut', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const badge = page.locator('.composer').getByRole('status', { name: 'Vim mode' });
  await expect(editor).toBeFocused();
  await page.keyboard.type('this is a test');
  await page.keyboard.press('Escape');
  await expect(badge).toHaveText('Normal');
  // Dictation inserts text without a key event.
  await page.keyboard.insertText(' delete');
  await expect(badge).toHaveText('Insert');
  await expect(editor).toHaveText('this is a test delete');

  await page.keyboard.press('Control+Meta+n');
  await expect(badge).toHaveText('Normal');
  await page.keyboard.press('Control+Meta+n');
  await expect(badge).toHaveText('Normal');
  await expect(editor).toBeFocused();
  await page.keyboard.type('0x');
  await expect(editor).toHaveText('his is a test delete');
  await page.keyboard.press('Control+Meta+i');
  await expect(badge).toHaveText('Insert');
  await page.keyboard.press('Control+Meta+i');
  await page.keyboard.type('T');
  await expect(editor).toHaveText('This is a test delete');

  await page.keyboard.press('F6');
  await expect(editor).not.toBeFocused();
  await page.keyboard.press('Control+Meta+i');
  await expect(editor).toBeFocused();
  await expect(badge).toHaveText('Insert');
});

test('Vim takes dictation without an input type and text carried in dataTransfer', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const badge = page.locator('.composer').getByRole('status', { name: 'Vim mode' });
  await expect(editor).toBeFocused();
  await page.keyboard.type('one');
  for (const [inputType, transfer, text] of [['', false, ' two'], ['insertText', true, ' three']] as const) {
    await page.keyboard.press('Escape');
    await expect(badge).toHaveText('Normal');
    const handled = await editor.evaluate((element, { inputType, transfer, text }) => {
      const event = new InputEvent('beforeinput', { inputType, data: transfer ? null : text, bubbles: true, cancelable: true });
      if (transfer) {
        const dataTransfer = new DataTransfer();
        dataTransfer.setData('text/plain', text);
        Object.defineProperty(event, 'dataTransfer', { value: dataTransfer });
      }
      return !element.dispatchEvent(event);
    }, { inputType, transfer, text });
    expect(handled).toBe(true);
    await expect(badge).toHaveText('Insert');
  }
  await expect(editor).toHaveText('one two three');
});

test('the Conversation menu follows the workspace and runs its actions, Vim modes included', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const badge = page.locator('.composer').getByRole('status', { name: 'Vim mode' });
  const state = () => page.evaluate(() => (window as any).heyMenuState);
  const act = (action: string) => page.evaluate(action => (window as any).heyDesktopEvent(action), action);
  const requests = (method: string, path: string) => page.evaluate(([method, path]) =>
    (window as any).heyTestRequests.filter((r: any) => r.method === method && r.path.endsWith(path)).length, [method, path]);
  await expect(editor).toBeFocused();
  await expect.poll(state).toEqual({ send: false, stop: false, plan: true, tasks: true, 'insert-mode': true, 'normal-mode': true });
  await act('normal-mode');
  await expect(badge).toHaveText('Normal');
  await act('insert-mode');
  await expect(badge).toHaveText('Insert');
  await act('plan');
  await expect(page.locator('.composer').getByRole('button', { name: 'Plan mode' })).toBeVisible();
  await act('tasks');
  await expect(page.getByRole('dialog', { name: 'Conversation tasks' })).toBeVisible();
  await expect.poll(state).toEqual({ send: false, stop: false, plan: false, tasks: false, 'insert-mode': false, 'normal-mode': false });
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);

  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect.poll(async () => (await state()).stop).toBe(true);
  await act('stop');
  await expect.poll(() => requests('DELETE', '/alpha/run')).toBe(1);

  await page.getByRole('button', { name: 'New conversation' }).click();
  await act('send');
  expect(await requests('POST', '/run')).toBe(0);
  await editor.fill('Sent from the menu');
  await expect.poll(async () => (await state()).send).toBe(true);
  await act('send');
  await expect.poll(() => requests('POST', '/run')).toBe(1);
});

test('conversation actions are visible without hovering', async ({ page }) => {
  await expect(page.getByRole('button', { name: 'Actions for Beta notes' })).toBeVisible();
});

test('the Vim Insert caret blinks on an empty draft, tracks typing, and yields to the Normal cursor', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  const cursorLayer = page.locator('.composer .cm-cursorLayer:not(.cm-vimCursorLayer)');
  const caret = cursorLayer.locator('.cm-cursor-primary');
  const block = page.locator('.composer .cm-fat-cursor');
  await expect(editor).toHaveAttribute('contenteditable', 'true');
  await expect(editor).toBeFocused();
  await expect(caret).toBeVisible();
  const emptyCaret = (await caret.boundingBox())!;
  for (const [theme, rgb] of [['dark', 'rgb(231, 226, 228)'], ['light', 'rgb(53, 46, 53)']]) {
    await page.evaluate(mode => { document.documentElement.dataset.theme = mode; }, theme);
    await expect(caret).toHaveCSS('border-left-color', rgb);
  }
  for (const [fraction, opacity] of [[0, '1'], [0.75, '0'], [1, '1']] as const) {
    await cursorLayer.evaluate((layer, fraction) => {
      const [blink] = layer.getAnimations();
      blink.pause();
      blink.currentTime = fraction * Number(blink.effect!.getTiming().duration);
    }, fraction);
    await expect(cursorLayer).toHaveCSS('opacity', opacity);
  }
  await page.keyboard.press('Shift+Enter');
  await page.keyboard.type('draft');
  await expect.poll(async () => (await caret.boundingBox())?.y).toBeGreaterThan(emptyCaret.y);
  await expect.poll(async () => (await caret.boundingBox())?.x).toBeGreaterThan(emptyCaret.x);
  await page.keyboard.press('Escape');
  await expect(caret).toBeHidden();
  await expect(block).toBeVisible();
  await page.keyboard.press('a');
  await expect(caret).toBeVisible();
  await expect(block).toBeHidden();
});

test('Vim Insert mode completes host mentions without sending the draft', async ({ page }) => {
  const editor = page.getByRole('textbox', { name: 'Message Hey' });
  await expect(editor).toBeFocused();
  await page.keyboard.type('Use @skill:rev');
  await expect(page.getByRole('option', { name: /review/i })).toBeVisible();
  await page.keyboard.press('Enter');
  await expect(editor).toContainText('Use @skill:review');
  await page.keyboard.type('and @thread:beta');
  await expect(page.getByRole('option', { name: /Beta notes/ })).toBeVisible();
  await page.keyboard.press('Tab');
  await page.keyboard.type('with @shared:quick');
  await page.getByRole('option', { name: /Quick Start/ }).click();
  await expect(editor).toContainText('Use @skill:review and @thread:beta with @"shared:docs/Quick Start.md"');
  await expect(editor).toBeFocused();
  const requests = () => page.evaluate(() => (window as any).heyTestRequests.filter((r: any) => r.method === 'POST' && r.path.endsWith('/run')));
  expect(await requests()).toHaveLength(0);
  await page.keyboard.press('Meta+Enter');
  await expect.poll(requests).toEqual([expect.objectContaining({ body: expect.objectContaining({ prompt: 'Use @skill:review and @thread:beta with @"shared:docs/Quick Start.md"' }) })]);
});

test('standalone @ opens the local attachment picker and removes the trigger on selection', async ({ page }) => {
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  await composer.fill('Please read @');
  const picker = page.waitForEvent('filechooser');
  await composer.press('Enter');
  await (await picker).setFiles({ name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('local content') });
  await expect(page.getByRole('button', { name: 'Remove notes.txt' })).toBeVisible();
  await expect(composer).toHaveValue('Please read ');
  await page.getByRole('button', { name: 'Send message' }).click();
  await expect.poll(() => page.evaluate(() => (window as any).heyTestRequests.find((r: any) => r.method === 'POST' && r.path.endsWith('/run'))?.body.attachments)).toEqual([
    { kind: 'file', path: 'notes.txt', text: 'local content' },
  ]);
});

test('preserve drafts across views, rename from context, edit previous prompt, and send', async ({ page }) => {
  const composer = page.getByRole('textbox', { name: 'Message Hey' });
  await composer.fill('Keep this new draft');
  await page.getByRole('button', { name: 'Beta notes', exact: true }).click({ button: 'right' });
  await page.getByRole('menuitem', { name: 'Rename…' }).click();
  await page.getByRole('textbox', { name: 'Rename conversation' }).fill('Renamed beta');
  await page.getByRole('button', { name: 'Save' }).click();
  await page.getByRole('button', { name: 'Renamed beta', exact: true }).click();
  await expect(page.getByText('formatted', { exact: true })).toBeVisible();
  await expect(composer).toHaveValue('');
  await page.getByRole('article', { name: 'Your message' }).hover();
  await page.getByRole('button', { name: 'Edit prompt', exact: true }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Edit prompt' }).click();
  await expect(composer).toHaveValue('Beta prompt');
  await page.getByRole('button', { name: 'New conversation' }).click();
  await expect(composer).toHaveValue('Keep this new draft');
  await page.getByRole('button', { name: 'Send message' }).click();
  await expect(page.getByText('Keep this new draft', { exact: true })).toBeVisible();
  await expect(composer).toHaveValue('');
});
