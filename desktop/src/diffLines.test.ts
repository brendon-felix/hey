import assert from 'node:assert/strict';
import test from 'node:test';
import { diffHunks, htmlLines, splitRows } from './diffLines';
import { highlight } from './highlight';

test('split changes pair lines within one edit and keep blank changed lines', () => {
  const hunks = diffHunks('- a\n- b\n+ c\n\n+ \n+ - d\n…');
  assert.equal(hunks.length, 2);
  assert.deepEqual(splitRows(hunks[0]).map(row => [row.left?.text, row.right?.text]), [['a', 'c'], ['b', undefined]]);
  assert.deepEqual(splitRows(hunks[1]).map(row => row.note ?? row.right?.text), ['', '- d', '…']);
});

test('highlighted lines are balanced where a token crosses them', () => {
  const lines = htmlLines(highlight('/* a\n<b> */\nconst x = 1;', 'ts'));
  assert.equal(lines.length, 3);
  for (const line of lines) assert.equal(line.match(/<span/g)?.length, line.match(/<\/span>/g)?.length);
  assert.match(lines[1], /^<span class="hljs-comment">&lt;b&gt;/);
});
