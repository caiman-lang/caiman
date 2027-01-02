// Static build configuration for the Caiman documentation portal.
// Output: `dist/` (git-ignored). No adapter, no server, no runtime backend.
import { defineConfig } from 'astro/config';

export default defineConfig({
  site: process.env.PUBLIC_SITE_URL || 'https://caiman-lang.org',
  output: 'static',
  outDir: 'dist',
  build: {
    // Clean URLs: /recipes/<slug>/index.html
    format: 'directory',
  },
  compressHTML: false,
  markdown: {
    // The portal renders its own code blocks (see src/lib/markdown.mjs); Astro's own
    // markdown pipeline is not used for the ingested documents.
    syntaxHighlight: false,
  },
  vite: {
    build: {
      // Deterministic output: no sourcemaps, no vendor chunk hashes that depend on the host.
      sourcemap: false,
    },
  },
});
