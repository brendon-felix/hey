import { expect, test } from '@playwright/test';

const run = '18446744073709551615';

test.beforeEach(async ({ page }) => {
  await page.addInitScript(runId => {
    type Listener = (data: { index: number; message: unknown }) => void;
    const pending = new Map<string, () => void>();
    const callbacks = new Map<number, Listener>();
    const requests: { method: string; path: string; body: any }[] = [];
    const threads = [
      { id: 'alpha', title: 'Alpha project', status: 'running' },
      { id: 'beta', title: 'Beta notes', status: 'idle' },
    ];
    const histories: Record<string, unknown[]> = {
      alpha: [{ role: 'user', content: [{ type: 'text', text: 'Previous alpha prompt' }] }],
      beta: [{ role: 'user', content: [{ type: 'text', text: 'Beta prompt' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'A **formatted** response.' }] }],
    };
    const remote = { url: 'https://test.example/', defaults: { model: 'fake/everyday', thinking: null } };
    const queue: { id: string; kind: string; prompt: string; state: string }[] = [];
    let paused = false;
    let alphaRunning = true;
    let callback = 0;
    let endAlpha = () => {};
    Object.defineProperty(navigator, 'platform', { value: 'MacIntel' });
    if (!location.search.includes('vim')) localStorage.setItem('hey.vim', 'off');
    Object.defineProperty(window, 'heyTestRequests', { value: requests });
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {
      transformCallback(fn: Listener) { callbacks.set(++callback, fn); return callback; },
      unregisterCallback(id: number) { callbacks.delete(id); },
      invoke(command: string, args: any) {
        if (command === 'connect_cli') return Promise.resolve(remote);
        if (command === 'cancel_stream') { pending.get(args.id)?.(); return Promise.resolve(); }
        if (command === 'api_stream') {
          const to = callbacks.get(args.onEvent.id);
          let index = 0;
          const emit = (message: unknown) => to?.({ index: index++, message });
          const keep = () => new Promise<void>(resolve => pending.set(args.id, resolve));
          const url = new URL(args.path, remote.url);
          const id = url.pathname.split('/')[3];
          if (url.pathname === '/v1/activity') { emit({ alpha: { run: runId, status: 'running' } }); return keep(); }
          emit({ messages: histories[id] ?? [], plan: false, running: id === 'alpha' && alphaRunning ? { prompt: 'Current run' } : null });
          if (args.firstOnly || id !== 'alpha' || !alphaRunning) return Promise.resolve();
          emit({ event: 'began', at: 0, run: runId });
          emit({ event: 'tool_call', at: 1, name: 'shell', args: '{"command":"git status"}' });
          emit({ event: 'output', at: 2, text: 'working tree clean' });
          emit({ event: 'tool_result', at: 3, result: { content: [{ type: 'text', text: 'Done' }] } });
          emit({ event: 'text', at: 4, text: 'I checked the repository.' });
          endAlpha = () => { emit({ event: 'end', at: 5, saved: 1, ending: { outcome: 'interrupted' } }); pending.get(args.id)?.(); };
          return keep();
        }
        if (command !== 'api_request') return Promise.reject('Unexpected command');
        const { method, path, body } = args;
        requests.push({ method, path, body });
        if (path === '/v1/threads') return Promise.resolve(threads);
        if (path === '/v1/models') return Promise.resolve({ models: [] });
        if (path === '/v1/projects') return Promise.resolve({});
        if (path.endsWith('/outbox') && method === 'GET') return Promise.resolve({ items: [...queue], paused });
        if (path.endsWith('/outbox/pause')) { paused = body; return Promise.resolve(null); }
        if (path.endsWith('/outbox') && method === 'POST') {
          queue.push({ id: body.id, kind: body.kind, state: 'pending', prompt: body.message?.prompt ?? body.request?.prompt }); return Promise.resolve(null);
        }
        if (path.includes('/outbox/') && method === 'DELETE') { const i = queue.findIndex(q => q.id === path.split('/').at(-1)); if (i >= 0) queue.splice(i, 1); return Promise.resolve(null); }
        if (path.endsWith('/run') && method === 'DELETE') { alphaRunning = false; endAlpha(); return Promise.resolve(null); }
        if (path.endsWith('/run') && method === 'POST') {
          const id = path.split('/')[3];
          histories[id] = [...histories[id] ?? [], { role: 'user', content: [{ type: 'text', text: body.prompt }] }];
          return Promise.resolve(null);
        }
        if (path.endsWith('/title')) { const t = threads.find(t => t.id === path.split('/')[3]); if (t) t.title = body; return Promise.resolve(null); }
        if (path.endsWith('/edit-latest')) return Promise.resolve(body.confirmed ? { status: 'draft', text: 'Beta prompt' } : { status: 'confirm', reason: 'Edit the saved prompt', target: { kind: 'saved', count: 2 } });
        return Promise.resolve(null);
      },
    } });
  }, run);
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'What are we working on?' })).toBeVisible();
});

test('inspect tool output and queue, steer, or interrupt without swapping threads', async ({ page }) => {
  await page.getByRole('button', { name: 'Alpha project', exact: true }).click();
  await expect(page.getByText('I checked the repository.')).toBeVisible();
  await page.getByText('1 command', { exact: true }).click();
  await page.getByRole('button', { name: /shell.*git status/ }).click();
  await expect(page.getByRole('dialog')).toContainText('working tree clean');
  await page.keyboard.press('Escape');

  const composer = page.getByRole('textbox', { name: 'Message to Hey' });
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

test('the Mac sidebar toggle stays level with the lights and travels with the rail', async ({ page }) => {
  const close = page.getByRole('button', { name: 'Hide sidebar' });
  await expect(close).toHaveCSS('top', '12px');
  await expect(close).toHaveCSS('left', '227px');
  const splitter = page.getByRole('separator', { name: 'Resize sidebar' });
  await splitter.focus();
  await splitter.press('ArrowRight');
  await expect(close).toHaveCSS('left', '237px');
  await close.click();
  const open = page.getByRole('button', { name: 'Show sidebar' });
  await expect(open).toHaveCSS('left', '86px');
  await expect(open).toHaveCSS('top', '12px');
  await expect(page.locator('.top-edge')).toHaveCSS('height', '64px');
});

test('Vim edits and undo stay inside the draft; pane motions do not type or send', async ({ page }) => {
  await page.goto('/?vim');
  await page.evaluate(() => localStorage.removeItem('hey.vim'));
  await page.reload();
  const editor = page.getByRole('textbox', { name: 'Message to Hey' });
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
});

test('preserve drafts across views, rename from context, edit previous prompt, and send', async ({ page }) => {
  const composer = page.getByRole('textbox', { name: 'Message to Hey' });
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
