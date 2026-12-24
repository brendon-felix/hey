import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readTasks, scopedTasks, taskProgress, watchTasks } from './TasksData';
import type { TasksResult } from './TasksData';

const ready: TasksResult = { kind: 'ready', tasks: [{ text: 'Write tests', status: 'in_progress' }] };
const empty: TasksResult = { kind: 'ready', tasks: [] };

function scheduler() {
  const pending = new Set<() => void>();
  return {
    pending,
    schedule(run: () => void) { pending.add(run); return () => { pending.delete(run); }; },
    tick() { for (const run of [...pending]) { pending.delete(run); run(); } },
  };
}

const settled = () => new Promise(resolve => setImmediate(resolve));

test('loads the canonical task list with a thread-scoped GET, preserving order and task text', async () => {
  const tasks = [
    { text: '  Pending  ', status: 'pending' },
    { text: 'Done', status: 'done' },
    { text: 'Pending\nsecond line', status: 'in_progress' },
    { text: 'Also done', status: 'done' },
  ];
  const result = await readTasks('thread:one/two', async (method, path) => {
    assert.equal(method, 'GET');
    assert.equal(path, '/v1/threads/thread%3Aone%2Ftwo/tasks');
    return { tasks };
  });
  assert.deepEqual(result, { kind: 'ready', tasks });
  assert.equal(result.kind, 'ready');
  assert.deepEqual(taskProgress(result.tasks), { pending: 1, in_progress: 1, done: 2 });
});

test('distinguishes an empty list from unsupported hosts and invalid responses', async () => {
  assert.deepEqual(await readTasks('a', async () => ({ tasks: [] })), empty);
  assert.deepEqual(await readTasks('a', async () => { throw '404 Not Found'; }), { kind: 'unavailable' });
  assert.deepEqual(await readTasks('a', async () => { throw '403 Forbidden'; }), { kind: 'error' });
  assert.deepEqual(await readTasks('a', async () => { throw '500 mentions 404'; }), { kind: 'error' });
  for (const body of [null, [], { todos: [] }, { tasks: null }, { tasks: [null] }, { tasks: [{ text: 'Task', status: 'unknown' }] }]) {
    assert.deepEqual(await readTasks('a', async () => body), { kind: 'error' });
  }
  assert.deepEqual(await readTasks('..', async () => assert.fail('Unexpected GET')), { kind: 'unavailable' });
});

test('a previous thread, account or panel opening never supplies the visible tasks', () => {
  const connection = { url: 'https://hey.example' };
  const scope = { connection, threadId: 'old' };
  const loaded = { scope, result: ready };
  assert.deepEqual(scopedTasks(scope, loaded), ready);
  assert.deepEqual(scopedTasks(null, loaded), { kind: 'idle' });
  assert.deepEqual(scopedTasks({ connection, threadId: 'new' }, loaded), { kind: 'loading' });
  assert.deepEqual(scopedTasks({ connection: { ...connection }, threadId: 'old' }, loaded), { kind: 'loading' });
  assert.deepEqual(scopedTasks({ ...scope }, loaded), { kind: 'loading' });
});

test('polling applies replacement and clearing, ignores duplicate snapshots, and stops on close', async () => {
  const timer = scheduler();
  const results: TasksResult[] = [];
  let reads = 0;
  const stop = watchTasks('a', result => results.push(result), async id => {
    assert.equal(id, 'a');
    reads++;
    if (reads === 1) return ready;
    if (reads === 2) return { ...ready };
    if (reads === 3) return { kind: 'ready', tasks: [{ text: 'Write tests', status: 'done' }] };
    return empty;
  }, timer.schedule);
  await settled();
  for (let i = 0; i < 3; i++) { timer.tick(); await settled(); }
  assert.deepEqual(results, [ready, { kind: 'ready', tasks: [{ text: 'Write tests', status: 'done' }] }, empty]);
  assert.equal(timer.pending.size, 1);
  stop();
  assert.equal(timer.pending.size, 0);
  timer.tick();
  assert.equal(reads, 4);
});

test('an in-flight response from a closed subscription is discarded without scheduling another read', async () => {
  const timer = scheduler();
  let resolve!: (result: TasksResult) => void;
  const promise = new Promise<TasksResult>(done => { resolve = done; });
  const results: TasksResult[] = [];
  const stop = watchTasks('old', result => results.push(result), () => promise, timer.schedule);
  stop();
  resolve(ready);
  await settled();
  assert.deepEqual(results, []);
  assert.equal(timer.pending.size, 0);
});
