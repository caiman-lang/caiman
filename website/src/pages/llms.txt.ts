import type { APIRoute } from 'astro';
import { sitePages } from '../lib/pages.mjs';
import { BANNER, SITE_URL, VERSION, absolute, scrubPublicText } from '../lib/site.mjs';

// A short index for a reader that fetches one file: what the portal is, and every page with one line.
export const GET: APIRoute = () => {
  const { pages, index } = sitePages();
  const lines = [
    '# Caiman documentation portal',
    '',
    `> ${BANNER}.`,
    '',
    'Caiman is a strict, zero-tracing-GC systems and backend language that compiles through MIR to freestanding',
    'C11. This file lists every page of the static documentation portal; `/llms-full.txt` carries the text of the',
    'documents themselves. Nothing here is a promise: the surface can change before v0.1.0 and nothing is audited.',
    '',
    `Compiler commit of this build: ${index.sourceCommit}. Version: ${VERSION}.`,
    `Modules: ${index.modules.length}. Symbols: ${index.symbols.length}. Diagnostics: ${index.diagnostics.length}.`,
    '',
    '## Pages',
    '',
  ];
  for (const page of pages) {
    lines.push(`- [${page.title}](${absolute(page.path)}): ${page.description}`);
  }
  lines.push('', '## Files', '');
  lines.push(`- [llms-full.txt](${SITE_URL}/llms-full.txt): the documents in full.`);
  lines.push(`- [sitemap.xml](${SITE_URL}/sitemap.xml): every page URL.`);
  lines.push(`- [robots.txt](${SITE_URL}/robots.txt): crawler policy.`);
  lines.push('');
  return new Response(scrubPublicText(lines.join('\n'), { preserveIndent: true }), {
    headers: { 'content-type': 'text/plain; charset=utf-8' },
  });
};
