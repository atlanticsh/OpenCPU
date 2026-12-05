// The Wisp proxy as a Cloudflare Worker: a WebSocket in, TCP connections
// out through `connect()`, DNS over HTTPS.
//
// Configuration (Worker variables): ALLOWED_ORIGINS, the pages that may
// connect (comma-separated origins; unset allows any, which only suits
// testing); TCP_PORTS, the ports guests may reach (default 80,443);
// DOH_URL, where DNS queries go (default Cloudflare's resolver).

import { connect } from 'cloudflare:sockets'
import { Reason, WispSession, type Policy } from './wisp'

type Env = {
  ALLOWED_ORIGINS?: string
  TCP_PORTS?: string
  DOH_URL?: string
}

const list = (value: string | undefined) =>
  (value ?? '')
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)

/** A failed `connect()`'s close reason, from its message (the runtime has
 * no error codes). */
function reasonOf(error: unknown): number {
  const message = String(error instanceof Error ? error.message : error)
  if (/refused/i.test(message)) return Reason.refused
  if (/timed? ?out/i.test(message)) return Reason.connectTimeout
  if (/prohibit|not allowed|cloudflare|blocked/i.test(message))
    return Reason.blocked
  return Reason.unreachable
}

export default {
  fetch(request: Request, env: Env): Response {
    if (request.headers.get('Upgrade')?.toLowerCase() !== 'websocket') {
      return new Response('OpenCPU Wisp proxy: connect with a WebSocket.\n', {
        status: 426,
      })
    }
    const origins = list(env.ALLOWED_ORIGINS)
    const origin = request.headers.get('Origin') ?? ''
    if (origins.length > 0 && !origins.includes(origin)) {
      return new Response('origin not allowed\n', { status: 403 })
    }
    const protocols = list(request.headers.get('Sec-WebSocket-Protocol') ?? '')
    const v2 = protocols.includes('wisp-v2')

    const ports = list(env.TCP_PORTS)
    const policy: Policy = {
      tcpPorts: new Set((ports.length > 0 ? ports : ['80', '443']).map(Number)),
      allowPrivate: false,
      maxStreams: 64,
      dohUrl: env.DOH_URL ?? 'https://cloudflare-dns.com/dns-query',
    }

    const [client, server] = Object.values(new WebSocketPair())
    server.accept()
    const session = new WispSession(
      {
        send: (frame) => {
          try {
            server.send(frame)
          } catch {
            // The WebSocket is closing.
          }
        },
        dial: (hostname, port) => {
          const socket = connect({ hostname, port }, { allowHalfOpen: true })
          return {
            opened: socket.opened,
            readable: socket.readable,
            writable: socket.writable,
            close: () => void socket.close(),
          }
        },
        reasonOf,
      },
      policy,
      v2,
    )
    server.addEventListener('message', (event: MessageEvent) => {
      if (typeof event.data !== 'string') {
        session.receive(new Uint8Array(event.data))
      }
    })
    server.addEventListener('close', () => session.end())
    server.addEventListener('error', () => session.end())
    session.start()

    return new Response(null, {
      status: 101,
      webSocket: client,
      headers: v2 ? { 'Sec-WebSocket-Protocol': 'wisp-v2' } : {},
    })
  },
}
