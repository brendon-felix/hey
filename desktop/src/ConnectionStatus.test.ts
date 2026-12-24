import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { ConnectionStatus, RefreshWorkspaceButton } from './ConnectionStatus';
import type { ActivityLink, RefreshState } from './useWorkspace';

const status = (link: ActivityLink, offline = false, refresh: RefreshState = 'idle') =>
  renderToStaticMarkup(createElement(ConnectionStatus, { link, offline, refresh, onSettings: () => {} }));

test('activity status distinguishes startup, reconnecting, and a failed stream', () => {
  assert.match(status('connecting'), /Waiting for live updates/);
  assert.match(status('reconnecting'), /Open conversations and queue information may be out of date/);
  assert.match(status('unavailable'), /Live updates unavailable.*<button[^>]*>Connection settings<\/button>/);
  assert.doesNotMatch(status('unavailable'), /Network appears offline/);
});

test('an offline hint does not override live activity, and a refreshed list does not imply live activity', () => {
  assert.match(status('live', true), /data-connection-state="live"/);
  assert.match(status('reconnecting', true), /Network appears offline/);
  const refreshed = status('unavailable', false, 'updated');
  assert.match(refreshed, /data-connection-state="unavailable"/);
  assert.match(refreshed, /Conversations refreshed\./);
  assert.doesNotMatch(refreshed, /Live updates active/);
});

test('refresh feedback distinguishes list and conversation failures, and retry stays keyboard focusable while pending', () => {
  assert.match(status('live', false, 'list-failed'), /role="status".*refresh the conversation list/);
  assert.match(status('live', false, 'conversation-failed'), /role="status".*refresh this conversation/);
  const button = renderToStaticMarkup(createElement(RefreshWorkspaceButton, { pending: true, shortcut: 'Ctrl+R', onRefresh: () => {} }));
  assert.match(button, /<button[^>]*aria-label="Refresh workspace"[^>]*aria-disabled="true"/);
  assert.doesNotMatch(button, /\sdisabled[\s=>]/);
});
