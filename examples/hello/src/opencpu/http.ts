// HTTP/1.1 over a connection into the guest: what the Service Worker's
// requests become, and how a guest server's answer is read back.

/** A request as the Service Worker saw it. */
export type HttpRequest = {
  method: string
  /** Path and query, as the guest server should see them. */
  path: string
  headers: Array<[string, string]>
  body: ArrayBuffer | null
}

/** A response for the Service Worker to build a `Response` from. */
export type HttpResponse = {
  status: number
  statusText: string
  headers: Array<[string, string]>
  body: ArrayBuffer
}

const encoder = new TextEncoder()
const decoder = new TextDecoder()

/** Headers that describe the browser's connection to the page, not the
 * request: the guest gets its own. */
const HOP = new Set([
  'host',
  'connection',
  'keep-alive',
  'transfer-encoding',
  'te',
  'upgrade',
  'accept-encoding',
  'content-length',
])

/** The request's bytes: one request per connection (`Connection:
 * close`), uncompressed answers (`Accept-Encoding: identity`, since the
 * browser will not decode what the Service Worker passes on). */
export function encodeRequest(port: number, request: HttpRequest): Uint8Array {
  const lines = [
    `${request.method} ${request.path} HTTP/1.1`,
    `Host: localhost:${port}`,
    'Connection: close',
    'Accept-Encoding: identity',
  ]
  for (const [name, value] of request.headers) {
    if (!HOP.has(name.toLowerCase())) lines.push(`${name}: ${value}`)
  }
  const body = request.body ? new Uint8Array(request.body) : null
  if (body) lines.push(`Content-Length: ${body.length}`)
  const head = encoder.encode(lines.join('\r\n') + '\r\n\r\n')
  if (!body) return head
  const bytes = new Uint8Array(head.length + body.length)
  bytes.set(head)
  bytes.set(body, head.length)
  return bytes
}

function concat(chunks: Array<Uint8Array>): Uint8Array {
  const total = chunks.reduce((n, c) => n + c.length, 0)
  const bytes = new Uint8Array(total)
  let at = 0
  for (const c of chunks) {
    bytes.set(c, at)
    at += c.length
  }
  return bytes
}

function indexOf(bytes: Uint8Array, pattern: Array<number>, from = 0): number {
  outer: for (let i = from; i + pattern.length <= bytes.length; i++) {
    for (let j = 0; j < pattern.length; j++) {
      if (bytes[i + j] !== pattern[j]) continue outer
    }
    return i
  }
  return -1
}

const CRLF = [13, 10]
const CRLFCRLF = [13, 10, 13, 10]

/**
 * Reads a response as it arrives: the body ends with `Content-Length`,
 * with the last chunk of a chunked body, or when the server closes the
 * connection (HTTP/1.0 servers, Python's `http.server` among them).
 */
export class ResponseReader {
  private chunks: Array<Uint8Array> = []
  private ended = false

  push(bytes: Uint8Array) {
    this.chunks.push(bytes.slice())
  }

  /** The server closed the connection. */
  end() {
    this.ended = true
  }

  /** The response, once complete; `null` while more is to come. Throws
   * if the server closed without a whole response. */
  result(method: string): HttpResponse | null {
    const bytes = concat(this.chunks)
    this.chunks = [bytes]
    const headEnd = indexOf(bytes, CRLFCRLF)
    if (headEnd < 0) {
      if (this.ended)
        throw new Error('the server closed the connection without answering')
      return null
    }
    const [statusLine, ...headerLines] = decoder
      .decode(bytes.subarray(0, headEnd))
      .split('\r\n')
    const match = statusLine.match(/^HTTP\/\d\.\d (\d{3}) ?(.*)$/)
    if (!match) throw new Error(`not an HTTP response: ${statusLine}`)
    const status = Number(match[1])
    const headers: Array<[string, string]> = []
    for (const line of headerLines) {
      const colon = line.indexOf(':')
      if (colon > 0)
        headers.push([
          line.slice(0, colon).trim(),
          line.slice(colon + 1).trim(),
        ])
    }
    const header = (name: string) =>
      headers.find(([n]) => n.toLowerCase() === name)?.[1]?.toLowerCase()
    const rest = bytes.subarray(headEnd + 4)
    const kept = headers.filter(([n]) => !HOP.has(n.toLowerCase()))
    const done = (body: Uint8Array): HttpResponse => ({
      status,
      statusText: match[2],
      headers: kept,
      body: body.slice().buffer,
    })

    if (method === 'HEAD' || status === 204 || status === 304 || status < 200) {
      return done(new Uint8Array())
    }
    if (header('transfer-encoding')?.includes('chunked')) {
      const body: Array<Uint8Array> = []
      let at = 0
      for (;;) {
        const lineEnd = indexOf(rest, CRLF, at)
        if (lineEnd < 0) break
        const size = parseInt(decoder.decode(rest.subarray(at, lineEnd)), 16)
        if (Number.isNaN(size)) throw new Error('bad chunk size')
        if (size === 0) return done(concat(body))
        const start = lineEnd + 2
        if (rest.length < start + size + 2) break
        body.push(rest.subarray(start, start + size))
        at = start + size + 2
      }
      if (this.ended)
        throw new Error('the server closed the connection mid-response')
      return null
    }
    const length = header('content-length')
    if (length !== undefined) {
      const n = Number(length)
      if (rest.length >= n) return done(rest.subarray(0, n))
      if (this.ended)
        throw new Error('the server closed the connection mid-response')
      return null
    }
    return this.ended ? done(rest) : null
  }
}
