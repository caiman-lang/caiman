// Shape the compiler index (`caiman index --json`, schema docs/spec/CAIMAN_INDEX_SCHEMA.md) for the
// portal. The index is the single source of truth for standard-library packages and diagnostics; the
// portal only sorts and groups it, it never edits or supplements it.
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { firstErrorCode, loadArticles, loadRecipes, loadRunbooks, readRepoFile, repoExists, websiteRoot } from './repo.mjs';
import { scrubPublicText } from './site.mjs';

let cached = null;

function readIndexFile() {
  const file = path.join(websiteRoot, '.astro', 'caiman-index.json');
  if (!existsSync(file)) {
    throw new Error(
      'the compiler index is missing (website/.astro/caiman-index.json). Run `npm run index` or `npm run build`.',
    );
  }
  return JSON.parse(readFileSync(file, 'utf8'));
}

function recipeWrongCode(recipe) {
  const wrong = recipe.headers.Wrong;
  if (!wrong) return null;
  // The stored message of a wrong attempt is the entry stem plus `.wrong.expected_err`
  // (docs/recipes/README.md, "Files per recipe").
  const stored = wrong.replace(/\.wrong\.cm$/, '.wrong.expected_err');
  if (!repoExists(stored)) return null;
  return firstErrorCode(readRepoFile(stored));
}

function recipeSourcePath(recipe) {
  const marker = (recipe.blocks || []).find((block) => block.type === 'marker' && block.kind === 'Source');
  if (marker && marker.path) return marker.path;
  return recipe.headers.Run || `examples/recipes/${recipe.id}.cm`;
}

export function loadIndex() {
  if (cached) return cached;
  const raw = readIndexFile();
  const modules = [...raw.modules]
    .map((m) => ({ ...m, doc_summary: m.doc_summary ? scrubPublicText(m.doc_summary) : m.doc_summary }))
    .sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const symbols = [...(raw.symbols || [])]
    .map((s) => ({
      ...s,
      doc: s.doc ? scrubPublicText(s.doc) : s.doc,
      core: s.core && typeof s.core === 'object'
        ? { ...s.core, tune: s.core.tune ? scrubPublicText(s.core.tune) : s.core.tune }
        : s.core,
    }))
    .sort((a, b) => {
      if (a.module_id !== b.module_id) return a.module_id < b.module_id ? -1 : 1;
      if (a.line !== b.line) return (a.line || 0) - (b.line || 0);
      return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
    });
  const symbolsByModule = new Map();
  for (const symbol of symbols) {
    if (!symbolsByModule.has(symbol.module_id)) symbolsByModule.set(symbol.module_id, []);
    symbolsByModule.get(symbol.module_id).push(symbol);
  }

  const packages = new Map();
  for (const module of modules) {
    if (!packages.has(module.package)) {
      packages.set(module.package, { name: module.package, modules: [], symbolCount: 0, exportedCount: 0, layers: new Set() });
    }
    const pkg = packages.get(module.package);
    pkg.modules.push(module);
    pkg.symbolCount += module.symbol_count || 0;
    pkg.exportedCount += module.exported_count || 0;
    pkg.layers.add(module.layer);
  }
  const packageList = [...packages.values()]
    .map((pkg) => ({ ...pkg, layers: [...pkg.layers].sort((a, b) => a - b) }))
    .sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));

  const diagnostics = [...raw.diagnostics]
    .map((d) => ({
      ...d,
      title: d.title ? scrubPublicText(d.title) : d.title,
      summary: d.summary ? scrubPublicText(d.summary) : d.summary,
      plain_explanation: d.plain_explanation ? scrubPublicText(d.plain_explanation) : d.plain_explanation,
    }))
    .sort((a, b) => (a.code < b.code ? -1 : a.code > b.code ? 1 : 0));
  const diagnosticsByCode = new Map(diagnostics.map((entry) => [entry.code, entry]));
  const adviseRules = [...(raw.advise_rules || [])]
    .map((r) => ({
      ...r,
      what: r.what ? scrubPublicText(r.what) : r.what,
      fix: r.fix ? scrubPublicText(r.fix) : r.fix,
      plain_explanation: r.plain_explanation ? scrubPublicText(r.plain_explanation) : r.plain_explanation,
    }))
    .sort((a, b) => (a.id < b.id ? -1 : 1));

  const recipes = loadRecipes();
  const runbooks = loadRunbooks();
  const articles = loadArticles();
  const recipesByCode = new Map();
  for (const recipe of recipes) {
    const code = recipeWrongCode(recipe);
    if (!code) continue;
    if (!recipesByCode.has(code)) recipesByCode.set(code, []);
    recipesByCode.get(code).push(recipe);
  }

  cached = {
    sourceCommit: typeof raw.source_commit === 'string' ? raw.source_commit : 'unknown',
    stats: raw.stats || {},
    guarantees: raw.guarantees || [],
    effectsTaxonomy: raw.effects_taxonomy || [],
    modules,
    symbols,
    symbolsByModule,
    packages: packageList,
    packageByName: new Map(packageList.map((pkg) => [pkg.name, pkg])),
    diagnostics,
    diagnosticsByCode,
    adviseRules,
    recipes,
    runbooks,
    articles,
    recipesByCode,
    recipeSourcePath,
    recipeWrongCode,
  };
  return cached;
}
