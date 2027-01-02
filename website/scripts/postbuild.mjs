// Build step 3 of 3: stage the browser playground artifact and build the offline search index.
//
// 1. The playground `.wasm` is a build artifact, never a tracked file. When it exists it is copied to
//    dist/playground-wasm/ so the Web Worker on /play can load it from the same origin. When it does not
//    exist, nothing is copied and the /play page (which read build-meta.json at build time) says so.
// 2. Pagefind builds a static, offline search index over dist/. No network, no cookies, no third party.
import { spawnSync } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const repoRoot = fileURLToPath(new URL('../../', import.meta.url));
const websiteRoot = path.join(repoRoot, 'website');
const dist = path.join(websiteRoot, 'dist');
const metaPath = path.join(websiteRoot, '.astro', 'build-meta.json');

function fail(message) {
  console.error(`postbuild: ${message}`);
  process.exit(1);
}

if (!existsSync(path.join(dist, 'index.html'))) fail('dist/index.html is missing; the site build did not run');

const meta = existsSync(metaPath) ? JSON.parse(readFileSync(metaPath, 'utf8')) : {};

if (meta.playground_wasm) {
  const from = path.join(repoRoot, meta.playground_wasm);
  const to = path.join(dist, 'playground-wasm', 'caiman_playground.wasm');
  mkdirSync(path.dirname(to), { recursive: true });
  copyFileSync(from, to);
  console.log(`postbuild: staged ${path.relative(repoRoot, to)} (${statSync(to).size} bytes)`);
} else {
  console.log('postbuild: no playground artifact to stage (the /play page states that it is not built)');
}

for (const scriptName of ['install.sh', 'install.ps1']) {
  const from = path.join(repoRoot, 'tools', 'packaging', 'install', scriptName);
  if (existsSync(from)) {
    const to = path.join(dist, scriptName);
    copyFileSync(from, to);
    console.log(`postbuild: staged ${path.relative(repoRoot, to)} (${statSync(to).size} bytes)`);
  }
}

const pagefind = path.join(websiteRoot, 'node_modules', '.bin', 'pagefind');
if (!existsSync(pagefind)) fail('pagefind is not installed; run `npm ci` in website/ first');
const run = spawnSync(pagefind, ['--site', dist, '--output-subdir', 'pagefind'], {
  cwd: websiteRoot,
  encoding: 'utf8',
});
process.stdout.write(run.stdout || '');
if (run.status !== 0) fail(`pagefind failed (exit ${run.status}):\n${run.stderr || ''}`);

let pages = 0;
const walk = (dir) => {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full);
    else if (entry.name.endsWith('.html')) pages += 1;
  }
};
walk(dist);
console.log(`postbuild: ${pages} HTML pages in dist/, search index in dist/pagefind/`);
