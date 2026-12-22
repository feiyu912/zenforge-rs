import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const BACKEND = 'http://127.0.0.1:8787';

const proxyPaths = [
  '/ws',
  '/runs',
  '/approvals',
  '/bots',
  '/teams',
  '/artifacts',
  '/computer',
  '/config',
  '/workspaces',
  '/workspace',
  '/skills',
  '/mcp',
  '/pairing',
  '/health',
];

const proxy: Record<string, unknown> = {};
for (const p of proxyPaths) {
  proxy[p] = {
    target: BACKEND,
    changeOrigin: true,
    ws: p === '/ws',
  };
}

export default defineConfig({
  base: './',
  plugins: [react()],
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: false,
    proxy: proxy as never,
  },
  preview: {
    host: '127.0.0.1',
    port: 5173,
  },
});
