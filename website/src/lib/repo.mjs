// Read-only access to the repository content the portal renders.
//
// The portal keeps no copy of the documentation: every page is built from the files in the checkout
// (`README.md`, `docs/**`, `examples/recipes/**`) and from the compiler's own index. Nothing here writes.
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import path from 'node:path';
import { articleSlug } from './routes.mjs';
import { repoRoot, websiteRoot } from './root.mjs';

export { repoRoot, websiteRoot };

const HEADER_KEYS = new Set([
  'Status', 'Area', 'Covers', 'Date', 'Tags', 'Goal', 'Guide', 'Mode', 'Args', 'Run', 'Wrong',
]);

const MARKER_RE = /^(Source|Wrong source|Output|Message|Fix diff|Program):[ \t]*`([^`]*)`(.*)$/;

export function repoFile(rel) {
  return path.join(repoRoot, rel);
}

export function repoExists(rel) {
  return existsSync(repoFile(rel));
}

export function readRepoFile(rel) {
  return readFileSync(repoFile(rel), 'utf8');
}

export function listRepoDir(rel) {
  const dir = repoFile(rel);
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((name) => statSync(path.join(dir, name)).isFile())
    .sort();
}

/**
 * Split a document into its title, its `Key: value` header block and its body.
 * The header keys are the fixed set the repository uses; an unknown `Word: ...` line is prose.
 */
export function parseDoc(rel) {
  if (!repoExists(rel)) return null;
  const text = readRepoFile(rel);
  const lines = text.split('\n');
  let title = '';
  let i = 0;
  while (i < lines.length && lines[i].trim() === '') i += 1;
  if (i < lines.length && lines[i].startsWith('# ')) {
    title = lines[i].slice(2).trim();
    i += 1;
  }
  const headers = {};
  while (i < lines.length) {
    let j = i;
    while (j < lines.length && lines[j].trim() === '') j += 1;
    if (j >= lines.length) {
      i = j;
      break;
    }
    const match = /^([A-Z][A-Za-z ]*):[ \t]*(.*)$/.exec(lines[j]);
    if (!match || !HEADER_KEYS.has(match[1])) break;
    headers[match[1]] = match[2].trim();
    i = j + 1;
  }
  const body = lines.slice(i).join('\n').replace(/^\n+/, '');
  return { rel, title, headers, body, text };
}

/**
 * Split a document body into prose, marker lines and fenced blocks. A fence that directly follows a
 * marker line belongs to that marker, which is how a recipe quotes its program, output and message.
 */
export function parseBlocks(body) {
  const lines = body.split('\n');
  const blocks = [];
  let prose = [];
  const flush = () => {
    const text = prose.join('\n').trim();
    if (text) blocks.push({ type: 'prose', text });
    prose = [];
  };
  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    if (line.startsWith('```')) {
      const info = line.slice(3).trim();
      const buf = [];
      let j = i + 1;
      let closed = false;
      while (j < lines.length) {
        if (lines[j].trim() === '```') {
          closed = true;
          break;
        }
        buf.push(lines[j]);
        j += 1;
      }
      if (!closed) {
        prose.push(line);
        continue;
      }
      flush();
      const previous = blocks[blocks.length - 1];
      blocks.push({
        type: 'fence',
        text: buf.join('\n'),
        info,
        marker: previous && previous.type === 'marker' ? previous : null,
      });
      i = j;
      continue;
    }
    const match = MARKER_RE.exec(line.trim());
    if (match) {
      flush();
      blocks.push({ type: 'marker', kind: match[1], path: match[2], rest: match[3].trim() });
      continue;
    }
    prose.push(line);
  }
  flush();
  return blocks;
}

function loadCollection(dir, pattern, toId) {
  return listRepoDir(dir)
    .filter((name) => pattern.test(name))
    .sort()
    .map((name) => {
      const rel = `${dir}/${name}`;
      const doc = parseDoc(rel);
      return {
        id: toId(name),
        rel,
        title: doc.title,
        headers: doc.headers,
        body: doc.body,
        text: doc.text,
        blocks: parseBlocks(doc.body),
      };
    });
}

const RECIPE_RE = /^\d{3}-[a-z0-9-]+\.md$/;
const RUNBOOK_RE = /^\d{3}-[a-z0-9-]+\.md$/;
const ARTICLE_RE = /^ARTICLE_[A-Za-z0-9_-]+\.md$/;

/** `docs/recipes/NNN-slug.md`, sorted by id. `README.md` and the generated `INDEX.md` are not recipes. */
export function loadRecipes() {
  return loadCollection('docs/recipes', RECIPE_RE, (name) => name.replace(/\.md$/, ''));
}

/** `docs/runbooks/NNN-slug.md`; empty when the directory does not exist yet. */
export function loadRunbooks() {
  return loadCollection('docs/runbooks', RUNBOOK_RE, (name) => name.replace(/\.md$/, ''));
}

/** `docs/research/ARTICLE_*.md`; empty when there is none yet. */
export function loadArticles() {
  return loadCollection('docs/research', ARTICLE_RE, (name) => articleSlug(name));
}

/** The playground presets, when the playground package has been written. */
export function loadPresets() {
  const rel = 'website/playground-wasm/src/presets.json';
  if (!repoExists(rel)) return { present: false, presets: [] };
  try {
    const data = JSON.parse(readRepoFile(rel));
    const presets = Array.isArray(data.presets) ? data.presets : [];
    return { present: true, presets };
  } catch (err) {
    return { present: true, presets: [], error: String(err.message || err) };
  }
}

/** The first `error[CODE]:` of a stored compiler message, or null when the message is not a front-end error. */
export function firstErrorCode(text) {
  const match = /error\[([A-Z][0-9]{4})\]:/.exec(text || '');
  return match ? match[1] : null;
}

/**
 * The body of one `## <heading>` section of a document, from that heading up to the next heading of the
 * same or a higher level. Returns null when the document has no such section.
 */
export function extractSection(body, heading) {
  const wanted = heading.trim().toLowerCase();
  const lines = (body || '').split('\n');
  const out = [];
  let inside = false;
  let level = 0;
  for (const line of lines) {
    const match = /^(#{1,6}) (.*)$/.exec(line);
    if (match) {
      const depth = match[1].length;
      if (inside) {
        if (depth <= level) break;
      } else if (depth === 2 && match[2].trim().toLowerCase() === wanted) {
        inside = true;
        level = depth;
      } else {
        continue;
      }
    } else if (!inside) {
      continue;
    }
    out.push(line);
  }
  return inside ? out.join('\n') : null;
}
