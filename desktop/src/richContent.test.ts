import { strict as assert } from 'node:assert';
import { test } from 'node:test';
import { allowedDiagram, bracketMath, imageSource } from './richContent';
import { historyRows, resultImages, toolResult } from './protocol';
import { highlight } from './highlight';

test('bracket math preserves code and escaped literal delimiters', () => {
  const code = ['`` ` \\(literal\\) ``', '```tex', String.raw`\[verbatim\]`, '```'].join('\n');
  assert.equal(bracketMath(code), code);
  assert.equal(bracketMath(String.raw`Area \(r^2\), escape \\(literal\\).`), String.raw`Area $r^2$, escape \\(literal\\).`);
  assert.match(bracketMath(String.raw`\[\frac{x}{y}\]`), /\$\$\n\\frac\{x\}\{y\}\n\$\$/);
});

test('image sources accept embedded rasters and opt-in HTTPS only', () => {
  assert.equal(imageSource('https://example.test/a.png'), 'https://example.test/a.png');
  assert.equal(imageSource('data:image/png;base64,AAAA'), 'data:image/png;base64,AAAA');
  for (const blocked of ['/private.png', 'file:///tmp/file.png', 'http://example.test/a.png', 'https://user@example.test/a.png', 'data:image/svg+xml;base64,AAAA', 'javascript:alert(1)']) {
    assert.equal(imageSource(blocked), '', blocked);
  }
});

test('saved conversations and tool results decode Rig image blocks without printing raw base64', () => {
  const image = { type: 'image', data: { type: 'base64', value: 'AAAA' }, media_type: 'jpeg' };
  const url = 'data:image/jpeg;base64,AAAA';
  const rows = historyRows([{ role: 'user', content: [image] }, { role: 'assistant', content: [image] }]);
  assert.deepEqual(rows[0].images, [url]);
  assert.deepEqual(rows[1].parts, [{ kind: 'image', src: url, alt: 'Response image' }]);
  assert.deepEqual(resultImages({ content: [image] }), [url]);
  assert.equal(toolResult({ content: [image, { type: 'text', text: 'Image ready' }] }), 'Image ready');
});

test('unsafe diagram controls leave source and syntax highlighting escapes HTML', () => {
  assert.ok(allowedDiagram('flowchart TD\n  A --> B'));
  for (const directive of ['%%{init: {}}%%', '---\nconfig: {}', 'flowchart TD;click A "/"', 'A@{img: "https://example.test/"}', 'style A fill:url(x)']) assert.ok(!allowedDiagram(directive));
  const html = highlight('const x = "<img src=x>";', 'js');
  assert.match(html, /hljs-keyword/);
  assert.ok(!html.includes('<img'));
  assert.equal(highlight('raw source', 'unknown'), '');
});
