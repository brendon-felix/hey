import assert from 'node:assert/strict';
import { test } from 'node:test';
import { desktopShortcut } from './shortcuts';

const event = (key: string, patch: Partial<KeyboardEvent> = {}) => ({
  key, altKey: false, ctrlKey: false, metaKey: false, shiftKey: false,
  defaultPrevented: false, isComposing: false, keyCode: 0, getModifierState: () => false, ...patch,
}) as KeyboardEvent;

test('honors platform modifiers, pane traversal, and fullscreen', () => {
  assert.equal(desktopShortcut(event('o', { metaKey: true }), true, true), 'open');
  assert.equal(desktopShortcut(event('O', { metaKey: true, shiftKey: true }), true, true), undefined);
  assert.equal(desktopShortcut(event('f', { ctrlKey: true, metaKey: true }), true, true), 'fullscreen');
  assert.equal(desktopShortcut(event('F11'), false, false), 'fullscreen');
  assert.equal(desktopShortcut(event('F6', { shiftKey: true }), true, true), 'previous-pane');
  assert.equal(desktopShortcut(event('ArrowRight', { altKey: true }), false, false), 'forward');
  assert.equal(desktopShortcut(event('ArrowRight', { altKey: true }), false, true), undefined);
});

test('sets the Vim mode directly on each platform', () => {
  assert.equal(desktopShortcut(event('i', { ctrlKey: true, metaKey: true }), true, true), 'insert-mode');
  assert.equal(desktopShortcut(event('n', { ctrlKey: true, metaKey: true }), true, true), 'normal-mode');
  assert.equal(desktopShortcut(event('i', { ctrlKey: true, altKey: true }), false, true), 'insert-mode');
  assert.equal(desktopShortcut(event('n', { ctrlKey: true, altKey: true }), false, true), 'normal-mode');
});

test('leaves Vim, ordinary typing, and IME input alone', () => {
  for (const key of ['[', 'w', 'd', 'p', 't', 'z']) {
    assert.equal(desktopShortcut(event(key, { ctrlKey: true }), false, true), undefined);
  }
  assert.equal(desktopShortcut(event('t', { metaKey: true }), true, true), undefined);
  assert.equal(desktopShortcut(event('i'), true, true), undefined);
  assert.equal(desktopShortcut(event('n', { ctrlKey: true, isComposing: true }), false, true), undefined);
  assert.equal(desktopShortcut(event('n', { ctrlKey: true, defaultPrevented: true }), false, true), undefined);
  assert.equal(desktopShortcut(event('n', { ctrlKey: true, getModifierState: key => key === 'AltGraph' }), false, true), undefined);
});
