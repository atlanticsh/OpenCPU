// The few runtime APIs this proxy uses, declared here so that type checking
// needs no packages: the Workers runtime's sockets and WebSocket pairs, and
// Bun's server and Node's sockets for the development server.

declare module 'cloudflare:sockets' {
  export type Socket = {
    readable: ReadableStream<Uint8Array>
    writable: WritableStream<Uint8Array>
    opened: Promise<unknown>
    closed: Promise<void>
    close(): Promise<void>
  }
  export function connect(
    address: { hostname: string; port: number },
    options?: {
      allowHalfOpen?: boolean
      secureTransport?: 'off' | 'on' | 'starttls'
    },
  ): Socket
}

declare class WebSocketPair {
  0: WebSocket & { accept(): void }
  1: WebSocket & { accept(): void }
}

interface ResponseInit {
  webSocket?: WebSocket
}

declare module 'node:net' {
  type Socket = {
    setNoDelay(on: boolean): void
    once(event: 'connect', listener: () => void): void
    once(event: 'error', listener: (error: unknown) => void): void
    on(event: 'data', listener: (chunk: Uint8Array) => void): void
    on(event: 'end', listener: () => void): void
    on(event: 'error', listener: (error: unknown) => void): void
    write(chunk: Uint8Array, callback: (error?: unknown) => void): void
    end(callback: () => void): void
    destroy(): void
  }
  const net: {
    connect(options: {
      host: string
      port: number
      allowHalfOpen?: boolean
    }): Socket
  }
  export default net
}

declare const process: { env: Record<string, string | undefined> }

declare namespace Bun {
  type ServerWebSocket<T> = {
    data: T
    send(data: Uint8Array): number
  }
  type Server = {
    upgrade<T>(
      request: Request,
      options: { data: T; headers?: Record<string, string> },
    ): boolean
  }
  function serve<T>(options: {
    port: number
    fetch(request: Request, server: Server): Response | undefined
    websocket: {
      open(ws: ServerWebSocket<T>): void
      message(ws: ServerWebSocket<T>, message: string | Uint8Array): void
      close(ws: ServerWebSocket<T>): void
    }
  }): unknown
}
