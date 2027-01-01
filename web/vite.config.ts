import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import pkg from './package.json' with { type: 'json' };

export default defineConfig({
  plugins: [svelte(), tailwindcss()],
  define: {
    __KORAFS_VERSION__: JSON.stringify(`v${pkg.version}`),
  },
  build: {
    target: ['es2020', 'chrome87', 'edge88', 'firefox78', 'safari14'],
    cssTarget: ['chrome87', 'safari14'],
    chunkSizeWarningLimit: 1500,
  },
  server: {
    port: 5173,
    proxy: {
      '/api': 'http://127.0.0.1:8090',
      '/d': 'http://127.0.0.1:8090',
      '/dl': 'http://127.0.0.1:8090',
      '/webman': 'http://127.0.0.1:8090',
    },
  },
});
