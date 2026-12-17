import { defineConfig } from 'vite';

export default defineConfig({
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (/node_modules\/(?:@codemirror\/|@replit\/codemirror-|@lezer\/|style-mod\/|crelt\/|w3c-keyname\/)/.test(id)) return 'vim-editor';
          if (/node_modules\/(?:katex\/|rehype-katex\/)/.test(id)) return 'math';
        },
      },
    },
  },
});
