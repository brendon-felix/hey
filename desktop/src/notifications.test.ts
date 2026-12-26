import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { activityNotification } from './notifications';
import type { Activity } from './protocol';

const activity = (status: string, run = '18446744073709551615', archived = false): Activity => ({ thread: { status, run, archived } });

test('nothing alerts of what happened while a client was focused', () => {
  for (const status of ['asking', 'unseen']) {
    const next = activity(status);
    for (const value of Object.values(next)) value.attended = true;
    assert.equal(activityNotification(activity('running'), next), undefined);
  }
});

test('initial and reconnect snapshots, heartbeats, and viewed updates stay silent', () => {
  for (const status of ['running', 'asking', 'unseen']) {
    assert.equal(activityNotification(undefined, activity(status)), undefined);
    assert.equal(activityNotification(activity(status), activity(status)), undefined);
  }
  assert.equal(activityNotification(activity('unseen'), activity('idle')), undefined);
  assert.equal(activityNotification(activity('idle'), activity('unseen')), undefined);
  assert.equal(activityNotification({}, { thread: { status: 'unseen' } }), undefined);
});

test('new action requests and unseen run completions are detected across conversations', () => {
  assert.equal(activityNotification(activity('running'), activity('asking')), 'action');
  assert.equal(activityNotification(activity('asking'), activity('asking', '18446744073709551614')), 'action');
  assert.equal(activityNotification(activity('asking'), activity('unseen')), 'completion');
  assert.equal(activityNotification(activity('running'), activity('unseen')), 'completion');
  assert.equal(activityNotification(activity('unseen'), activity('unseen', '18446744073709551614')), 'completion');
  assert.equal(activityNotification({}, activity('unseen')), 'completion');
});

test('archived threads stay silent, and action takes precedence in a burst', () => {
  assert.equal(activityNotification(activity('running'), activity('unseen', '123', true)), undefined);
  assert.equal(activityNotification(activity('asking', '123', true), activity('asking', '123')), undefined);
  assert.equal(activityNotification({}, { ...activity('unseen'), other: { run: '1', status: 'asking' } }), 'action');
});
