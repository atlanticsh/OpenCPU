// Guest servers in the browser: the Service Worker (`public/opencpu-sw.js`)
// turns requests for `port/N/...` into messages to this page, which hands
// them to the running program's worker.

import type { HttpReply, HttpRequest } from './protocol'
import type { RunningProgram } from './run'

let current: RunningProgram | null = null

/** The address where the browser reaches a guest server on `port`. */
export const portUrl = (port: number) =>
  `${import.meta.env.BASE_URL}port/${port}/`

/** Serves requests for guest ports from `program` (or from none). */
export function servePorts(program: RunningProgram | null) {
  current = program
  announce(program?.ports() ?? [])
}

/** Tells the Service Worker which ports this page serves. */
export function announce(ports: Array<number>) {
  void navigator.serviceWorker.ready.then((registration) =>
    registration.active?.postMessage({ type: 'opencpu-ports', ports }),
  )
}

type FromServiceWorker =
  | { type: 'opencpu-http'; port: number; request: HttpRequest }
  | { type: 'opencpu-ports?' }

/** Registers the Service Worker and answers it. Does nothing where
 * Service Workers are unavailable (plain HTTP other than localhost). */
export function registerServiceWorker() {
  if (!('serviceWorker' in navigator)) return
  navigator.serviceWorker.onmessage = (
    event: MessageEvent<FromServiceWorker>,
  ) => {
    const reply = event.ports[0] as MessagePort | undefined
    if (!reply) return
    if (event.data.type === 'opencpu-ports?') {
      reply.postMessage(current?.ports() ?? [])
      return
    }
    if (!current) {
      const answer: HttpReply = { status: 502, error: 'No guest is running.' }
      reply.postMessage(answer)
      return
    }
    current.http(event.data.port, event.data.request, reply)
  }
  void navigator.serviceWorker.register(
    `${import.meta.env.BASE_URL}opencpu-sw.js`,
    {
      scope: import.meta.env.BASE_URL,
    },
  )
}
