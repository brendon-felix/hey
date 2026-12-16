import { build } from 'esbuild';
import { copyFile, mkdir } from 'node:fs/promises';
import { resolve } from 'node:path';

const output = resolve(process.argv[2] ?? '../app/build/generated/rich-assets/rich');
await mkdir(output, { recursive: true });
await build({
    entryPoints: ['renderer.js'], bundle: true, minify: true, target: 'chrome100',
    outfile: `${output}/renderer.js`, legalComments: 'linked',
    loader: { '.woff': 'file', '.woff2': 'file', '.ttf': 'file' },
    assetNames: 'fonts/[name]',
});
await copyFile('index.html', `${output}/index.html`);
for (const name of ['mermaid', 'katex', 'dompurify', 'markdown-it', 'markdown-it-texmath']) {
    const candidates = ['LICENSE', 'LICENSE.txt', 'license', 'license.txt', 'LICENSE.md'];
    let copied = false;
    for (const candidate of candidates) {
        try {
            await copyFile(`node_modules/${name}/${candidate}`, `${output}/${name}-LICENSE.txt`);
            copied = true;
            break;
        } catch (error) {
            if (error.code !== 'ENOENT') throw error;
        }
    }
    if (!copied) throw Error(`Missing license for ${name}`);
}
