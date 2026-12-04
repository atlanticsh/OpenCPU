import type { FromWorker, Source, Stats, ToWorker } from './protocol'

export type { Source, Stats }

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
}

/**
 * Starts a RISC-V Linux program in a new Web Worker: a static executable,
 * or a program inside a tar image. Output is streamed to `onOutput`.
 */
export function runProgram(
  source: Source,
  argv: Array<string>,
  envp: Array<string>,
  size: { rows: number; cols: number },
  onOutput: (fd: number, bytes: Uint8Array) => void,
  onStats?: (stats: Stats) => void,
): RunningProgram {
  const worker = new Worker(new URL('./worker.ts', import.meta.url), {
    type: 'module',
  })
  const send = (message: ToWorker, transfer: Array<Transferable> = []) =>
    worker.postMessage(message, transfer)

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
  send({ type: 'run', source, argv, envp, ...size, jit }, [
    source.kind === 'elf' ? source.elf : source.image,
  ])
  return {
    done,
    input: (data) => send({ type: 'input', data }),
    resize: (rows, cols) => send({ type: 'resize', rows, cols }),
    stop: () => stop(),
  }
}
