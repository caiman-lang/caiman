// Fixed constants of the portal. Nothing here is measured at build time: the only build-dependent
// value is the compiler commit, which comes from the compiler index (see lib/index-data.mjs).

export const SITE_URL = (process.env.PUBLIC_SITE_URL || 'https://caiman-lang.org').replace(/\/+$/, '');
export const VERSION = '0.1.0-alpha.1';
export const BANNER = 'Pre-alpha v0.1.0-alpha.1 \u2014 not yet externally security-audited';
export const SITE_NAME = 'Caiman';
export const REPO_BLOB = 'https://github.com/caiman-lang/caiman/blob/main/';
export const REPO_RAW = 'https://raw.githubusercontent.com/caiman-lang/caiman/main/';
export const REPO_TREE = 'https://github.com/caiman-lang/caiman/tree/main/';

export function absolute(pathname) {
  return SITE_URL + (pathname.startsWith('/') ? pathname : `/${pathname}`);
}

export function escapeHtml(text) {
  return String(text)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

/** A same-origin link that opens `/play` with `source` preloaded (no server round trip, no cookie). */
export function playgroundHref(source) {
  const encoded = Buffer.from(source, 'utf8')
    .toString('base64')
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');
  return `/play?src=${encoded}`;
}

/** A deterministic heading id: lowercase words joined by single hyphens. */
export function slugify(text) {
  return String(text)
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 80) || 'section';
}

/** One-line meta description: collapse whitespace and cut at a word boundary. */
export function clamp(text, max) {
  const flat = String(text).replace(/\s+/g, ' ').trim();
  if (flat.length <= max) return flat;
  const cut = flat.slice(0, max - 1);
  const space = cut.lastIndexOf(' ');
  return `${(space > 40 ? cut.slice(0, space) : cut).replace(/[.,;:]+$/, '')}...`;
}

const PRIVATE_REPO_FILES = new Set([
  'AGENTS.md',
  'CLAUDE.md',
  'START_HERE.md',
  'BACKLOG.md',
  'BOARD.md',
  'DECISIONS.md',
  'DECISIONS_INDEX.md',
]);

const PRIVATE_REPO_DIRS = [
  'lanes/',
  'relay-protocol/',
  'docs/plans/',
  'docs/reviews/',
  'docs/archive/',
];

/** True when `repoRelPath` belongs to private governance/tracking paths excluded from the public repository. */
export function isPrivateRepoPath(repoRelPath) {
  const clean = String(repoRelPath || '').replace(/^\.\//, '').replace(/^\/+/, '');
  if (!clean) return false;
  if (PRIVATE_REPO_FILES.has(clean)) return true;
  return PRIVATE_REPO_DIRS.some((prefix) => clean.startsWith(prefix));
}

/**
 * Strip internal backlog/lane/governance citations from compiler-index or doc prose before rendering into
 * public portal pages or llms*.txt files.
 */
export function scrubPublicText(text, { preserveIndent = false } = {}) {
  if (text === null || text === undefined) return '';
  let out = String(text)
    .replace(/\bB-\d{2,4}(?:\.\d+)?\b/g, '')
    .replace(/\btw\d{1,3}\b/g, '')
    .replace(/\b[Ll]anes?\s+\d{1,4}(?:\s*(?:,|and|or|\.\.|-|\u2013)\s*\d{1,4})*/g, '')
    .replace(/\bDECISIONS(?:\.md)?(?:\s+\d+(?:\.\d+)*)?/g, '')
    .replace(/\b(?:AGENTS|CLAUDE|START_HERE|BACKLOG|BOARD|DECISIONS_INDEX)\.md\b/g, '')
    .replace(/\bBANKING_FRAMEWORK(?:\.md)?(?:\s+\d+(?:\.\d+)*)?/g, '');
  out = out
    .replace(/;\s*;+/g, '; ')
    .replace(/,\s*,+/g, ', ')
    .replace(/\(\s*(?:see|per|from|in|cf\.?)?\s*[,;:.\u2013-]*\s*\)/gi, '')
    .replace(/\(\s*[,;:.\u2013-]+\s*/g, '(')
    .replace(/\s*[,;:.\u2013-]+\s*\)/g, ')')
    .replace(/\(\s*\)/g, '');
  if (!preserveIndent) {
    out = out
      .split('\n')
      .map((line) => line.replace(/[ \t]{2,}/g, ' ').replace(/\s+([,.;:)])/g, '$1').trim())
      .join('\n');
  }
  return out;
}

/** Format a structured `symbol.core` object from `caiman index --json` into a human-readable summary line. */
export function formatCoreMeta(core) {
  if (!core) return '';
  if (typeof core === 'string') return scrubPublicText(core);
  if (typeof core !== 'object') return '';
  const parts = [];
  if (core.cost) parts.push(`cost=${core.cost}`);
  if (core.alloc) parts.push(`alloc=${core.alloc}`);
  if (core.syscalls) parts.push(`syscalls=${core.syscalls}`);
  if (core.hot) parts.push('hot');
  if (core.tune) {
    const tune = scrubPublicText(core.tune);
    if (tune) parts.push(`tune=${tune}`);
  }
  return parts.join(' \u00b7 ');
}
