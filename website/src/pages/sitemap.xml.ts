import type { APIRoute } from 'astro';
import { sitePages } from '../lib/pages.mjs';
import { absolute } from '../lib/site.mjs';

// Deterministic sitemap: sorted by the page registry, no timestamps.
export const GET: APIRoute = () => {
  const { pages } = sitePages();
  const entries = pages
    .map((page) => `  <url><loc>${absolute(page.path)}</loc></url>`)
    .join('\n');
  const body =
    '<?xml version="1.0" encoding="UTF-8"?>\n' +
    '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n' +
    `${entries}\n` +
    '</urlset>\n';
  return new Response(body, { headers: { 'content-type': 'application/xml; charset=utf-8' } });
};
