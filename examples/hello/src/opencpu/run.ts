import type {
  FromWorker,
  HttpRequest,
  Source,
  Stats,
  ToWorker,
} from './protocol'

export type { Source, Stats }

/** The guest's network and servers. */
export type NetworkOptions = {
  /** The Wisp proxy's WebSocket URL; without it, only loopback. */
  network?: string
  /** The TCP ports guest servers listen on, whenever they change. */
  onPorts?: (ports: Array<number>) => void
}

/** How a program ended: it exited, or `stop` ended it (`stopped`). */
export type RunResult =
  Extract<FromWorker, { type: 'exit' }> | { type: 'stopped' }

/** A program running in its own Web Worker. */
export type RunningProgram = {
  /** Settles when the program exits. */
  done: Promise<RunResult>
  /** Sends keystrokes (xterm.js `onData` strings). */
  input: (data: string) => void
  /** Tells the program the terminal's new size. */
  resize: (rows: number, cols: number) => void
  /** Ends the program at once (its worker is terminated). */
  stop: () => void
  /** The TCP ports guest servers listen on. */
  ports: () => Array<number>
  /** Sends a browser request to the guest server on `port`; the
   * `HttpReply` comes back on `reply`. */
  http: (port: number, request: HttpRequest, reply: MessagePort) => void
}

/**
 * Starts a RISC-V Linux program in a new Web Worker: a static executable,
 * a program inside an image, or a snapshot. Output is streamed to
 * `onOutput`.
 */
export function runProgram(
  source: Source,
  argv: Array<string>,
  envp: Array<string>,
  size: { rows: number; cols: number },
  onOutput: (fd: number, bytes: Uint8Array) => void,
  onStats?: (stats: Stats) => void,
  options: NetworkOptions = {},
): RunningProgram {
  const worker = new Worker(new URL('./worker.ts', import.meta.url), {
    type: 'module',
  })
  const send = (message: ToWorker, transfer: Array<Transferable> = []) =>
    worker.postMessage(message, transfer)

  let ports: Array<number> = []
  let stop = () => worker.terminate()
  const done = new Promise<RunResult>((resolve, reject) => {
    stop = () => {
      worker.terminate()
      resolve({ type: 'stopped' })
    }
    worker.onmessage = (event: MessageEvent<FromWorker>) => {
      const message = event.data
      if (message.type === 'output') {
        onOutput(message.fd, message.bytes)
        return
      }
      if (message.type === 'stats') {
        onStats?.(message.stats)
        return
      }
      if (message.type === 'ports') {
        ports = message.ports
        options.onPorts?.(ports)
        return
      }
      worker.terminate()
      if (message.type === 'exit') resolve(message)
      else reject(new Error(message.message))
    }
    worker.onerror = (event) => {
      worker.terminate()
      reject(new Error(event.message))
    }
  })

  // `?jit=0` in the page's address interprets everything, to compare.
  const jit = new URLSearchParams(location.search).get('jit') !== '0'
  const { network } = options
  send(
    { type: 'run', source, argv, envp, ...size, jit, network },
    source.kind === 'elf'
      ? [source.elf]
      : source.kind === 'snapshot'
        ? [source.snapshot]
        : [],
  )
  return {
    done,
    input: (data) => send({ type: 'input', data }),
    resize: (rows, cols) => send({ type: 'resize', rows, cols }),
    stop: () => stop(),
    ports: () => ports,
    http: (port, request, reply) =>
      send({ type: 'http', port, request, reply }, [
        reply,
        ...(request.body ? [request.body] : []),
      ]),
  }
}
