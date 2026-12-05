// Messages between the page and the OpenCPU worker.

import type { HttpRequest, HttpResponse } from './http'

export type { HttpRequest, HttpResponse }

/** What to run: a static executable, or a program inside a tar image
 * that becomes the guest's file system. */
export type Source =
  | { kind: 'elf'; elf: ArrayBuffer }
  | { kind: 'image'; image: ArrayBuffer; path: string; cwd: string }
  /** A whole system saved by `opencpu snapshot`, going on where it was. */
  | { kind: 'snapshot'; snapshot: ArrayBuffer }

export type ToWorker =
  | {
      type: 'run'
      source: Source
      argv: Array<string>
      envp: Array<string>
      rows: number
      cols: number
      /** Compile hot code to WebAssembly (false to interpret everything). */
      jit: boolean
      /** The Wisp proxy the guest's network goes through (a `ws:` or
       * `wss:` URL); without one, the guest has only its loopback. */
      network?: string
    }
  /** Keystrokes, as xterm.js `onData` produces them. */
  | { type: 'input'; data: string }
  | { type: 'resize'; rows: number; cols: number }
  /** A browser request for a guest server on `port`, answered on `reply`
   * with an `HttpReply`. */
  | { type: 'http'; port: number; request: HttpRequest; reply: MessagePort }

/** The answer to an `http` message. */
export type HttpReply =
  { response: HttpResponse } | { error: string; status: number }

/** A sample of the guest's counters (totals since it started). */
export type Stats = {
  /** `performance.now()` in the worker when sampled. */
  time: number
  instructions: number
  blocks: number
  syscalls: number
  translated: number
  compiled: number
  processes: number
  threads: number
  memoryUsed: number
  memoryReserved: number
}

export type FromWorker =
  | { type: 'output'; fd: number; bytes: Uint8Array }
  | { type: 'stats'; stats: Stats }
  | {
      type: 'exit'
      status: number
      description: string
      blocks: number
      milliseconds: number
    }
  | { type: 'error'; message: string }
  /** The TCP ports guest servers listen on, whenever they change. */
  | { type: 'ports'; ports: Array<number> }
