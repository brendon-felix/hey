import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { applyEvent, canSteer, historyRows, mergeAttachments, newThreadId, readFiles, replyText, toolResult } from './protocol';
import type { Run } from './protocol';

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
