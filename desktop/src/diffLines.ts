export type DiffLayout = 'unified' | 'split';
export type DiffLine = { mark: '+' | '-' | ''; text: string };
export type DiffRow = { left?: DiffLine; right?: DiffLine; note?: string };

/** Splits the text of `changesOf` into its edits, which blank lines separate. */
export function diffHunks(text: string): DiffLine[][] {
  const hunks: DiffLine[][] = [[]];
  for (const line of text.split('\n')) {
    if (!line) { hunks.push([]); continue; }
    const mark = line.startsWith('+ ') ? '+' : line.startsWith('- ') ? '-' : '';
    hunks.at(-1)!.push({ mark, text: mark ? line.slice(2) : line });
  }
  return hunks.filter(hunk => hunk.length);
}

/** Pairs an edit's removed lines with its added ones; other lines span both columns. */
export function splitRows(hunk: DiffLine[]): DiffRow[] {
  const removed = hunk.filter(line => line.mark === '-'), added = hunk.filter(line => line.mark === '+');
  const rows: DiffRow[] = Array.from({ length: Math.max(removed.length, added.length) }, (_, i) => ({ left: removed[i], right: added[i] }));
  return rows.concat(hunk.filter(line => !line.mark).map(line => ({ note: line.text })));
}

/** Cuts highlighted HTML into lines, closing and reopening the spans that cross them. */
export function htmlLines(html: string): string[] {
  const open: string[] = [];
  return html.split('\n').map(line => {
    const start = open.join('');
    for (const [tag] of line.matchAll(/<span[^>]*>|<\/span>/g)) {
      if (tag === '</span>') open.pop(); else open.push(tag);
    }
    return start + line + '</span>'.repeat(open.length);
  });
}
