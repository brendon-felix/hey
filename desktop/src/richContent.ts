const rasterData = /^data:image\/(?:png|jpe?g|gif|webp|avif);base64,[A-Za-z0-9+/]+={0,2}$/i;

/** No active content, credentials, local paths, or implicit relative requests. */
export function imageSource(value: string): string {
  if (value.length > 12_000_000) return '';
  if (rasterData.test(value)) return value;
  try {
    const url = new URL(value);
    if (url.protocol === 'https:' && !url.username && !url.password) return url.href;
  } catch { /* Invalid or relative URL. */ }
  return '';
}

/** Support LaTeX bracket delimiters as well as remark-math's dollar syntax.
 * Fence and inline-code bodies are kept opaque. */
export function bracketMath(source: string): string {
  if (!source.includes('\\(') && !source.includes('\\[') && !source.includes('$$')) return source;
  const tokens = /(^|\n) {0,3}(?<fence>`{3,}|~{3,})[^\n]*|`+|(?<!\\)\\\((?<inline>[^\n]*?)(?<!\\)\\\)|(?<!\\)\\\[(?<display>[\s\S]{0,8000}?)(?<!\\)\\\]|(?:^|\n) {0,3}\$\$(?<dollars>[^\n$]+)\$\$[ \t]*(?=\n|$)/g;
  let out = '', cursor = 0;
  for (let match: RegExpExecArray | null; (match = tokens.exec(source));) {
    out += source.slice(cursor, match.index);
    cursor = tokens.lastIndex;
    const { fence, inline, display, dollars } = match.groups ?? {};
    const block = (display ?? dollars)?.trim();
    if (fence) {
      const marker = fence;
      const close = new RegExp(`\\n {0,3}${marker[0]}{${marker.length},}[ \\t]*(?=\\n|$)`, 'g');
      close.lastIndex = cursor;
      const closing = close.exec(source);
      cursor = closing ? close.lastIndex : source.length;
      out += source.slice(match.index, cursor);
      tokens.lastIndex = cursor;
    } else if (match[0].startsWith('`')) {
      const close = new RegExp(`(?<!\x60)${match[0]}(?!\x60)`, 'g');
      close.lastIndex = cursor;
      const closing = close.exec(source);
      if (closing) cursor = close.lastIndex;
      out += source.slice(match.index, cursor);
      tokens.lastIndex = cursor;
    } else if (inline?.trim()) {
      out += `$${inline.trim()}$`;
    } else if (block) {
      out += `\n\n$$\n${block}\n$$\n\n`;
    } else out += match[0];
  }
  return out + source.slice(cursor);
}

export function allowedDiagram(source: string) {
  return source.length <= 12_000 && !/^\s*---/.test(source)
    && !/%%\s*\{|\bclick\s|\bimg\s*:|url\s*\(/i.test(source);
}
