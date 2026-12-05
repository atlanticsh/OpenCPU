// The Wisp proxy for development, on this machine (Bun): the same protocol
// as the Worker, with Node's sockets. Every port and private addresses are
// allowed, so a guest reaches this machine at 10.0.2.2 as in the CLI; only
// the pages in ORIGINS may connect.
//
//   bun src/dev.ts            # ws://localhost:8790/
//   PORT=9000 ORIGINS=http://localhost:5173 bun src/dev.ts

import net from 'node:net'
import { Reason, WispSession, type Conn } from './wisp'

const port = Number(process.env.PORT ?? 8790)
const origins = (
  process.env.ORIGINS ?? 'http://localhost:3000,http://127.0.0.1:3000'
)
  .split(',')
  .map((s) => s.trim())

function dial(hostname: string, port: number): Conn {
  const socket = net.connect({ host: hostname, port, allowHalfOpen: true })
  socket.setNoDelay(true)
  const opened = new Promise<void>((resolve, reject) => {
    socket.once('connect', () => resolve())
    socket.once('error', reject)
  })
  opened.catch(() => {})
  return {
    opened,
    readable: new ReadableStream<Uint8Array>({
      start(controller) {
        socket.on('data', (chunk: Uint8Array) =>
          controller.enqueue(new Uint8Array(chunk)),
        )
        socket.on('end', () => controller.close())
        socket.on('error', (error) => {
          try {
            controller.error(error)
          } catch {
            // Already closed.
          }
        })
      },
    }),
    writable: new WritableStream<Uint8Array>({
      write: (chunk) =>
        new Promise((resolve, reject) =>
          socket.write(chunk, (error) => (error ? reject(error) : resolve())),
        ),
      close: () => new Promise((resolve) => socket.end(() => resolve())),
    }),
    close: () => socket.destroy(),
  }
}

function reasonOf(error: unknown): number {
  switch ((error as { code?: string }).code) {
    case 'ECONNREFUSED':
      return Reason.refused
    case 'ETIMEDOUT':
      return Reason.connectTimeout
    default:
      return Reason.unreachable
  }
}

type Data = { v2: boolean; session?: WispSession }

Bun.serve<Data>({
  port,
  fetch(request, server) {
    const origin = request.headers.get('Origin') ?? ''
    if (!origins.includes(origin)) {
      return new Response('origin not allowed\n', { status: 403 })
    }
    const protocols = (request.headers.get('Sec-WebSocket-Protocol') ?? '')
      .split(',')
      .map((s) => s.trim())
    const v2 = protocols.includes('wisp-v2')
    const upgraded = server.upgrade(request, {
      data: { v2 },
      headers: v2 ? { 'Sec-WebSocket-Protocol': 'wisp-v2' } : {},
    })
    return upgraded
      ? undefined
      : new Response('OpenCPU Wisp proxy: connect with a WebSocket.\n', {
          status: 426,
        })
  },
  websocket: {
    open(ws) {
      const session = new WispSession(
        { send: (frame) => void ws.send(frame), dial, reasonOf },
        {
          tcpPorts: 'any',
          allowPrivate: true,
          maxStreams: 256,
          dohUrl: process.env.DOH_URL ?? 'https://cloudflare-dns.com/dns-query',
        },
        ws.data.v2,
      )
      ws.data.session = session
      session.start()
    },
    message(ws, message) {
      if (typeof message !== 'string')
        ws.data.session?.receive(new Uint8Array(message))
    },
    close(ws) {
      ws.data.session?.end()
    },
  },
})

console.log(`Wisp proxy on ws://localhost:${port}/ for ${origins.join(', ')}`)
