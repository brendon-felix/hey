export type Mention = { from: number; to: number; query: string; raw: string };
export type Skill = { name: string; description: string };
export type MentionChoice = { kind: 'local' | 'skill' | 'thread' | 'shared'; label: string; detail: string; value?: string; browse?: boolean };

// Match hey's mention boundaries, including quoted paths and replacement of
// the token suffix when the cursor is in the middle rather than at its end.
export function mentionAt(text: string, cursor: number): Mention | undefined {
  for (const match of text.matchAll(/(^|[\s([{])@(?:"([^"]*)(?:"|$)|([^\s"]*))/gu)) {
    const from = match.index + match[1].length;
    const end = match.index + match[0].length;
    if (cursor <= from || cursor > end) continue;
    // Leave trailing sentence punctuation after the completion, as the host does.
    const trailing = match[2] === undefined ? text.slice(cursor, end).match(/[,.!?;:)\]}]+$/)?.[0].length ?? 0 : 0;
    const to = end - trailing;
    const raw = text.slice(from, to);
    const typed = text.slice(from + 1, cursor);
    return { from, to, raw, query: typed.startsWith('"') ? typed.slice(1).replace(/"$/, '') : typed };
  }
}

export function mentionValue(target: string) {
  return /\s/.test(target) ? `@"${target}"` : `@${target}`;
}

export function mentionChoices(query: string, skills: Skill[], threads: { id: string; title: string; archived?: boolean }[], shared: string[]): MentionChoice[] {
  const prefix = /^(skill|thread|shared):/i.exec(query);
  const needle = query.slice(prefix?.[0].length ?? 0).toLowerCase();
  const match = (text: string) => needle.split(/\s+/).every(word => text.toLowerCase().includes(word));
  const choices: MentionChoice[] = [];
  if (!prefix) {
    choices.push({ kind: 'local', label: 'Attach a file…', detail: 'From this device' });
    const categories = [['skill', 'Browse skills'], ['thread', 'Browse conversations'], ['shared', 'Browse shared files']] as const;
    for (const [kind, label] of categories) if (kind.startsWith(needle)) choices.push({ kind, label, detail: `@${kind}:`, value: `@${kind}:`, browse: true });
  }
  if (!prefix || prefix[1].toLowerCase() === 'skill') choices.push(...skills.filter(s => match(`${s.name} ${s.description}`)).slice(0, prefix ? 20 : 4).map(s => ({ kind: 'skill' as const, label: s.name, detail: s.description, value: mentionValue(`skill:${s.name}`) })));
  if (!prefix || prefix[1].toLowerCase() === 'thread') choices.push(...threads.filter(t => (prefix || !t.archived) && match(`${t.title} ${t.id}`)).slice(0, prefix ? 20 : 4).map(t => ({ kind: 'thread' as const, label: t.title || t.id, detail: t.id, value: mentionValue(`thread:${t.id}`) })));
  if (!prefix || prefix[1].toLowerCase() === 'shared') choices.push(...shared.filter(p => !p.includes('"') && match(p)).slice(0, prefix ? 20 : 4).map(p => ({ kind: 'shared' as const, label: p, detail: 'Shared on host', value: mentionValue(`shared:${p}`) })));
  return choices;
}

export function replaceMention(text: string, mention: Mention, value: string, browse = false) {
  const suffix = text.slice(mention.to);
  const inserted = value && !browse && !/^[\s,.;!?)\]}]/.test(suffix) ? `${value} ` : value;
  return { text: text.slice(0, mention.from) + inserted + suffix, cursor: mention.from + inserted.length };
}
