import assert from 'node:assert/strict';
import { test } from 'node:test';
import { isDictation } from './vimMode';

test('tells dictated text from keys, dead keys, and pasted text', () => {
  assert.equal(isDictation('insertText', ' delete', false), true);
  assert.equal(isDictation('', 'Hello', false), true);
  assert.equal(isDictation('', 'Hello', true), false);
  assert.equal(isDictation('', null, false), false);
  assert.equal(isDictation('insertCompositionText', 'Hello', false), true);
  assert.equal(isDictation('insertCompositionText', 'I', false), true);
  assert.equal(isDictation('insertCompositionText', 'I', true), false);
  assert.equal(isDictation('insertCompositionText', '^', false), false);
  assert.equal(isDictation('insertCompositionText', 'n', false), false);
  assert.equal(isDictation('insertFromPaste', 'pasted text', false), false);
  assert.equal(isDictation('insertText', null, false), false);
});
