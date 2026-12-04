import { defineConfig } from 'vite'
import { devtools } from '@tanstack/devtools-vite'

import { tanstackRouter } from '@tanstack/router-plugin/vite'

import viteReact from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

const config = defineConfig({
  // The public URL prefix: `/` in development, `/opencpu/playground/` for
  // the deploy (`bun run deploy`).
  base: process.env.OPENCPU_BASE ?? '/',
  resolve: { tsconfigPaths: true },
  // The OpenCPU worker imports the Wasm module: build it as an ES module.
  worker: { format: 'es' },
  plugins: [
    devtools(),
    tailwindcss(),
    tanstackRouter({ target: 'react', autoCodeSplitting: true }),
    viteReact(),
  ],
})

export default config
