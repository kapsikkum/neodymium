import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

export default defineConfig({
  plugins: [svelte()],
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    sourcemap: false,
  },
  server: {
    proxy: {
      // changeOrigin must stay false so the backend sees the Vite Host
      // (e.g. localhost:5173) matching the browser Origin header.
      '/api': { target: 'http://127.0.0.1:4000', changeOrigin: false },
      '/healthz': { target: 'http://127.0.0.1:4000', changeOrigin: false },
    },
  },
});
