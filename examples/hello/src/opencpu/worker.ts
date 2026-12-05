// Runs a RISC-V Linux program with OpenCPU, off the page's main thread:
// a static executable, or a whole file system from an image (a shell and
// the programs it starts), or a snapshot. Images are fetched in pieces as
// the guest opens files (see `image.ts`); while one is on its way the
// guest waits, and the worker with it. A shell's changes to its files are
// kept in this browser.
//
// The program runs in slices. Between slices the worker yields, so it keeps
// receiving messages from the page. When every process waits, the worker
// sleeps until an `input` message arrives, a guest timer (`sleep`) is due,
// or the network has something for it.
//
// The guest's network is a WebSocket to a Wisp proxy, opened when the
// guest first reaches outside. Its servers answer the browser: the page
// passes on requests for `port/N/` (from the Service Worker), which become
// connections into the guest.

import init, { GuestProcess, StepResult } from '../../opencpu/opencpu_wasm.js'
import { ResponseReader, encodeRequest } from './http'
import { loadFiles, saveFiles } from './files'
import { RemoteImage } from './image'
import type { FromWorker, HttpReply, ToWorker } from './protocol'

const BLOCKS_PER_SLICE = 20_000
/** How long the worker runs the guest before handling messages again. */
const SLICE_MS = 8
const STATS_INTERVAL_MS = 500
/** Saving the user's files waits this long after the last save. */
const SAVE_INTERVAL_MS = 1000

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

function wake() {
  wakeUp?.()
  wakeUp = null
}

// ---- The network ------------------------------------------------------

let networkUrl: string | undefined
let socket: WebSocket | null = null

/** Opens the WebSocket when the guest asks, and sends what it queued. */
function serviceNetwork(guest: GuestProcess) {
  if (networkUrl && !socket && guest.net_wants_link()) {
    const ws = new WebSocket(networkUrl, ['wisp-v2'])
    ws.binaryType = 'arraybuffer'
    socket = ws
    ws.onopen = () => {
      guest.net_link_opened()
      wake()
    }
    ws.onmessage = (event: MessageEvent<ArrayBuffer | string>) => {
      if (typeof event.data !== 'string')
        guest.net_receive(new Uint8Array(event.data))
      wake()
    }
    ws.onclose = () => {
      if (socket === ws) {
        socket = null
        guest.net_link_closed()
        wake()
      }
    }
  }
  const frames = guest.net_take_frames() as Array<Uint8Array>
  for (const frame of frames) socket?.send(frame as Uint8Array<ArrayBuffer>)
}

// ---- Browser requests for guest servers -------------------------------

type Exchange = {
  id: number
  method: string
  out: Uint8Array
  sent: number
  reader: ResponseReader
  reply: MessagePort
}

let exchanges: Array<Exchange> = []
const incoming: Array<Extract<ToWorker, { type: 'http' }>> = []
const readBuffer = new Uint8Array(64 * 1024)
let lastPorts = ''

function answer(reply: MessagePort, message: HttpReply) {
  reply.postMessage(
    message,
    'response' in message ? [message.response.body] : [],
  )
  reply.close()
}

/** Moves requests in and responses out; true if bytes moved, so the
 * guest has work. */
function serviceHttp(guest: GuestProcess): boolean {
  let progressed = false
  for (const { port, request, reply } of incoming.splice(0)) {
    const id = guest.inbound_connect(port)
    if (id < 0) {
      answer(reply, {
        status: 502,
        error: `Nothing listens on port ${port} in the guest.`,
      })
      continue
    }
    exchanges.push({
      id,
      method: request.method,
      out: encodeRequest(port, request),
      sent: 0,
      reader: new ResponseReader(),
      reply,
    })
    progressed = true
  }
  exchanges = exchanges.filter((x) => {
    if (x.sent < x.out.length) {
      const n = guest.inbound_write(x.id, x.out.subarray(x.sent))
      if (n > 0) {
        x.sent += n
        progressed = true
      }
    }
    for (;;) {
      const n = guest.inbound_read(x.id, readBuffer)
      if (n > 0) {
        x.reader.push(readBuffer.subarray(0, n))
        progressed = true
        continue
      }
      if (n === 0) x.reader.end()
      break
    }
    try {
      const response = x.reader.result(x.method)
      if (!response) return true
      answer(x.reply, { response })
    } catch (error) {
      answer(x.reply, { status: 502, error: String(error) })
    }
    guest.inbound_close(x.id)
    return false
  })
  // Tell the page which ports have servers, when that changes.
  const ports = Array.from(guest.listening_ports())
  if (ports.join() !== lastPorts) {
    lastPorts = ports.join()
    post({ type: 'ports', ports })
  }
  return progressed
}

async function run(message: Extract<ToWorker, { type: 'run' }>) {
  await ready
  const onOutput = (fd: number, bytes: Uint8Array) =>
    post({ type: 'output', fd, bytes }, [bytes.buffer])
  const { source } = message
  const opening = performance.now()
  let remote: RemoteImage | null = null
  let guest: GuestProcess | undefined
  if (source.kind === 'elf') {
    guest = new GuestProcess(
      new Uint8Array(source.elf),
      message.argv,
      message.envp,
      onOutput,
    )
  } else if (source.kind === 'snapshot' && !source.image) {
    guest = GuestProcess.fromSnapshot(new Uint8Array(source.snapshot), onOutput)
  } else if (source.kind === 'snapshot') {
    const [image, snapshot] = await Promise.all([
      RemoteImage.open(source.image!),
      GuestProcess.unpackSnapshot(new Uint8Array(source.snapshot)),
    ])
    remote = image
    const unpacked = performance.now()
    // Undefined until the pieces it has mapped or open are here.
    let tries = 0
    while (!(guest = remote.image.restore(snapshot, onOutput))) {
      tries++
      await remote.provideWanted()
    }
    console.info(
      `opencpu: snapshot unpacked in ${(unpacked - opening).toFixed(0)} ms, ` +
        `restored in ${(performance.now() - unpacked).toFixed(0)} ms ` +
        `(${tries + 1} tries)`,
    )
  } else {
    remote = await RemoteImage.open(source.url)
    const saved = source.persist ? await loadFiles(source.persist) : null
    if (saved) {
      try {
        remote.image.load_files(saved)
      } catch (error) {
        // Saved over another image (it was rebuilt): start afresh.
        console.warn('opencpu: saved files not used:', error)
      }
    }
    for (;;) {
      guest = GuestProcess.fromImage(
        remote.image,
        source.path,
        source.cwd,
        message.argv,
        message.envp,
        onOutput,
      )
      if (guest) break
      await remote.provideWanted()
    }
  }
  const persist = source.kind === 'image' ? source.persist : undefined
  if (remote) {
    const mb = (remote.fetched / 1e6).toFixed(2)
    const ms = (performance.now() - opening).toFixed(0)
    console.info(`opencpu: started in ${ms} ms, ${mb} MB of the image fetched`)
  }
  guest.set_window_size(message.rows, message.cols)
  if (message.jit) guest.enable_jit()
  if (message.network) {
    networkUrl = message.network
    guest.enable_network()
  }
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
        imageFetched: remote?.fetched ?? 0,
      },
    })
  sample()
  const sampler = setInterval(sample, STATS_INTERVAL_MS)

  // The user's files: saved when the guest waits for the keyboard and
  // they changed since the last save.
  let savedGeneration = guest.files_generation
  let lastSave = 0
  let saving = false
  const save = async () => {
    if (!persist || saving) return
    const generation = guest.files_generation
    if (generation === savedGeneration) return
    saving = true
    try {
      await saveFiles(persist, guest.save_files())
      savedGeneration = generation
      lastSave = performance.now()
    } catch (error) {
      console.warn('opencpu: files not saved:', error)
    } finally {
      saving = false
    }
  }

  // Pieces of the image the guest asked for, fetched while it waits.
  let fetching = false
  const serviceImage = () => {
    if (!remote || fetching) return
    fetching = true
    remote
      .provideWanted()
      .then((provided) => {
        fetching = false
        if (provided) wake()
      })
      .catch((error) => post({ type: 'error', message: String(error) }))
  }

  const start = performance.now()
  let waited = 0
  for (;;) {
    const until = performance.now() + SLICE_MS
    let status = guest.step(BLOCKS_PER_SLICE)
    while (status === StepResult.Running && performance.now() < until) {
      status = guest.step(BLOCKS_PER_SLICE)
    }
    if (status === StepResult.Exited) break
    serviceImage()
    serviceNetwork(guest)
    const progressed = serviceHttp(guest)
    if (status === StepResult.Blocked && !progressed) {
      if (
        guest.waiting_for_input &&
        performance.now() - lastSave > SAVE_INTERVAL_MS
      ) {
        await save()
      }
      const since = performance.now()
      await waitForInput(guest.wait_ms)
      waited += performance.now() - since
    } else {
      await yieldToMessages()
    }
  }
  await save()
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
  socket?.close()
  for (const x of exchanges)
    answer(x.reply, { status: 502, error: 'The guest exited.' })
  exchanges = []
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
      wake()
      break
    case 'http':
      incoming.push(message)
      wake()
      break
    case 'resize':
      process?.set_window_size(message.rows, message.cols)
      break
  }
}
