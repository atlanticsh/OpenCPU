// Deploys the demo as a static-assets Worker at
// https://atlantic.sh/opencpu/playground (`bun run deploy`, with the `cf`
// CLI). The route runs in front of the Worker that serves the rest of
// atlantic.sh, so only this path is taken over.
import { defineConfig, triggers } from 'cf/config'

export default defineConfig({
  worker: {
    name: 'opencpu-playground',
    compatibilityDate: '2026-12-04',
    workersDev: false,
    assets: {
      // Must match Vite's `base` (OPENCPU_BASE in the deploy script).
      basePath: '/opencpu/playground',
      notFoundHandling: 'single-page-application',
    },
    triggers: [
      triggers.fetch({
        pattern: 'atlantic.sh/opencpu/playground*',
        zone: 'atlantic.sh',
      }),
    ],
  },
})
