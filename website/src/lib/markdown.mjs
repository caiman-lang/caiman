// Render repository Markdown into portal HTML.
//
// Three things the portal needs that a plain Markdown renderer does not do:
//   1. a fenced block that directly follows a marker line (`Source:`, `Program:`, ...) is Caiman source:
//      it is highlighted with the editor grammar and gets an "Open in Playground" link;
//   2. a relative link is rewritten to a portal page when the portal has one, and to the public
//      repository otherwise, so the built site never holds a dead relative link;
//   3. heading levels are closed up (a jump from <h1> to <h3> becomes <h1> to <h2>) and every heading
//      gets a deterministic id, so the page keeps one <h1> and a readable outline.
import path from 'node:path';
import { Marked } from 'marked';
import { highlight } from './highlight.mjs';
import { parseBlocks } from './repo.mjs';
import { portalPathForRepoPath } from './routes.mjs';
import { REPO_BLOB, REPO_RAW, escapeHtml, isPrivateRepoPath, playgroundHref, scrubPublicText, slugify } from './site.mjs';

const MARKER_LABEL = {
  Source: 'Program source',
  'Wrong source': 'Wrong attempt source',
  Output: 'Recorded output',
  Message: 'Compiler message',
  'Fix diff': 'Fix diff',
  Program: 'Program',
};
const PROGRAM_KINDS = new Set(['Source', 'Wrong source', 'Program']);

function stripTags(html) {
  return String(html).replace(/<[^>]*>/g, '');
}

function splitFragment(href) {
  const at = href.indexOf('#');
  if (at < 0) return [href, ''];
  return [href.slice(0, at), href.slice(at + 1)];
}

/** Rewrite one relative link of a document that lives at `fromRel` in the repository, or null if private-only. */
export function rewriteHref(href, fromRel) {
  if (!href) return href;
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(href) || href.startsWith('//')) return href;
  if (href.startsWith('#')) return href;
  const [pathPart, fragment] = splitFragment(href);
  if (!pathPart) return href;
  const resolved = path.posix.normalize(path.posix.join(path.posix.dirname(fromRel), pathPart));
  if (resolved.startsWith('..')) return href;
  const portal = portalPathForRepoPath(resolved);
  if (!portal && isPrivateRepoPath(resolved)) return null;
  const target = portal || REPO_BLOB + resolved;
  return fragment ? `${target}#${fragment}` : target;
}

function rewriteAsset(href, fromRel) {
  if (!href || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(href) || href.startsWith('//')) return href;
  const resolved = path.posix.normalize(path.posix.join(path.posix.dirname(fromRel), href));
  return REPO_RAW + resolved;
}

/** Render one prose block (no fenced code: the caller already split those out). */
export function renderProse(text, { fromRel, ids }) {
  const cleaned = scrubPublicText(text, { preserveIndent: true });
  const state = { lastLevel: 1, seen: new Map() };
  const marked = new Marked({ gfm: true, breaks: false });
  marked.use({
    renderer: {
      heading({ tokens, depth }) {
        const inner = this.parser.parseInline(tokens);
        const base = slugify(stripTags(inner));
        const count = state.seen.get(base) || 0;
        state.seen.set(base, count + 1);
        const id = count ? `${base}-${count + 1}` : base;
        if (ids) ids.add(id);
        const level = Math.max(2, Math.min(depth, state.lastLevel + 1));
        state.lastLevel = level;
        return `<h${level} id="${escapeHtml(id)}">${inner}</h${level}>\n`;
      },
      link({ href, title, tokens }) {
        const inner = this.parser.parseInline(tokens);
        const url = rewriteHref(href, fromRel);
        if (!url) return inner;
        const titleAttr = title ? ` title="${escapeHtml(title)}"` : '';
        return `<a href="${escapeHtml(url)}"${titleAttr}>${inner}</a>`;
      },
      image({ href, title, text }) {
        const url = rewriteAsset(href, fromRel);
        const titleAttr = title ? ` title="${escapeHtml(title)}"` : '';
        return `<img src="${escapeHtml(url)}" alt="${escapeHtml(text || '')}"${titleAttr}>`;
      },
      code({ text: code }) {
        return `<code>${escapeHtml(scrubPublicText(code, { preserveIndent: true }))}</code>`;
      },
    },
  });
  return marked.parse(cleaned);
}

function renderMarker(block, ctx) {
  const label = MARKER_LABEL[block.kind] || block.kind;
  const isPlaceholder = block.path === 'wrong' || block.path === 'right' || block.path === '' || isPrivateRepoPath(block.path);
  const target = isPlaceholder
    ? `<code>${escapeHtml(block.path || block.kind)}</code>`
    : `<a href="${escapeHtml(REPO_BLOB + block.path)}"><code>${escapeHtml(block.path)}</code></a>`;
  const rest = block.rest ? renderProse(block.rest, ctx) : '';
  return `<p class="marker"><span class="marker-kind">${escapeHtml(label)}</span> ${target}</p>${rest}`;
}

async function renderFence(block) {
  const kind = block.marker ? block.marker.kind : null;
  if (kind && PROGRAM_KINDS.has(kind)) {
    const html = await highlight(block.text, 'caiman');
    const href = playgroundHref(block.text);
    const label = MARKER_LABEL[kind] || kind;
    return (
      `<div class="code-block">` +
      `<div class="code-head"><span class="code-kind">${escapeHtml(label)}</span>` +
      `<a class="play-link" href="${escapeHtml(href)}">Open in Playground</a></div>` +
      `${html}</div>`
    );
  }
  const lang = block.info || (kind === 'Fix diff' ? 'diff' : 'text');
  const html = await highlight(block.text, lang);
  return `<div class="code-block">${html}</div>`;
}

/** Render parsed blocks into HTML. `ids` collects every heading id of the page. */
export async function renderBlocks(blocks, { fromRel, ids }) {
  const ctx = { fromRel, ids };
  const out = [];
  for (const block of blocks) {
    if (block.type === 'prose') {
      const html = renderProse(block.text, ctx);
      if (html.trim()) out.push(html.trim());
    } else if (block.type === 'marker') {
      out.push(renderMarker(block, ctx));
    } else if (block.type === 'fence') {
      out.push(await renderFence(block));
    }
  }
  return out.join('\n');
}

/** Render a parsed document (`parseDoc`) and return `{ html, ids }`. */
export async function renderDoc(doc) {
  const ids = new Set();
  const blocks = doc.blocks || parseBlocks(doc.body || '');
  const html = await renderBlocks(blocks, { fromRel: doc.rel, ids });
  return { html, ids };
}
