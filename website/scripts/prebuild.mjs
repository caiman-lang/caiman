// Build step 1 of 3: make the compiler's own index available to the site build.
//
// The portal never ships a copy of the compiler index: it asks the compiler for it at build time
// (`caiman-proto index --json`), so a page can never drift from what the compiler says.
//
// Inputs (all read, never written outside website/.astro):
//   - the compiler binary: $CAIMAN_PROTO, else prototype/target/release/caiman-proto,
//     else prototype/target/debug/caiman-proto
//   - an explicit index file instead of a compiler: $CAIMAN_INDEX_JSON (opt-in; the build says so)
//   - the TextMate grammar the site highlights with: editors/vscode/syntaxes/caiman.tmLanguage.json
//   - the browser playground artifact, when it has been built:
//     $CAIMAN_PLAYGROUND_WASM, else website/playground-wasm/target/wasm32-unknown-unknown/{release,debug}/
//     caiman_playground_wasm.wasm (the crate's cdylib name) or caiman_playground.wasm
//
// Output: website/.astro/caiman-index.json and website/.astro/build-meta.json (both git-ignored).
import { spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const repoRoot = fileURLToPath(new URL('../../', import.meta.url));
const websiteRoot = path.join(repoRoot, 'website');
const astroDir = path.join(websiteRoot, '.astro');
const indexOut = path.join(astroDir, 'caiman-index.json');
const metaOut = path.join(astroDir, 'build-meta.json');

function fail(message) {
  console.error(`prebuild: ${message}`);
  process.exit(1);
}

mkdirSync(astroDir, { recursive: true });

const grammar = path.join(repoRoot, 'editors', 'vscode', 'syntaxes', 'caiman.tmLanguage.json');
if (!existsSync(grammar)) {
  fail(`the TextMate grammar is missing: ${path.relative(repoRoot, grammar)}`);
}

const stdRoot = path.join(repoRoot, 'std');
const explicitIndex = process.env.CAIMAN_INDEX_JSON || '';
let compiler = process.env.CAIMAN_PROTO || '';
let indexSource = 'compiler';

if (explicitIndex) {
  const resolved = path.resolve(repoRoot, explicitIndex);
  if (!existsSync(resolved)) fail(`CAIMAN_INDEX_JSON names a file that does not exist: ${explicitIndex}`);
  if (resolved !== indexOut) writeFileSync(indexOut, readFileSync(resolved));
  indexSource = `file:${path.relative(repoRoot, resolved)}`;
  console.log(`prebuild: using the index file ${path.relative(repoRoot, resolved)} (no compiler run)`);
} else {
  if (!compiler) {
    const found = ['prototype/target/release/caiman-proto', 'prototype/target/debug/caiman-proto']
      .map((candidate) => path.join(repoRoot, candidate))
      .filter((full) => existsSync(full))
      .sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs);
    compiler = found[0] || '';
  }
  if (!compiler) {
    fail(
      'no compiler binary found. Build it first (cargo build --manifest-path prototype/Cargo.toml --bin caiman-proto),\n' +
        '         or set CAIMAN_PROTO to its path, or set CAIMAN_INDEX_JSON to an index file you trust.',
    );
  }
  const args = ['index', '--json', '--out', indexOut];
  if (existsSync(stdRoot)) args.push('--std-root', stdRoot);
  const run = spawnSync(compiler, args, { cwd: repoRoot, encoding: 'utf8' });
  if (run.status !== 0 || !existsSync(indexOut)) {
    fail(`the compiler index failed (exit ${run.status}):\n${run.stderr || run.stdout}`);
  }
  indexSource = path.relative(repoRoot, compiler);
}

let index;
try {
  index = JSON.parse(readFileSync(indexOut, 'utf8'));
} catch (err) {
  fail(`the index file does not parse as JSON: ${err.message}`);
}
if (!index || !Array.isArray(index.modules) || !Array.isArray(index.diagnostics)) {
  fail('the index file is not a caiman-index/1 document (modules and diagnostics are required)');
}

const wasmCandidates = [
  process.env.CAIMAN_PLAYGROUND_WASM || '',
  ...['release', 'debug'].flatMap((profile) =>
    ['caiman_playground_wasm.wasm', 'caiman_playground.wasm'].map((name) =>
      path.join(websiteRoot, 'playground-wasm', 'target', 'wasm32-unknown-unknown', profile, name),
    ),
  ),
].filter(Boolean);
const wasm = wasmCandidates.find((candidate) => existsSync(candidate)) || null;

const meta = {
  index_source: indexSource,
  source_commit: typeof index.source_commit === 'string' ? index.source_commit : 'unknown',
  module_count: index.modules.length,
  symbol_count: Array.isArray(index.symbols) ? index.symbols.length : 0,
  diagnostic_count: index.diagnostics.length,
  package_count: new Set(index.modules.map((m) => m.package)).size,
  playground_wasm: wasm ? path.relative(repoRoot, wasm) : null,
  playground_wasm_bytes: wasm ? statSync(wasm).size : 0,
  grammar: path.relative(repoRoot, grammar),
};
writeFileSync(metaOut, `${JSON.stringify(meta, null, 2)}\n`);

console.log(
  `prebuild: index from ${meta.index_source} (commit ${meta.source_commit}, ${meta.module_count} modules, ` +
    `${meta.symbol_count} symbols, ${meta.diagnostic_count} diagnostics, ${meta.package_count} packages)`,
);
console.log(`prebuild: playground artifact ${meta.playground_wasm ? meta.playground_wasm : 'not built (the /play page says so)'}`);
