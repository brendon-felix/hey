import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { replyText } from './protocol';
import type { Part } from './protocol';
import { copy, ResponseActions } from './ResponseActions';
import { isActivity, liveActivityLabel, ResponseActivity } from './ResponseActivity';

// Defense in depth: even if an old or malformed source supplies an extra
// field, the presentation must not read it.
const thought = {
  kind: 'thought' as const,
  get text(): string { throw new Error('Private thought text was read'); },
};
const savedThought = (duration?: Extract<Part, { kind: 'thought' }>['duration']) =>
  ({ kind: 'thought' as const, closed: true, duration, text: 'not public' });

const noop = () => {};
function activityMarkup(parts: Part[], live: boolean): string {
  return renderToStaticMarkup(createElement(ResponseActivity, {
    parts: parts.filter(isActivity),
    inspect: noop,
    live,
    renderAgent: (children, working) => createElement(ResponseActivity, {
      parts: children.filter(isActivity), inspect: noop, live: working, renderAgent: () => null,
    }),
  }));
}

test('thinking renders lifecycle metadata only, without an empty disclosure', () => {
  const live = activityMarkup([thought], true);
  assert.match(live, /Thinking…/);
  assert.doesNotMatch(live, /<details|<button/);
  const saved = activityMarkup([
    savedThought(),
    savedThought({ secs: 64, nanos: 0 }),
    savedThought({ secs: 0, nanos: 400_000_000 }),
  ], false);
  assert.match(saved, /Thinking complete/);
  assert.match(saved, /Thought for 1m 4s/);
  assert.match(saved, /Thought for &lt;1s/);
  assert.doesNotMatch(saved, /not public|Copy reasoning/);
});

test('activity disclosures expose progress and failures separately and keep nested tool details', () => {
  const parts: Part[] = [
    { kind: 'tool', name: 'shell', args: { command: 'check' }, machine: 'fermi', result: { content: [{ type: 'text', text: 'result\n[exit code 17]' }] } },
    { kind: 'tool', name: 'shell', args: { command: 'retry' }, output: 'live output' },
    thought,
    { kind: 'agent', id: 'notes', label: 'Review files', done: true, parts: [
      savedThought(),
      { kind: 'tool', name: 'read', args: { path: 'report.txt' }, result: {} },
    ] },
  ];
  assert.equal(liveActivityLabel(parts), 'Thinking. 1 action in progress. 1 action failed');
  const markup = activityMarkup(parts, true);
  assert.match(markup, /<details class="activity-group response-activity"><summary>/);
  assert.match(markup, /2 commands · 1 subagent/);
  assert.match(markup, /1 in progress/);
  assert.match(markup, /1 failed/);
  assert.match(markup, /Exit 17/);
  assert.match(markup, /aria-haspopup="dialog"/);
  assert.match(markup, /fermi/);
  assert.match(markup, /Review files/);
  assert.match(markup, /report\.txt/);
  assert.match(markup, /Completed/);
  assert.doesNotMatch(markup, /not public|View subagent details/);
  const saved = activityMarkup(parts, false);
  assert.match(saved, /No result/);
  assert.doesNotMatch(saved, /In progress|in progress|Thinking…/);
});

test('response actions are labeled and only copy public reply text', () => {
  const text = replyText([thought, { kind: 'text', text: '**Public**' }, { kind: 'text', text: 'Second paragraph.' }]);
  assert.equal(text, '**Public**\n\nSecond paragraph.');
  const saved = renderToStaticMarkup(createElement(ResponseActions, { role: 'assistant', text, onFork: noop }));
  assert.match(saved, /aria-label="Response actions"/);
  assert.match(saved, /aria-label="Copy response"/);
  assert.match(saved, /role="status"/);
  assert.match(saved, />Branch from here<\/button>/);
  const live = renderToStaticMarkup(createElement(ResponseActions, { role: 'assistant', text, live: true }));
  assert.match(live, /aria-label="Copy response so far"/);
  assert.doesNotMatch(live, /Branch from here/);
  const user = renderToStaticMarkup(createElement(ResponseActions, { role: 'user', text: '', onEdit: noop }));
  assert.match(user, />Edit prompt<\/button>/);
  assert.doesNotMatch(user, /Copy message/);
});

test('clipboard writes preserve text and report both rejected and unavailable clipboard access', async () => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
  try {
    let copied: string | undefined;
    const restore = (clipboard: unknown) => Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { clipboard } });
    restore({ writeText: async (value: string) => { copied = value; } });
    await copy('**Public Markdown**\n');
    assert.equal(copied, '**Public Markdown**\n');
    restore({ writeText: async () => { throw new Error('permission denied'); } });
    await assert.rejects(copy('test'), /permission denied/);
    restore(undefined);
    await assert.rejects(copy('test'), TypeError);
  } finally {
    if (descriptor) Object.defineProperty(globalThis, 'navigator', descriptor);
    else Reflect.deleteProperty(globalThis, 'navigator');
  }
});
