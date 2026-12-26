import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { applyEvent, canSteer, changesOf, extraArgs, toolLabel, distinctLiveOutput, historyRows, mergeAttachments, mergeOutbox, newThreadId, partialJson, readFiles, renderedItems, replyText, toolOutcome, toolResult, waitingOutbox } from './protocol';
import type { Event, Outbox, Run, SavedMessage, Snapshot } from './protocol';

const emptyRun = (): Run => ({ cursor: -1, prompt: '', approvals: {}, parts: [], status: 'Waiting' });

test('timeline keeps a full-width run ID, skips replayed events, and matches tool results', () => {
  const id = '18446744073709551615';
  let run: Run = { cursor: -1, prompt: 'Check the repo', approvals: {}, parts: [], status: 'Waiting' };
  run = applyEvent(run, { event: 'began', at: 0, run: id });
  run = applyEvent(run, { event: 'text', at: 1, text: 'I checked ' });
  run = applyEvent(run, { event: 'text', at: 1, text: 'duplicate' });
  run = applyEvent(run, { event: 'text', at: 2, text: 'the repo.' });
  run = applyEvent(run, { event: 'tool_call', at: 3, name: 'shell', args: '{"command":"git status"}', call: 'a' });
  run = applyEvent(run, { event: 'tool_call', at: 4, name: 'read', args: '{"path":"README.md"}', call: 'b' });
  run = applyEvent(run, { event: 'tool_result', at: 5, result: { type: 'toolresult', id: 'a', content: [{ text: 'clean' }] } });
  run = applyEvent(run, { event: 'approval', at: 6, id: 0, ask: { kind: 'question', question: 'Continue?' } });
  assert.equal(run.id, id);
  assert.equal(replyText(run.parts), 'I checked the repo.');
  assert.equal(run.approvals[0].question, 'Continue?');
  const tool = run.parts[1];
  assert.equal(tool.kind, 'tool');
  assert.equal(toolResult(tool.result), 'clean');
  run = applyEvent(run, { event: 'end', at: 7, ending: { outcome: 'answered' } });
  assert.deepEqual(run.approvals, {});
});

test('a batch of edits names every file above its changes', () => {
  const part = { kind: 'tool' as const, name: 'edit_many', args: JSON.stringify({ files: [
    { path: 'a.ts', edits: [{ old_text: 'x', new_text: 'y' }] },
    { path: 'b.ts', edits: [{ old_text: '1', new_text: '2' }] },
  ] }) };
  assert.equal(toolLabel(part), 'a.ts, b.ts');
  assert.equal(changesOf(part), 'a.ts\n\n- x\n+ y\n\nb.ts\n\n- 1\n+ 2');
  assert.deepEqual(extraArgs(part), []);
});

test('reasoning produces status and timing without retaining its contents', () => {
  const duration = { secs: 1, nanos: 250_000_000 };
  let run = applyEvent(emptyRun(), { event: 'reasoning', at: 1, text: 'First, ' });
  assert.equal(run.status, 'Thinking');
  assert.deepEqual(run.parts, [{ kind: 'thought' }]);
  run = applyEvent(run, { event: 'reasoning', at: 2, text: 'check the repo.' });
  run = applyEvent(run, { event: 'thought', at: 3, duration });
  run = applyEvent(run, { event: 'thought', at: 4, duration });
  run = applyEvent(run, { event: 'reasoning', at: 5, text: 'One last check.' });
  run = applyEvent(run, { event: 'end', at: 6, ending: { outcome: 'interrupted' } });
  assert.deepEqual(run.parts, [
    { kind: 'thought', closed: true, duration },
    { kind: 'thought', closed: true, duration },
    { kind: 'thought', closed: true },
  ]);
  assert.equal(replyText(run.parts), '');
});

test('saved reasoning becomes a status marker and stays separate from the reply', () => {
  const [row] = historyRows([{ role: 'assistant', content: [
    { type: 'reasoning', text: 'Check the lockfile.\n\nThen run the tests.' },
    { type: 'reasoning' },
    { type: 'text', text: 'The tests passed.' },
  ] }]);
  assert.deepEqual(row.parts, [
    { kind: 'thought', closed: true },
    { kind: 'thought', closed: true },
    { kind: 'text', text: 'The tests passed.', closed: true },
  ]);
  assert.equal(replyText(row.parts), 'The tests passed.');
});

test('agent steps update only the matching card in order and use the outer replay cursor', () => {
  const events: Event[] = [
    { event: 'began', at: 0, run: 'root' },
    { event: 'agent_started', at: 1, agent: 'a', label: 'Review' },
    { event: 'agent_started', at: 2, agent: 'b', label: 'Build' },
    { event: 'agent', at: 3, agent: 'a', step: { event: 'reasoning', text: 'Read ' } },
    { event: 'agent', at: 4, agent: 'b', step: { event: 'text', text: 'Built.' } },
    { event: 'agent', at: 5, agent: 'a', step: { event: 'reasoning', text: 'the docs.' } },
    { event: 'agent', at: 6, agent: 'a', step: { event: 'thought' } },
    { event: 'agent', at: 7, agent: 'unknown', step: { event: 'text', text: 'Do not show' } },
    { event: 'agent', at: 8, agent: 'a', step: { event: 'tool_call', name: 'shell', args: '{}', call: 'check' } },
    { event: 'agent', at: 9, agent: 'a', step: { event: 'output', text: 'Running' } },
    { event: 'agent', at: 9, agent: 'a', step: { event: 'output', text: 'duplicate' } },
    { event: 'agent', at: 10, agent: 'a', step: { event: 'tool_result', result: { type: 'toolresult', id: 'check', content: [{ text: 'ok' }] } } },
    { event: 'agent', at: 11, agent: 'a', step: { event: 'notice', at: 999, text: 'One issue.' } },
    { event: 'agent', at: 12, agent: 'a', step: { event: 'end', ending: { outcome: 'failed', error: 'failed' } } },
    { event: 'agent_ended', at: 13, agent: 'a', error: 'Review failed' },
    { event: 'agent_ended', at: 14, agent: 'b', error: null },
    { event: 'text', at: 15, text: 'Parent reply.' },
  ];
  const run = events.reduce(applyEvent, emptyRun());
  assert.equal(run.cursor, 15);
  assert.equal(run.id, 'root');
  assert.equal(run.end, undefined);
  assert.equal(replyText(run.parts), 'Parent reply.');
  const [review, build] = run.parts;
  assert.equal(review.kind, 'agent');
  assert.equal(review.done, true);
  assert.equal(review.error, 'Review failed');
  assert.deepEqual(review.parts?.map(p => p.kind), ['thought', 'tool', 'notice']);
  const [thought, tool] = review.parts ?? [];
  assert.deepEqual(thought, { kind: 'thought', closed: true });
  assert.equal(tool.kind, 'tool');
  assert.equal(tool.output, 'Running');
  assert.equal(toolResult(tool.result), 'ok');
  assert.deepEqual(build, { kind: 'agent', id: 'b', label: 'Build', done: true, parts: [{ kind: 'text', text: 'Built.', closed: true }] });
});

test('agent steps can carry another agent timeline and a reused ID targets the latest card', () => {
  const step = (step: Event): Event => ({ event: 'agent', agent: 'outer', step });
  const events: Event[] = [
    { event: 'agent_started', agent: 'outer' },
    step({ event: 'agent_started', agent: 'inner', label: 'First task' }),
    step({ event: 'agent', agent: 'inner', step: { event: 'text', text: 'First answer' } }),
    step({ event: 'agent_ended', agent: 'inner' }),
    step({ event: 'agent_started', agent: 'inner', label: 'Second task' }),
    step({ event: 'agent', agent: 'inner', step: { event: 'text', text: 'Second answer' } }),
  ];
  const [outer] = events.reduce(applyEvent, emptyRun()).parts;
  assert.equal(outer.kind, 'agent');
  assert.deepEqual(outer.parts, [
    { kind: 'agent', id: 'inner', label: 'First task', done: true, parts: [{ kind: 'text', text: 'First answer', closed: true }] },
    { kind: 'agent', id: 'inner', label: 'Second task', parts: [{ kind: 'text', text: 'Second answer' }] },
  ]);
});

test('saved tool results stay with the assistant and edit targets use absolute history offsets', () => {
  const rows = historyRows([
    { role: 'user', content: [{ type: 'text', text: 'Check the repo' }] },
    { role: 'assistant', content: [{ type: 'toolcall', id: 'status', function: { name: 'shell', arguments: { command: 'git status' } } }] },
    { role: 'user', content: [{ type: 'toolresult', id: 'status', content: [{ text: 'clean' }] }] },
    { role: 'assistant', content: [{ type: 'text', text: 'No uncommitted changes.' }] },
    { role: 'user', content: [{ type: 'text', text: 'Thanks' }] },
  ], 40);
  assert.deepEqual(rows.map(row => [row.role, row.index]), [['user', 40], ['assistant', 44], ['user', 44]]);
  assert.equal(replyText(rows[1].parts), 'No uncommitted changes.');
});

test('attachments reject binary data and preserve valid UTF-8 and supported image media types', async () => {
  const files = await readFiles([new File(['hello'], 'notes.txt'), new File([new Uint8Array([0x89, 0x50])], 'photo.png', { type: 'image/png' })]);
  assert.deepEqual(files, [{ kind: 'file', path: 'notes.txt', text: 'hello' }, { kind: 'image', path: 'photo.png', media_type: 'png', data: 'iVA=' }]);
  await assert.rejects(readFiles([new File([new Uint8Array([0, 0xff])], 'data.bin')]), /UTF-8/);
  assert.equal(canSteer(files), false);
  assert.equal(canSteer(files.slice(0, 1)), true);
});

test('PDF picks cross the wire as PDF bytes and cannot be used for steering', async () => {
  const pdf = '%PDF-1.4\n%%EOF';
  const files = await readFiles([new File([pdf], 'Demo.PDF')]);
  assert.deepEqual(files, [{ kind: 'pdf', path: 'Demo.PDF', data: btoa(pdf) }]);
  assert.equal(canSteer(files), false);
  await assert.rejects(readFiles([new File(['not a PDF'], 'fake.pdf')]), /PDF header/);
});

test('the total attachment budget is checked across independent picks', () => {
  const first = { kind: 'file', path: 'a', text: 'x'.repeat(800_000) } as const;
  const second = { kind: 'file', path: 'b', text: 'y'.repeat(800_000) } as const;
  assert.equal(mergeAttachments([], [first]).length, 1);
  assert.throws(() => mergeAttachments([first], [second]), /too large/);
});

test('new IDs use the server’s file-safe timestamp and random suffix format', () => {
  const id = newThreadId(new Date(2026, 11, 16, 22, 21, 5, 470), 'aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee');
  assert.equal(id, '20261216-222105470_aaaaaaaabbbbcccc');
});

test('tool outcomes distinguish process exit, timeout, failure and unfinished calls', () => {
  const shell = { kind: 'tool', name: 'shell', args: {} } as const;
  const result = (text: string) => ({ content: [{ text }, { text: 'Hook notes' }] });
  assert.equal(toolOutcome(shell), undefined);
  assert.deepEqual(toolOutcome({ ...shell, result: result('[exit code 1]\nnoise\n[exit code 0]') }), { label: 'Exit 0', failed: false });
  assert.deepEqual(toolOutcome({ ...shell, result: result('output\n[exit code 17]') }), { label: 'Exit 17', failed: true });
  assert.deepEqual(toolOutcome({ ...shell, result: result('[timed out after 5s and stopped. It printed nothing]') }), { label: 'Timed out', failed: true });
  assert.deepEqual(toolOutcome({ ...shell, name: 'read', result: { is_error: true } }), { label: 'Failed', failed: true });
});

test('the inspector keeps distinct live output but drops duplicate terminal logs', () => {
  const part = { kind: 'tool', name: 'shell', args: {}, output: 'hello\n' } as const;
  assert.equal(distinctLiveOutput(part, 'hello\n[exit code 1]'), '');
  assert.equal(distinctLiveOutput(part, 'final\n[exit code 0]'), 'hello\n');
  assert.equal(distinctLiveOutput({ ...part, name: 'read' }, 'hello'), '');
});

const queued = (states: Record<string, string>, delivered: string[] = []): Outbox => ({
  paused: false, delivered, items: Object.entries(states).map(([id, state]) => ({ id, kind: 'steer', prompt: 'same text', state })),
});
const waitingIds = (outbox: Outbox, snapshot: Snapshot, run?: Run, drawn: string[] = []) =>
  waitingOutbox(outbox, renderedItems(snapshot, run), new Set(drawn)).items.map(item => item.id);

test('a queued message waits exactly until the conversation shows that item', () => {
  const snapshot: Snapshot = { messages: [], running: { prompt: 'same text', queued: 'first' } };
  let run = applyEvent({ ...emptyRun(), prompt: 'same text' }, { event: 'began', at: 0, run: '1' });
  const claimed = queued({ first: 'claimed', a: 'claimed', b: 'pending' });
  assert.deepEqual(waitingIds(claimed, snapshot, run), ['a', 'b']);
  // The host saved it before this window drew it.
  const behind = mergeOutbox(claimed, queued({ b: 'pending' }, ['first', 'a']));
  assert.deepEqual(waitingIds(behind, snapshot, run), ['a', 'b']);
  run = applyEvent(run, { event: 'steered', at: 1, prompt: 'same text', queued: 'a' });
  assert.deepEqual(waitingIds(behind, snapshot, run), ['b']);
  assert.deepEqual(waitingIds(claimed, snapshot, run), ['b'], 'a late poll brings nothing back');
});

test('a drawn message returns to the queue only when its delivery is unconfirmed', () => {
  const snapshot: Snapshot = { messages: [] };
  assert.deepEqual(waitingIds(queued({ a: 'claimed' }), snapshot, undefined, ['a']), []);
  assert.deepEqual(waitingIds(queued({ a: 'needs_review' }), snapshot, undefined, ['a']), ['a']);
  assert.deepEqual(mergeOutbox(queued({ a: 'pending' }), queued({})).items, [], 'withdrawn, not delivered');
});

test('saved steering is shown as a message and names its queue item', () => {
  const steer = '<user_message>\nThe user sent this while you were working. Take it into account as you go on:\n\nUse the other file\n</user_message>';
  const messages: SavedMessage[] = [
    { role: 'user', content: [{ type: 'text', text: 'Start', native: { item: { hey_outbox_id: 'a' } } }] },
    { role: 'assistant', content: [{ type: 'toolcall', id: 'x', function: { name: 'read', arguments: {} } }] },
    { role: 'user', content: [{ type: 'toolresult', id: 'x', content: [{ type: 'text', text: 'contents' }, { type: 'text', text: steer, native: { item: { hey_outbox_id: 'b' } } }] }] },
  ];
  assert.deepEqual([...renderedItems({ messages })], ['a', 'b']);
  const parts = historyRows(messages)[1].parts!;
  assert.equal(parts[0].kind === 'tool' && toolResult(parts[0].result), 'contents');
  assert.deepEqual(parts[1], { kind: 'steer', text: 'Use the other file' });
});

test('results that name their call reach it when calls run in parallel', () => {
  const call = (provider: string) => ({ provider });
  const rows = historyRows([
    { role: 'assistant', content: ['a', 'b'].map(id => ({ type: 'toolcall', id: call(id), function: { name: 'read', arguments: { path: id } } })) },
    { role: 'user', content: ['a', 'b'].map(id => ({ type: 'toolresult', call: call(id), content: [{ type: 'text', text: `contents of ${id}` }] })) },
  ]);
  assert.deepEqual(rows[0].parts!.map(part => part.kind === 'tool' && toolResult(part.result)), ['contents of a', 'contents of b']);
});

test('arguments are readable while they are written', () => {
  assert.deepEqual(partialJson('{"path":"a.ts","content":"one\\ntw'), { path: 'a.ts', content: 'one\ntw' });
  assert.deepEqual(partialJson('{"path":"a.ts","con'), { path: 'a.ts' });
  assert.deepEqual(partialJson('{"path":"a\\'), { path: 'a' });
  assert.equal(partialJson(''), undefined);
});
