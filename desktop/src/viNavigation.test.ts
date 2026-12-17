import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { ViNavigation } from './viNavigation';

test('vi navigation accepts counts, half-pages, and gg/G', () => {
  const nav = new ViNavigation();
  assert.equal(nav.key('1', false, 'sidebar', 0), 'pending');
  assert.equal(nav.key('0', false, 'sidebar', 1), 'pending');
  assert.deepEqual(nav.key('j', false, 'sidebar', 2), { kind: 'vertical', delta: 10 });
  assert.equal(nav.key('g', false, 'sidebar', 3), 'pending');
  assert.deepEqual(nav.key('g', false, 'sidebar', 4), { kind: 'first' });
  assert.deepEqual(nav.key('G', false, 'sidebar', 5), { kind: 'last' });
  assert.deepEqual(nav.key('u', true, 'sidebar', 6), { kind: 'half-page', delta: -1 });
});

test('prefixes expire and do not cross panes or unrelated keystrokes', () => {
  const nav = new ViNavigation();
  nav.key('5', false, 'sidebar', 0);
  assert.deepEqual(nav.key('k', false, 'main', 1), { kind: 'vertical', delta: -1 });
  nav.key('6', false, 'main', 2);
  assert.deepEqual(nav.key('j', false, 'main', 2000), { kind: 'vertical', delta: 1 });
  nav.key('g', false, 'main', 2001);
  assert.equal(nav.key('Escape', false, 'main', 2002), undefined);
  assert.equal(nav.key('g', false, 'main', 2003), 'pending');
});
