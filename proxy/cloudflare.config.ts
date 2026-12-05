// Deploys the Wisp proxy at wss://atlantic.sh/opencpu/wisp (`bun run
// deploy`, with the `cf` CLI), the network of the playground at
// atlantic.sh/opencpu/playground. Only that page may connect, and only to
// ports 80 and 443 (plus DNS over HTTPS).
import { defineConfig, triggers } from 'cf/config'

export default defineConfig({
  worker: {
    name: 'opencpu-wisp',
    entrypoint: './src/worker.ts',
    compatibilityDate: '2026-12-05',
    workersDev: false,
    vars: {
      ALLOWED_ORIGINS: 'https://atlantic.sh',
      TCP_PORTS: '80,443',
    },
    triggers: [
      triggers.fetch({
        pattern: 'atlantic.sh/opencpu/wisp*',
        zone: 'atlantic.sh',
      }),
    ],
  },
})
