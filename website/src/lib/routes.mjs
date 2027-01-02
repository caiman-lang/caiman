// URL taxonomy of the portal. Every page that exists is listed by the routes that generate it; this
// module holds the shared naming rules so a link, the sitemap and a route can never disagree.

export function recipePath(id) {
  return `/recipes/${id}/`;
}

export function runbookPath(id) {
  return `/runbooks/${id}/`;
}

export function articlePath(slug) {
  return `/articles/${slug}/`;
}

export function stdPath(pkg) {
  return `/std/${pkg}/`;
}

export function errorPath(code) {
  return `/errors/${code}/`;
}

/** `docs/research/ARTICLE_<NAME>.md` -> `<name>` in lowercase with underscores turned into hyphens. */
export function articleSlug(fileName) {
  return fileName
    .replace(/^ARTICLE_/, '')
    .replace(/\.md$/, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '');
}

/**
 * Map a repository path (as written in a Markdown link) to a portal page, or null when the portal has
 * no page for it. A null result is rendered as a link into the public repository, never as a dead link.
 */
export function portalPathForRepoPath(repoRelPath) {
  const clean = repoRelPath.replace(/^\.\//, '');
  if (clean === 'README.md') return '/';
  if (clean === 'docs/SETUP.md') return '/install/';
  if (clean === 'docs/BUILD_FROM_SOURCE_WORKBOOK.md') return '/install/from-source/';
  if (clean === 'docs/QUICKSTART_30MIN.md') return '/quickstart/';
  if (clean === 'docs/TOUR.md') return '/tour/';
  if (clean === 'docs/recipes/INDEX.md' || clean === 'docs/recipes/README.md') return '/recipes/';
  if (clean === 'docs/runbooks/INDEX.md' || clean === 'docs/runbooks/README.md') return '/runbooks/';
  let match = /^docs\/recipes\/(\d{3}-[a-z0-9-]+)\.md$/.exec(clean);
  if (match) return recipePath(match[1]);
  match = /^docs\/runbooks\/(\d{3}-[a-z0-9-]+)\.md$/.exec(clean);
  if (match) return runbookPath(match[1]);
  match = /^docs\/research\/(ARTICLE_[A-Za-z0-9_-]+\.md)$/.exec(clean);
  if (match) return articlePath(articleSlug(match[1]));
  return null;
}
