import MarkdownIt from 'markdown-it';
import texmath from 'markdown-it-texmath';
import katex from 'katex';
import mermaid from 'mermaid';
import DOMPurify from 'dompurify';
import 'katex/dist/katex.min.css';
import './reply.css';

const reply = document.querySelector('#reply');
const md = new MarkdownIt({ html: false, breaks: false }).use(texmath, {
    engine: katex, delimiters: ['dollars', 'brackets', 'gitlab'],
    katexOptions: { trust: false, maxExpand: 200, maxSize: 20 },
});
// No remote media or interactive links in the isolated renderer.
md.renderer.rules.image = (tokens, index) => md.utils.escapeHtml(tokens[index].content);
md.renderer.rules.link_open = () => '<span class="link">';
md.renderer.rules.link_close = () => '</span>';
const defaultFence = md.renderer.rules.fence;
let generation = 0;
let tail = Promise.resolve();
window.renderReply = (source, dark, foreground, background) => {
    const current = ++generation;
    delete document.documentElement.dataset.rendered;
    tail = tail.catch(() => {}).then(async () => {
        if (current !== generation) return;
        document.documentElement.style.colorScheme = dark ? 'dark' : 'light';
        document.documentElement.style.color = foreground;
        document.documentElement.style.setProperty('--panel', background);
        const diagrams = [];
        md.renderer.rules.fence = (tokens, index, options, env, self) => {
            const token = tokens[index];
            if (token.info.trim().toLowerCase() !== 'mermaid') return defaultFence(tokens, index, options, env, self);
            diagrams.push(token.content);
            return `<figure data-diagram="${diagrams.length - 1}"><pre>${md.utils.escapeHtml(token.content)}</pre></figure>`;
        };
        const parsed = md.render(source);
        reply.innerHTML = DOMPurify.sanitize(parsed, {
            USE_PROFILES: { html: true, mathMl: true, svg: true }, ADD_TAGS: ['eq', 'eqn'],
        });
        mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme: dark ? 'dark' : 'neutral',
            suppressErrorRendering: true, maxTextSize: 12000, maxEdges: 200, htmlLabels: false });
        for (const [index, node] of [...reply.querySelectorAll('figure[data-diagram]')].slice(0, 8).entries()) {
            const diagram = diagrams[index];
            // Do not allow diagram-local config, clicks, or image nodes to override the renderer policy.
            if (current !== generation) return;
            if (diagram.length > 12000 || /^\s*---/.test(diagram) || /%%\s*\{|^\s*click\s|\bimg\s*:/im.test(diagram)) continue;
            try {
                const { svg } = await mermaid.render(`hey-${current}-${index}`, diagram);
                if (current !== generation) return;
                const safe = DOMPurify.sanitize(svg, {
                    USE_PROFILES: { svg: true, svgFilters: true },
                    FORBID_TAGS: ['a', 'image', 'foreignObject', 'animate', 'animateMotion', 'animateTransform', 'set'],
                });
                if (safe) node.innerHTML = safe;
            } catch { /* Leave the selectable source in place if rendering fails. */ }
        }
        await document.fonts.ready;
        if (current === generation) document.documentElement.dataset.rendered = 'true';
    });
    return tail;
};
window.replyHeight = () => Math.ceil(reply.getBoundingClientRect().height);
