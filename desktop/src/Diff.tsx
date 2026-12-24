import { createContext, useContext, useEffect, useMemo, useState } from 'react';
import { diffHunks, htmlLines, splitRows, type DiffLayout, type DiffLine } from './diffLines';
import './Diff.css';

export const DiffLayoutContext = createContext<DiffLayout>('unified');

/** A call's changes: code in its own colors, over a tint for added and removed lines. */
export function Diff({ text, language = '' }: { text: string; language?: string }) {
  const layout = useContext(DiffLayoutContext);
  const hunks = useMemo(() => diffHunks(text), [text]);
  const [tokens, setTokens] = useState<{ hunks: DiffLine[][]; language: string; html: Map<DiffLine, string> }>();
  useEffect(() => {
    if (!language) return;
    let dead = false;
    void import('./highlight').then(({ highlight }) => {
      if (dead) return;
      const html = new Map<DiffLine, string>();
      for (const hunk of hunks) for (const mark of ['-', '+']) {
        const lines = hunk.filter(line => line.mark === mark);
        const painted = highlight(lines.map(line => line.text).join('\n'), language);
        if (painted) htmlLines(painted).forEach((line, i) => { if (lines[i]) html.set(lines[i], line); });
      }
      setTokens({ hunks, language, html });
    }).catch(() => {});
    return () => { dead = true; };
  }, [hunks, language]);
  const html = tokens?.hunks === hunks && tokens.language === language ? tokens.html : undefined;
  const line = (item: DiffLine | undefined, key?: number) => {
    if (!item) return <div className="diff-line diff-empty" key={key} />;
    const painted = html?.get(item);
    return <div className={`diff-line${item.mark === '+' ? ' diff-added' : item.mark === '-' ? ' diff-removed' : ''}`} key={key}>
      <span className="diff-sign">{item.mark}</span>
      {painted ? <code dangerouslySetInnerHTML={{ __html: painted }} /> : <code>{item.text}</code>}
    </div>;
  };
  // A new file has nothing to set beside it.
  const has = (mark: string) => hunks.some(hunk => hunk.some(item => item.mark === mark));
  const split = layout === 'split' && has('-') && has('+');
  return <div className={`code-block diff${split ? ' diff-split' : ''}`}>{hunks.map((hunk, i) => <div className="diff-hunk" key={i}>
    {split ? splitRows(hunk).map((row, n) => row.note == null
      ? <div className="diff-pair" key={n}>{line(row.left)}{line(row.right)}</div>
      : line({ mark: '', text: row.note }, n)) : hunk.map(line)}
  </div>)}</div>;
}
