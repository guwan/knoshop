import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  base: '/',
  plugins: [react()],
  build: { outDir: 'dist', chunkSizeWarningLimit: 600 },
  server: {
    port: 5174,
    proxy: { '/api/v1': { target: 'http://localhost:8081', changeOrigin: true } }
  }
});
