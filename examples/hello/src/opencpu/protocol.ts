// Messages between the page and the OpenCPU worker.

/** What to run: a static executable, or a program inside a tar image
 * that becomes the guest's file system. */
export type Source =
  | { kind: 'elf'; elf: ArrayBuffer }
  | { kind: 'image'; image: ArrayBuffer; path: string; cwd: string }

export type ToWorker =
  | {
      type: 'run'
      source: Source
      argv: Array<string>
      envp: Array<string>
      rows: number
      cols: number
    }
  /** Keystrokes, as xterm.js `onData` produces them. */
  | { type: 'input'; data: string }
  | { type: 'resize'; rows: number; cols: number }

export type FromWorker =
  | { type: 'output'; fd: number; bytes: Uint8Array }
  | {
      type: 'exit'
      status: number
      description: string
      blocks: number
      milliseconds: number
    }
  | { type: 'error'; message: string }
