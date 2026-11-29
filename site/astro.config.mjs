import { defineConfig } from 'astro/config';
import mdx from '@astrojs/mdx';
import react from '@astrojs/react';
import sitemap from '@astrojs/sitemap';
import tailwindcss from '@tailwindcss/vite';
import { unified } from '@astrojs/markdown-remark';
import expressiveCode from 'astro-expressive-code';
import { remarkMermaid } from './src/lib/remark-mermaid';
import { rehypeStripFirstH1 } from './src/lib/rehype-strip-first-h1';
import { rehypeResolveLinks } from './src/lib/rehype-resolve-links';

// https://astro.build/config
export default defineConfig({
  site: 'https://mcp2cli.dev',
  base: '/',
  trailingSlash: 'never',
  integrations: [
    react(),
    // Expressive Code runs the code-block pipeline: Shiki-powered syntax
    // highlighting, copy button, dark/light theme sync, frame titles.
    // Options live in ./ec.config.mjs so the <Code> Astro component (used
    // by non-markdown templates) can pick them up too. Must come BEFORE
    // `mdx()` in the integration array.
    expressiveCode(),
    mdx(),
    sitemap(),
  ],
  // Astro 7 defaults compressHTML to 'jsx', which strips whitespace
  // between inline elements; keep the v6 behaviour so inline text in
  // templates renders unchanged.
  compressHTML: true,
  markdown: {
    // Astro 7 defaults to the Sätteri markdown processor; our custom
    // remark/rehype plugins need the unified pipeline from
    // @astrojs/markdown-remark.
    processor: unified({
      remarkPlugins: [remarkMermaid],
      rehypePlugins: [rehypeStripFirstH1, rehypeResolveLinks],
    }),
  },
  vite: {
    // Tailwind CSS v4 runs as a Vite plugin (replaces @astrojs/tailwind).
    plugins: [tailwindcss()],
    server: {
      fs: {
        // Allow serving files from one level up (for ../docs content).
        allow: ['..'],
      },
    },
  },
});
