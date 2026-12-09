import { fileURLToPath, URL } from 'node:url';
import { defineConfig } from 'vite';

// Static, dependency-light landing page. Vercel builds `landing/` as the project
// root, so the output must stay inside it (`landing/dist`).
export default defineConfig({
  root: fileURLToPath(new URL('.', import.meta.url)),
  base: '/',
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    target: 'es2022',
    assetsDir: 'assets',
  },
});
