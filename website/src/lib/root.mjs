// Locate the repository root.
//
// The site build bundles these modules, so a path relative to `import.meta.url` is not reliable. The root is
// found by marker files instead (`prototype/Cargo.toml` and `website/package.json`), starting from
// $CAIMAN_REPO_ROOT, then the working directory and its parents.
import { existsSync } from 'node:fs';
import path from 'node:path';

function isRepoRoot(candidate) {
  return (
    existsSync(path.join(candidate, 'prototype', 'Cargo.toml')) &&
    existsSync(path.join(candidate, 'website', 'package.json'))
  );
}

function resolve() {
  const candidates = [];
  if (process.env.CAIMAN_REPO_ROOT) candidates.push(path.resolve(process.env.CAIMAN_REPO_ROOT));
  let dir = process.cwd();
  for (let depth = 0; depth < 8; depth += 1) {
    candidates.push(dir);
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }
  for (const candidate of candidates) {
    if (isRepoRoot(candidate)) return candidate;
  }
  throw new Error(
    'cannot locate the repository root: no directory up from the working directory holds both ' +
      'prototype/Cargo.toml and website/package.json. Run the build from the checkout, or set CAIMAN_REPO_ROOT.',
  );
}

export const repoRoot = resolve();
export const websiteRoot = path.join(repoRoot, 'website');
