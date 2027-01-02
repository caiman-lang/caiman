import type { APIRoute } from 'astro';
import { sitePages } from '../lib/pages.mjs';
import { readRepoFile, repoExists } from '../lib/repo.mjs';
import { BANNER, VERSION, scrubPublicText } from '../lib/site.mjs';

// The documents themselves, in full, in one fetch. Generated at build time from the repository; the portal
// keeps no copy of them.
export const GET: APIRoute = () => {
  const { index } = sitePages();
  const out = [];
  out.push('# Caiman documentation, full text', '');
  out.push(`> ${BANNER}.`, '');
  out.push(`Version: ${VERSION}. Compiler commit of this build: ${index.sourceCommit}.`, '');
  out.push('Generated at build time from the repository. No performance claim in this file is a measurement', '');
  out.push('made by the portal; a number without its commit, host and interval is not a result.', '');

  const documents = [
    'README.md',
    'docs/QUICKSTART_30MIN.md',
    'docs/SETUP.md',
    'docs/BUILD_FROM_SOURCE_WORKBOOK.md',
    'docs/TOUR.md',
    'docs/CAIMAN_AUTHOR_SKILL.md',
  ];
  for (const rel of documents) {
    if (!repoExists(rel)) continue;
    out.push(`## ${rel}`, '', '```markdown', readRepoFile(rel).trimEnd(), '```', '');
  }

  out.push('## Recipes', '');
  for (const recipe of index.recipes) {
    out.push(`### ${recipe.id}: ${recipe.title}`, '');
    if (recipe.headers.Goal) out.push(`Goal: ${recipe.headers.Goal}`, '');
    out.push('```markdown', recipe.text.trimEnd(), '```', '');
  }

  if (index.runbooks.length > 0) {
    out.push('## Runbooks', '');
    for (const runbook of index.runbooks) {
      out.push(`### ${runbook.id}: ${runbook.title}`, '');
      if (runbook.headers.Goal) out.push(`Goal: ${runbook.headers.Goal}`, '');
      out.push('```markdown', runbook.text.trimEnd(), '```', '');
    }
  }

  if (index.articles.length > 0) {
    out.push('## Articles', '');
    for (const article of index.articles) {
      out.push(`### ${article.id}: ${article.title}`, '');
      if (article.headers.Goal) out.push(`Goal: ${article.headers.Goal}`, '');
      out.push('```markdown', article.text.trimEnd(), '```', '');
    }
  }

  out.push('## Standard library packages', '');
  for (const pkg of index.packages) {
    out.push(`- std/${pkg.name}: ${pkg.modules.length} module(s), ${pkg.symbolCount} symbol(s)`);
  }
  out.push('');

  out.push('## Diagnostic codes', '');
  for (const entry of index.diagnostics) {
    out.push(`- ${entry.code} (${entry.family}, ${entry.severity || entry.kind}): ${entry.title}`);
  }
  out.push('');

  return new Response(scrubPublicText(out.join('\n'), { preserveIndent: true }), {
    headers: { 'content-type': 'text/plain; charset=utf-8' },
  });
};
