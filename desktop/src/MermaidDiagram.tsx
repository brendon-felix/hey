import { type ReactNode, useEffect, useRef, useState } from 'react';
import { allowedDiagram } from './richContent';

let nextId = 0;
let tail: Promise<unknown> = Promise.resolve();
const cached = new Map<string, string>();

function render(source: string, dark: boolean, cancelled: () => boolean) {
  const key = `${dark}:${source}`;
  const task = tail.then(async () => {
    if (cancelled()) return undefined;
    if (cached.has(key)) return cached.get(key);
    const [{ default: mermaid }, { default: purify }] = await Promise.all([import('mermaid'), import('dompurify')]);
    if (cancelled()) return undefined;
    mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', htmlLabels: false,
      suppressErrorRendering: true, maxTextSize: 12_000, maxEdges: 200, theme: dark ? 'dark' : 'neutral' });
    const { svg } = await mermaid.render(`hey-diagram-${++nextId}`, source);
    const safe = purify.sanitize(svg, {
      USE_PROFILES: { svg: true, svgFilters: true },
      FORBID_TAGS: ['a', 'image', 'foreignObject', 'animate', 'animateMotion', 'animateTransform', 'set'],
      FORBID_ATTR: ['href', 'xlink:href'],
    });
    if (!safe.startsWith('<svg')) throw new Error('No safe diagram generated');
    // An SVG in an <img> is inert: no scripts, links, or external subresources.
    const url = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(safe)}`;
    if (cached.size >= 24) cached.delete(cached.keys().next().value!);
    cached.set(key, url);
    return url;
  });
  tail = task.catch(() => {});
  return task;
}

function darkTheme() {
  const chosen = document.documentElement.dataset.theme;
  return chosen === 'dark' || chosen !== 'light' && matchMedia('(prefers-color-scheme: dark)').matches;
}

export function MermaidDiagram({ source, complete, fallback }: { source: string; complete: boolean; fallback: ReactNode }) {
  const root = useRef<HTMLDivElement>(null);
  const [near, setNear] = useState(false);
  const [dark, setDark] = useState(darkTheme);
  const [image, setImage] = useState<{ source: string; dark: boolean; url: string }>();
  const [failed, setFailed] = useState('');
  useEffect(() => {
    const node = root.current;
    if (!node || near) return;
    const observer = new IntersectionObserver(entries => { if (entries.some(item => item.isIntersecting)) setNear(true); }, { rootMargin: '300px' });
    observer.observe(node);
    return () => observer.disconnect();
  }, [near]);
  useEffect(() => {
    if (!near) return;
    const query = matchMedia('(prefers-color-scheme: dark)');
    const changed = () => setDark(darkTheme());
    const observer = new MutationObserver(changed);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
    query.addEventListener('change', changed);
    changed();
    return () => { query.removeEventListener('change', changed); observer.disconnect(); };
  }, [near]);
  useEffect(() => {
    if (!near || !complete || !allowedDiagram(source)) return;
    let dead = false;
    void render(source, dark, () => dead).then(url => {
      if (!dead && url) setImage({ source, dark, url });
    }).catch(() => { if (!dead) setFailed(source); });
    return () => { dead = true; };
  }, [complete, dark, near, source]);
  const ready = image?.source === source && image.dark === dark;
  return <div ref={root} className="diagram-frame">
    {ready && <img src={image.url} alt="Mermaid diagram" />}
    {ready ? <details><summary>Diagram source</summary>{fallback}</details> : fallback}
    {complete && (!allowedDiagram(source) || failed === source && !ready) && <small className="muted">Couldn’t render this diagram. Source is shown above.</small>}
  </div>;
}
