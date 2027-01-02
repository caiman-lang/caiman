// Build-time syntax highlighting.
//
// The TextMate grammar that the editor extensions use is loaded by path at build time, so the portal,
// the editor extensions and any other consumer render identical token scopes and the grammar exists once.
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { createHighlighter } from 'shiki';
import { repoRoot } from './root.mjs';
import { escapeHtml } from './site.mjs';

export const grammarPath = path.join(repoRoot, 'editors', 'vscode', 'syntaxes', 'caiman.tmLanguage.json');

const OTHER_LANGS = ['bash', 'c', 'diff', 'json', 'toml'];
const ALIASES = {
  '': 'text',
  text: 'text',
  txt: 'text',
  plain: 'text',
  plaintext: 'text',
  sh: 'bash',
  shell: 'bash',
  console: 'bash',
  cm: 'caiman',
  caiman: 'caiman',
};

let pending = null;

async function highlighter() {
  if (!pending) {
    const grammar = JSON.parse(readFileSync(grammarPath, 'utf8'));
    pending = createHighlighter({
      langs: [{ ...grammar, name: 'caiman', aliases: ['cm'] }, ...OTHER_LANGS],
      themes: ['github-light', 'github-dark'],
    });
  }
  return pending;
}

/** Highlight `code` as `lang`; an unknown language is rendered as plain text, never as an error. */
export async function highlight(code, lang) {
  const token = String(lang || '').trim().split(/\s+/)[0].toLowerCase();
  const wanted = ALIASES[token] || token;
  if (wanted === 'text') return `<pre class="shiki plain"><code>${escapeHtml(code)}</code></pre>`;
  const hl = await highlighter();
  const loaded = hl.getLoadedLanguages();
  const use = loaded.includes(wanted) ? wanted : null;
  if (!use) return `<pre class="shiki plain"><code>${escapeHtml(code)}</code></pre>`;
  return hl.codeToHtml(code, {
    lang: use,
    themes: { light: 'github-light', dark: 'github-dark' },
    defaultColor: 'light',
  });
}
