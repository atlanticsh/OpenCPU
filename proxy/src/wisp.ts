// The server side of the Wisp protocol: many TCP and UDP streams carried
// over one WebSocket, each frame being one WebSocket message.
//
// A frame is a type (u8), a stream id (u32, little-endian) and a payload.
// Version 2 (asked for with the `wisp-v2` WebSocket subprotocol) starts
// with an INFO exchange that agrees on extensions; this server offers UDP,
// stream open confirmation (a CONTINUE once the TCP connection is up) and
// OpenCPU's half-close (an empty DATA frame ends one direction of a
// stream). Version 1 clients get none of them.
//
// This module knows nothing of the runtime: the Cloudflare Worker
// (`worker.ts`) and the development server (`dev.ts`) give it a way to send
// frames and to open TCP connections.

const CONNECT = 0x01
const DATA = 0x02
const CONTINUE = 0x03
const CLOSE = 0x04
const INFO = 0x05

const STREAM_TCP = 0x01
const STREAM_UDP = 0x02

const EXT_UDP = 0x01
const EXT_CONFIRM = 0x05
const EXT_HALF_CLOSE = 0xf0

/** Close reasons. */
export const Reason = {
  unknown: 0x01,
  voluntary: 0x02,
  networkError: 0x03,
  invalid: 0x41,
  unreachable: 0x42,
  connectTimeout: 0x43,
  refused: 0x44,
  blocked: 0x48,
  throttled: 0x49,
} as const

/** DATA frames a stream may have in flight before the next CONTINUE. */
const BUFFER = 128

/** A TCP connection, as the runtime opens it. */
export type Conn = {
  /** Settles when the connection is up, or fails. */
  opened: Promise<unknown>
  readable: ReadableStream<Uint8Array>
  writable: WritableStream<Uint8Array>
  close: () => void
}

/** What a session may reach. */
export type Policy = {
  /** TCP ports allowed, or every port. */
  tcpPorts: ReadonlySet<number> | 'any'
  /** Whether private, loopback and link-local addresses may be reached. */
  allowPrivate: boolean
  /** Streams open at once per WebSocket. */
  maxStreams: number
  /** Where DNS queries (UDP to port 53) go, as DNS over HTTPS. */
  dohUrl: string
}

export type Runtime = {
  /** Sends one frame over the WebSocket. */
  send: (frame: Uint8Array) => void
  /** Opens a TCP connection; may throw at once. */
  dial: (hostname: string, port: number) => Conn
  /** The close reason a failed connection's error means. */
  reasonOf: (error: unknown) => number
}

type TcpStream = {
  kind: 'tcp'
  conn: Conn
  writer: WritableStreamDefaultWriter<Uint8Array>
  /** Data from the client not yet written; an empty chunk ends writing. */
  queue: Array<Uint8Array>
  writing: boolean
  sinceContinue: number
  closed: boolean
}

type UdpStream = { kind: 'udp'; port: number }

type Stream = TcpStream | UdpStream

function frame(
  type: number,
  id: number,
  payload: Uint8Array | Array<number> = [],
) {
  const bytes = new Uint8Array(5 + payload.length)
  const view = new DataView(bytes.buffer)
  bytes[0] = type
  view.setUint32(1, id, true)
  bytes.set(payload, 5)
  return bytes
}

function u32(value: number) {
  const bytes = new Uint8Array(4)
  new DataView(bytes.buffer).setUint32(0, value, true)
  return bytes
}

/** Whether `host` names a private, loopback, link-local or otherwise
 * internal address (by its text: names that resolve to one are the
 * runtime's to refuse). */
export function isPrivateHost(host: string): boolean {
  const h = host.toLowerCase().replace(/^\[|\]$/g, '')
  if (h === 'localhost' || h.endsWith('.localhost') || h.endsWith('.local')) {
    return true
  }
  const v4 = h.match(/^(\d+)\.(\d+)\.(\d+)\.(\d+)$/)
  if (v4) {
    const [a, b] = [Number(v4[1]), Number(v4[2])]
    return (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 100 && b >= 64 && b < 128) ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b < 32) ||
      (a === 192 && b === 168) ||
      a >= 224
    )
  }
  if (h.includes(':')) {
    return (
      h === '::' ||
      h === '::1' ||
      /^f[cd]/.test(h) ||
      /^fe[89ab]/.test(h) ||
      h.startsWith('::ffff:')
    )
  }
  return false
}

/** One WebSocket's streams. */
export class WispSession {
  private streams = new Map<number, Stream>()
  private ready = false
  private confirm = false
  private halfClose = false
  private ended = false

  constructor(
    private runtime: Runtime,
    private policy: Policy,
    private v2: boolean,
  ) {}

  /** The WebSocket is open: the server speaks first. */
  start() {
    if (!this.v2) {
      this.ready = true
      this.runtime.send(frame(CONTINUE, 0, u32(BUFFER)))
      return
    }
    const info = [2, 0]
    for (const ext of [EXT_UDP, EXT_CONFIRM, EXT_HALF_CLOSE])
      info.push(ext, 0, 0, 0, 0)
    this.runtime.send(frame(INFO, 0, info))
  }

  /** The WebSocket closed: every connection closes. */
  end() {
    this.ended = true
    for (const [id] of this.streams) this.drop(id)
  }

  receive(data: Uint8Array) {
    if (data.length < 5 || this.ended) return
    const view = new DataView(data.buffer, data.byteOffset, data.byteLength)
    const type = data[0]
    const id = view.getUint32(1, true)
    const payload = data.subarray(5)
    if (id === 0) {
      if (type === INFO && this.v2 && !this.ready) this.hello(payload)
      return
    }
    if (!this.ready) return
    switch (type) {
      case CONNECT:
        this.connect(id, payload)
        break
      case DATA:
        this.data(id, payload)
        break
      case CLOSE:
        this.drop(id)
        break
    }
  }

  /** The client's INFO: the extensions both sides support. */
  private hello(payload: Uint8Array) {
    const view = new DataView(
      payload.buffer,
      payload.byteOffset,
      payload.byteLength,
    )
    let at = 2
    while (at + 5 <= payload.length) {
      const ext = payload[at]
      if (ext === EXT_CONFIRM) this.confirm = true
      if (ext === EXT_HALF_CLOSE) this.halfClose = true
      at += 5 + view.getUint32(at + 1, true)
    }
    this.ready = true
    this.runtime.send(frame(CONTINUE, 0, u32(BUFFER)))
  }

  private close(id: number, reason: number) {
    this.runtime.send(frame(CLOSE, id, [reason]))
    this.drop(id)
  }

  private drop(id: number) {
    const stream = this.streams.get(id)
    this.streams.delete(id)
    if (stream?.kind === 'tcp' && !stream.closed) {
      stream.closed = true
      try {
        stream.conn.close()
      } catch {
        // Already closed.
      }
    }
  }

  private connect(id: number, payload: Uint8Array) {
    if (payload.length < 3 || this.streams.has(id)) {
      this.runtime.send(frame(CLOSE, id, [Reason.invalid]))
      return
    }
    const kind = payload[0]
    const port = payload[1] | (payload[2] << 8)
    const host = new TextDecoder().decode(payload.subarray(3))
    if (this.streams.size >= this.policy.maxStreams) {
      this.runtime.send(frame(CLOSE, id, [Reason.throttled]))
      return
    }
    if (!host || port === 0) {
      this.runtime.send(frame(CLOSE, id, [Reason.invalid]))
      return
    }
    if (kind === STREAM_UDP) {
      // Only DNS, answered over HTTPS: the runtime may have no UDP.
      if (port !== 53) {
        this.runtime.send(frame(CLOSE, id, [Reason.blocked]))
        return
      }
      this.streams.set(id, { kind: 'udp', port })
      return
    }
    if (kind !== STREAM_TCP) {
      this.runtime.send(frame(CLOSE, id, [Reason.invalid]))
      return
    }
    const ports = this.policy.tcpPorts
    if (
      (ports !== 'any' && !ports.has(port)) ||
      (!this.policy.allowPrivate && isPrivateHost(host))
    ) {
      this.runtime.send(frame(CLOSE, id, [Reason.blocked]))
      return
    }
    let conn: Conn
    try {
      conn = this.runtime.dial(host, port)
    } catch (error) {
      this.runtime.send(frame(CLOSE, id, [this.runtime.reasonOf(error)]))
      return
    }
    const stream: TcpStream = {
      kind: 'tcp',
      conn,
      writer: conn.writable.getWriter(),
      queue: [],
      writing: false,
      sinceContinue: 0,
      closed: false,
    }
    this.streams.set(id, stream)
    conn.opened.then(
      () => {
        if (stream.closed) return
        if (this.confirm) this.runtime.send(frame(CONTINUE, id, u32(BUFFER)))
        void this.pump(id, stream)
        void this.read(id, stream)
      },
      (error) => {
        if (!stream.closed) this.close(id, this.runtime.reasonOf(error))
      },
    )
  }

  private data(id: number, payload: Uint8Array) {
    const stream = this.streams.get(id)
    if (!stream) return
    if (stream.kind === 'udp') {
      void this.dns(id, payload.slice())
      return
    }
    // Without half-close, an empty DATA frame means nothing.
    if (payload.length === 0 && !this.halfClose) return
    stream.queue.push(payload.slice())
    void this.pump(id, stream)
  }

  /** Writes what the client sent, telling it when there is room again. */
  private async pump(id: number, stream: TcpStream) {
    if (stream.writing) return
    stream.writing = true
    try {
      await stream.conn.opened
      while (stream.queue.length > 0 && !stream.closed) {
        const chunk = stream.queue.shift()!
        if (chunk.length === 0) {
          await stream.writer.close()
        } else {
          await stream.writer.write(chunk)
        }
        stream.sinceContinue++
        if (stream.queue.length === 0 || stream.sinceContinue >= BUFFER / 2) {
          stream.sinceContinue = 0
          if (!stream.closed) {
            this.runtime.send(
              frame(CONTINUE, id, u32(BUFFER - stream.queue.length)),
            )
          }
        }
      }
    } catch {
      if (!stream.closed) this.close(id, Reason.networkError)
    } finally {
      stream.writing = false
    }
  }

  /** Sends what the far end sends, then says it ended. */
  private async read(id: number, stream: TcpStream) {
    const reader = stream.conn.readable.getReader()
    try {
      for (;;) {
        const { done, value } = await reader.read()
        if (stream.closed) return
        if (done) break
        if (value.length > 0) this.runtime.send(frame(DATA, id, value))
      }
      if (this.halfClose) {
        this.runtime.send(frame(DATA, id))
      } else {
        this.close(id, Reason.voluntary)
      }
    } catch {
      if (!stream.closed) this.close(id, Reason.networkError)
    }
  }

  /** A DNS query, answered over HTTPS. */
  private async dns(id: number, query: Uint8Array<ArrayBuffer>) {
    try {
      const response = await fetch(this.policy.dohUrl, {
        method: 'POST',
        headers: {
          'content-type': 'application/dns-message',
          accept: 'application/dns-message',
        },
        body: query,
      })
      if (!response.ok) return
      const answer = new Uint8Array(await response.arrayBuffer())
      if (this.streams.has(id)) this.runtime.send(frame(DATA, id, answer))
    } catch {
      // A lost datagram: the client's resolver asks again.
    }
  }
}
