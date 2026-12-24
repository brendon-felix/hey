import assert from 'node:assert/strict';
import { test } from 'node:test';
import {
  changeMemory, filterMemories, filterProjects, loadMemories, loadProjects,
  managerConnectionKey, projectLocations, unregisterProject,
} from './ManagersApi';
import type { Connection, api } from './protocol';

test('a reauthenticated connection to the same URL gets a different manager scope', () => {
  const connection: Connection = { url: 'https://example.test', defaults: { model: 'model', thinking: null } };
  assert.equal(managerConnectionKey(connection), managerConnectionKey(connection));
  assert.notEqual(managerConnectionKey(connection), managerConnectionKey({ ...connection }));
});

test('managers load authenticated list endpoints and reject invalid list shapes', async () => {
  const calls: unknown[][] = [];
  const request: typeof api = async <T>(...args: Parameters<typeof api>) => {
    calls.push(args);
    return (args[1] === '/v1/memories' ? ['one', 'one', 'two'] : { Demo: { locations: {} } }) as T;
  };
  assert.deepEqual(await loadMemories(request), ['one', 'two']);
  assert.deepEqual(await loadProjects(request), { Demo: { locations: {} } });
  const invalid: typeof api = async <T>() => null as T;
  await assert.rejects(loadMemories(invalid), /didn’t return a memory list/);
  await assert.rejects(loadProjects(invalid), /didn’t return a project registry/);
  assert.deepEqual(calls, [['GET', '/v1/memories'], ['GET', '/v1/projects']]);
});

test('memory writes match host JSON bodies and preserve the original string exactly', async () => {
  const calls: unknown[][] = [];
  const request: typeof api = async <T>(...args: Parameters<typeof api>) => { calls.push(args); return null as T; };
  await changeMemory({ kind: 'add', text: ' new memory ' }, request);
  await changeMemory({ kind: 'edit', original: ' original ', text: ' new wording ' }, request);
  await changeMemory({ kind: 'forget', original: ' original ' }, request);
  assert.deepEqual(calls, [
    ['POST', '/v1/memories', 'new memory', true],
    ['PUT', '/v1/memories', { old: ' original ', new: 'new wording' }, true],
    ['DELETE', '/v1/memories', ' original ', true],
  ]);
});

test('memory errors distinguish conflicts and missing entries, retaining unexpected server errors', async () => {
  const conflict = async () => { throw '409 Conflict'; };
  const missing = async () => { throw '404 Not Found'; };
  const refused = async () => { throw '403 Forbidden: check the server token'; };
  await assert.rejects(changeMemory({ kind: 'add', text: 'existing' }, conflict), /already saved/);
  await assert.rejects(changeMemory({ kind: 'forget', original: 'gone' }, missing), /couldn’t find that memory/);
  await assert.rejects(changeMemory({ kind: 'edit', original: 'before', text: 'after' }, refused), e => e === '403 Forbidden: check the server token');
});

test('unregister deletes the encoded registry entry and never sends dot segments', async () => {
  const calls: unknown[][] = [];
  const request: typeof api = async <T>(...args: Parameters<typeof api>) => { calls.push(args); return null as T; };
  await unregisterProject('A/B #1', request);
  await assert.rejects(unregisterProject('..', request), /cannot be used/);
  await assert.rejects(unregisterProject('.', request), /cannot be used/);
  await assert.rejects(unregisterProject('', request), /cannot be used/);
  await assert.rejects(unregisterProject('gone', async () => { throw '404 Not Found'; }), /couldn’t find that project/);
  assert.deepEqual(calls, [['DELETE', '/v1/projects/A%2FB%20%231', undefined, true]]);
});

test('memory and project searches are case-insensitive without altering stored strings', () => {
  assert.deepEqual(filterMemories(['Use Vim', 'New York'], ' vim '), ['Use Vim']);
  assert.deepEqual(filterMemories(['Use Vim', 'New York'], ''), ['Use Vim', 'New York']);
  const projects = { Hazel: { locations: { turing: '/Projects/Hazel', pluto: 'C:/Source/Hazel' } }, Alder: {} };
  assert.deepEqual(filterProjects(projects, '').map(([name]) => name), ['Alder', 'Hazel']);
  assert.deepEqual(filterProjects(projects, ' PLaTO '), []);
  assert.deepEqual(filterProjects(projects, ' PLUTO ').map(([name]) => name), ['Hazel']);
  assert.deepEqual(filterProjects(projects, 'C:/source').map(([name]) => name), ['Hazel']);
  assert.deepEqual(projectLocations(projects.Hazel), [['pluto', 'C:/Source/Hazel'], ['turing', '/Projects/Hazel']]);
  assert.deepEqual(projectLocations(projects.Alder), []);
  assert.deepEqual(projectLocations({ locations: { malformed: { path: '/somewhere' }, valid: 'C:/path' } }), [['valid', 'C:/path']]);
});
