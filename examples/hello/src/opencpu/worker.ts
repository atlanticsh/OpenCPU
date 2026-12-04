// Runs a RISC-V Linux program with OpenCPU, off the page's main thread:
// a static executable, or a whole file system from a tar image (a shell and
// the programs it starts).
//
// The program runs in slices. Between slices the worker yields, so it keeps
// receiving messages from the page. When every process waits, the worker
// sleeps until an `input` message arrives or a guest timer (`sleep`) is due.

import init, { GuestProcess, StepResult } from '../../opencpu/opencpu_wasm.js'
import type { FromWorker, ToWorker } from './protocol'

const BLOCKS_PER_SLICE = 20_000
/** How long the worker runs the guest before handling messages again. */
const SLICE_MS = 8
const STATS_INTERVAL_MS = 500

const post = (message: FromWorker, transfer: Array<Transferable> = []) =>
  self.postMessage(message, { transfer })

const ready = init()
const encoder = new TextEncoder()

let process: GuestProcess | null = null
let wakeUp: (() => void) | null = null

/** Lets queued messages (keystrokes) run, without `setTimeout`'s clamp of
 * 4 ms, which would cost more than a slice of compiled guest code. */
const yieldToMessages = () =>
  new Promise<void>((resolve) => {
    const channel = new MessageChannel()
    channel.port1.onmessage = () => resolve()
    channel.port2.postMessage(null)
  })

function waitForInput(timeoutMs?: number): Promise<void> {
  return new Promise((resolve) => {
    wakeUp = resolve
    if (timeoutMs !== undefined) setTimeout(resolve, timeoutMs)
  })
}

async function run(message: Extract<ToWorker, { type: 'run' }>) {
  await ready
  const onOutput = (fd: number, bytes: Uint8Array) =>
    post({ type: 'output', fd, bytes }, [bytes.buffer])
  const { source } = message
  const guest =
    source.kind === 'elf'
      ? new GuestProcess(
          new Uint8Array(source.elf),
          message.argv,
          message.envp,
          onOutput,
        )
      : GuestProcess.fromImage(
          new Uint8Array(source.image),
          source.path,
          source.cwd,
          message.argv,
          message.envp,
          onOutput,
        )
  guest.set_window_size(message.rows, message.cols)
  if (message.jit) guest.enable_jit()
  process = guest

  // Counters for the page's metrics panel, sampled between slices and
  // while the guest waits.
  const sample = () =>
    post({
      type: 'stats',
      stats: {
        time: performance.now(),
        instructions: guest.instructions_executed,
        blocks: guest.blocks_executed,
        syscalls: guest.syscalls_executed,
        translated: guest.blocks_translated,
        compiled: guest.blocks_compiled,
        processes: guest.process_count,
        threads: guest.thread_count,
        memoryUsed: guest.memory_used,
        memoryReserved: guest.memory_reserved,
      },
    })
  sample()
  const sampler = setInterval(sample, STATS_INTERVAL_MS)

  const start = performance.now()
  let waited = 0
  for (;;) {
    const until = performance.now() + SLICE_MS
    let status = guest.step(BLOCKS_PER_SLICE)
    while (status === StepResult.Running && performance.now() < until) {
      status = guest.step(BLOCKS_PER_SLICE)
    }
    if (status === StepResult.Exited) break
    if (status === StepResult.Blocked) {
      const since = performance.now()
      await waitForInput(guest.wait_ms)
      waited += performance.now() - since
    } else {
      await yieldToMessages()
    }
  }
  clearInterval(sampler)
  sample()
  post({
    type: 'exit',
    status: guest.exit_status ?? -1,
    description: guest.exit_description ?? '',
    blocks: guest.blocks_executed,
    // Time spent running, not waiting for the keyboard.
    milliseconds: performance.now() - start - waited,
  })
  process = null
  guest.free()
}

self.onmessage = (event: MessageEvent<ToWorker>) => {
  const message = event.data
  switch (message.type) {
    case 'run':
      run(message).catch((error) =>
        post({ type: 'error', message: String(error) }),
      )
      break
    case 'input':
      process?.push_input(encoder.encode(message.data))
      wakeUp?.()
      wakeUp = null
      break
    case 'resize':
      process?.set_window_size(message.rows, message.cols)
      break
  }
}
