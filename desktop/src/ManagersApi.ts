import { api, messageOf } from './protocol';
import type { Connection, Project } from './protocol';

const memoriesPath = '/v1/memories';
const projectsPath = '/v1/projects';
export type RegisteredProjects = Record<string, Project>;

// A reconnect to the same URL can use a different account. Scope to the
// connection object returned by the handshake, not its URL.
const connectionIds = new WeakMap<Connection, number>();
let nextConnectionId = 0;
export function managerConnectionKey(connection: Connection): number {
  const existing = connectionIds.get(connection);
  if (existing !== undefined) return existing;
  const id = ++nextConnectionId;
  connectionIds.set(connection, id);
  return id;
}

export async function loadMemories(request = api): Promise<string[]> {
  const data = await request<unknown>('GET', memoriesPath);
  if (!Array.isArray(data) || !data.every(memory => typeof memory === 'string')) {
    throw new Error('The server didn’t return a memory list.');
  }
  // The actual identifier is the saved string. Duplicate identical lines in
  // the memory file cannot be addressed as separate entries.
  return [...new Set(data)];
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

export async function loadProjects(request = api): Promise<RegisteredProjects> {
  const data = await request<unknown>('GET', projectsPath);
  if (!isRecord(data) || !Object.values(data).every(isRecord)) {
    throw new Error('The server didn’t return a project registry.');
  }
  return data as RegisteredProjects;
}

export type MemoryChange = { kind: 'add'; text: string }
  | { kind: 'edit'; original: string; text: string }
  | { kind: 'forget'; original: string };

export async function changeMemory(change: MemoryChange, request = api): Promise<void> {
  try {
    switch (change.kind) {
      case 'add': await request('POST', memoriesPath, change.text.trim(), true); break;
      case 'edit': await request('PUT', memoriesPath, { old: change.original, new: change.text.trim() }, true); break;
      case 'forget': await request('DELETE', memoriesPath, change.original, true); break;
    }
  } catch (error) {
    const detail = messageOf(error);
    if (change.kind === 'add' && /^409\b/.test(detail)) {
      throw new Error('That memory is already saved.');
    }
    if (change.kind === 'forget' && /^404\b/.test(detail)) {
      throw new Error('The server couldn’t find that memory. Cancel and refresh the list.');
    }
    throw error;
  }
}

export function projectCanUnregister(name: string): boolean {
  // URL parsers normalize dot segments even when percent-encoded. Never
  // send a DELETE if the name cannot be represented as a path segment.
  return !!name && name !== '.' && name !== '..';
}

export async function unregisterProject(name: string, request = api): Promise<void> {
  if (!projectCanUnregister(name)) throw new Error('This project name cannot be used in a registry request.');
  try {
    await request('DELETE', `${projectsPath}/${encodeURIComponent(name)}`, undefined, true);
  } catch (error) {
    if (/^404\b/.test(messageOf(error))) {
      throw new Error('The server couldn’t find that project. Cancel and refresh the list.');
    }
    throw error;
  }
}

export function filterMemories(memories: string[], query: string): string[] {
  const needle = query.trim().toLowerCase();
  return memories.filter(memory => memory.toLowerCase().includes(needle));
}

export function projectLocations(project: Project): [string, string][] {
  const locations = project.locations;
  if (!locations || typeof locations !== 'object' || Array.isArray(locations)) return [];
  return Object.entries(locations)
    .filter((entry): entry is [string, string] => typeof entry[1] === 'string')
    .sort(([a], [b]) => a.localeCompare(b));
}

export function filterProjects(projects: RegisteredProjects, query: string): [string, Project][] {
  const needle = query.trim().toLowerCase();
  return Object.entries(projects)
    .filter(([name, project]) => !needle || [name, ...projectLocations(project).flat()]
      .some(value => value.toLowerCase().includes(needle)))
    .sort(([a], [b]) => a.localeCompare(b));
}
