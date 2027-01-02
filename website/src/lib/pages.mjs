// The page registry: every URL the portal builds, with the title and description the layout needs.
// The routes, the sitemap and /llms.txt all read this list, so a page cannot exist without being
// listed (and the SEO audit fails the build if the two ever disagree).
import { loadIndex } from './index-data.mjs';
import { repoExists } from './repo.mjs';
import { articlePath, errorPath, recipePath, runbookPath, stdPath } from './routes.mjs';
import { clamp, scrubPublicText } from './site.mjs';

let cached = null;

function fitTitle(text, suffix, max = 70) {
  const full = `${text}${suffix}`;
  if (full.length <= max) return full;
  const room = Math.max(12, max - suffix.length - 3);
  return `${text.slice(0, room).trimEnd()}...${suffix}`;
}

export function sitePages() {
  if (cached) return cached;
  const index = loadIndex();
  const hasQuickstart = repoExists('docs/QUICKSTART_30MIN.md');
  const hasInstallers = repoExists('tools/packaging/install/install.sh');
  const hasWorkbook = repoExists('docs/BUILD_FROM_SOURCE_WORKBOOK.md');
  const pages = [];
  const add = (path, title, description, kind, extra = {}) => {
    const cleanTitle = scrubPublicText(title);
    const bar = cleanTitle.lastIndexOf(' | ');
    const fitted = bar > 0
      ? fitTitle(cleanTitle.slice(0, bar), cleanTitle.slice(bar))
      : fitTitle(cleanTitle, '');
    pages.push({ path, title: fitted, description: clamp(scrubPublicText(description), 160), kind, ...extra });
  };

  add(
    '/',
    'Caiman: a strict systems language (pre-alpha)',
    'Caiman is a strict, zero-tracing-GC systems and backend language that compiles through MIR to freestanding C11. Pre-alpha and not audited.',
    'home',
  );
  add(
    '/quickstart/',
    'Quickstart | Caiman (pre-alpha)',
    hasQuickstart
      ? 'Install or build Caiman, create a package, handle typed errors, run tests and inspect allocations in 30 minutes.'
      : 'Build the compiler from a checkout and run a first program. The 30-minute guide is not written yet, so this page shows what exists today.',
    'page',
  );
  add(
    '/tour/',
    'Language tour | Caiman (pre-alpha)',
    'Ten short programs with their recorded output: enums and match, integer widths, Result and ?, effects, riverflows, bytes, ownership, arenas, disk, seeded scheduling.',
    'page',
  );
  add(
    '/play/',
    'Playground | Caiman (pre-alpha)',
    'Run Caiman in the browser: front-end check, deterministic simulation, C11 preview, allocation summary and audit. No backend, no cookies, no telemetry.',
    'page',
  );
  add(
    '/install/',
    'Install | Caiman (pre-alpha)',
    hasInstallers
      ? 'Install the pre-alpha Caiman SDK with verified platform installers or packages, or configure a developer build environment.'
      : 'No installer is published yet. Today the compiler is built from a checkout; this page carries the developer setup document.',
    'page',
  );
  add(
    '/install/from-source/',
    'Build from source | Caiman (pre-alpha)',
    hasWorkbook
      ? 'Step-by-step workbook for building and verifying the Caiman compiler and C11 runtime from source across macOS and Linux.'
      : 'The from-source workbook is not written yet. What exists today is the developer setup document, which this page links and summarises.',
    'page',
  );
  add(
    '/recipes/',
    'Recipes | Caiman (pre-alpha)',
    'Task-indexed, compiler-verified how-tos: a working program, why it is safe, the wrong attempt with the real compiler message, and the fix.',
    'listing',
  );
  for (const recipe of index.recipes) {
    add(recipePath(recipe.id), `${recipe.title} | Caiman recipe`, recipe.headers.Goal || recipe.title, 'recipe', {
      id: recipe.id,
    });
  }
  add(
    '/runbooks/',
    'Runbooks | Caiman (pre-alpha)',
    index.runbooks.length > 0
      ? `${index.runbooks.length} operational runbooks for production engineering: deployment, observability, key management and incident response.`
      : 'Operational runbooks for production engineering. None is written yet, and this page says so instead of listing placeholders.',
    'listing',
  );
  for (const runbook of index.runbooks) {
    add(runbookPath(runbook.id), `${runbook.title} | Caiman runbook`, runbook.headers.Goal || runbook.title, 'runbook', {
      id: runbook.id,
    });
  }
  add(
    '/articles/',
    'Articles | Caiman (pre-alpha)',
    index.articles.length > 0
      ? `${index.articles.length} technical deep dives with reproducible benchmarks, compiler provenance and C11 code-generation walkthroughs.`
      : 'Technical deep dives with reproducible measurements. None is published yet, and this page says so instead of listing placeholders.',
    'listing',
  );
  for (const article of index.articles) {
    add(articlePath(article.id), `${article.title} | Caiman article`, article.headers.Goal || article.title, 'article', {
      id: article.id,
    });
  }
  add(
    '/std/',
    'Standard library | Caiman (pre-alpha)',
    'Every standard-library package as the compiler index reports it: modules, exported symbols, effect tags and core-map notes.',
    'listing',
  );
  for (const pkg of index.packages) {
    add(
      stdPath(pkg.name),
      `std/${pkg.name} | Caiman standard library`,
      `The std/${pkg.name} package: ${pkg.modules.length} module(s) and ${pkg.symbolCount} symbol(s), as the compiler index reports them.`,
      'page',
      { pkg: pkg.name },
    );
  }
  add(
    '/errors/',
    'Compiler diagnostics | Caiman (pre-alpha)',
    'Every diagnostic code the compiler can emit, from the compiler index: family, rules, what triggers it and how to fix it.',
    'listing',
  );
  for (const diagnostic of index.diagnostics) {
    add(
      errorPath(diagnostic.code),
      `${diagnostic.code}: ${diagnostic.title} | Caiman diagnostic`,
      `Compiler diagnostic ${diagnostic.code} (${diagnostic.family}): ${diagnostic.title}.`,
      'error',
      { code: diagnostic.code },
    );
  }
  add(
    '/search/',
    'Search | Caiman (pre-alpha)',
    'Offline static search over the whole portal. The index is built at build time and no query leaves the browser.',
    'page',
  );

  cached = { pages, index, byPath: new Map(pages.map((page) => [page.path, page])) };
  return cached;
}
