import { createFileRoute } from '@tanstack/react-router'
import { useRef, useState } from 'react'
import { Terminal } from '../components/Terminal'
import type { TerminalHandle } from '../components/Terminal'
import { runProgram } from '../opencpu/run'
import type { RunResult, RunningProgram } from '../opencpu/run'

export const Route = createFileRoute('/')({ component: Home })

const GREEN = '\x1b[32m'
const RED = '\x1b[31m'
const DIM = '\x1b[2m'
const RESET = '\x1b[0m'

/** Programs served from `public/`, built by `bun run wasm`. */
const PROGRAMS = {
  hello: {
    file: '/hello.elf',
    args: 'a b',
    about: 'stdio, malloc, strings and 64-bit arithmetic',
  },
  interact: {
    file: '/interact.elf',
    args: '',
    about:
      'type a line (Backspace and Ctrl-U edit it, Ctrl-C interrupts), then single keys; q quits',
  },
} as const
type ProgramName = keyof typeof PROGRAMS

function Home() {
  const terminal = useRef<TerminalHandle>(null)
  const running = useRef<RunningProgram | null>(null)
  const [program, setProgram] = useState<ProgramName>('interact')
  const [args, setArgs] = useState<string>(PROGRAMS.interact.args)
  const [busy, setBusy] = useState(false)
  const [result, setResult] = useState<RunResult | null>(null)
  const [upload, setUpload] = useState<File | null>(null)

  function choose(name: ProgramName) {
    setProgram(name)
    setArgs(PROGRAMS[name].args)
    setUpload(null)
  }

  async function run() {
    const term = terminal.current
    if (!term || busy) return
    setBusy(true)
    setResult(null)
    const name = upload?.name ?? program
    try {
      const elf = upload
        ? await upload.arrayBuffer()
        : await (await fetch(PROGRAMS[program].file)).arrayBuffer()
      const argv = [name, ...args.split(' ').filter(Boolean)]
      term.write(`${GREEN}$${RESET} opencpu run ${argv.join(' ')}\r\n`)
      term.focus()
      const started = runProgram(elf, argv, term.size(), (fd, bytes) =>
        term.write(
          fd === 2 ? `${RED}${new TextDecoder().decode(bytes)}${RESET}` : bytes,
        ),
      )
      running.current = started
      const exit = await started.done
      term.write(`${DIM}[${exit.description}]${RESET}\r\n\r\n`)
      setResult(exit)
    } catch (error) {
      term.write(`${RED}opencpu: ${String(error)}${RESET}\r\n\r\n`)
    } finally {
      running.current = null
      setBusy(false)
    }
  }

  return (
    <main className="min-h-screen bg-[#0b1020] text-[#d7dce6]">
      <div className="mx-auto flex max-w-4xl flex-col gap-6 p-8">
        <header>
          <p className="text-sm tracking-[0.2em] text-[#7aa2ff] uppercase">
            OpenCPU · hello
          </p>
          <h1 className="mt-2 text-3xl font-bold text-white">
            RISC-V Linux programs, running in your browser
          </h1>
          <p className="mt-3 text-[#8b95ad]">
            These are C programs compiled for RISC-V and linked against musl.
            OpenCPU, compiled to WebAssembly, decodes their machine code, lifts
            it to its IR and interprets it in a Web Worker, answering their
            Linux system calls itself, terminal included. No server involved.
          </p>
        </header>

        <div className="flex flex-wrap items-center gap-4">
          <div className="flex overflow-hidden rounded border border-[#26304a]">
            {(Object.keys(PROGRAMS) as Array<ProgramName>).map((name) => (
              <button
                key={name}
                onClick={() => choose(name)}
                disabled={busy}
                className={`px-3 py-1 font-mono text-sm ${
                  program === name && !upload
                    ? 'bg-[#26304a] text-white'
                    : 'text-[#8b95ad]'
                }`}
              >
                {name}
              </button>
            ))}
          </div>
          <label className="flex items-center gap-2 text-sm">
            Arguments
            <input
              value={args}
              onChange={(e) => setArgs(e.target.value)}
              className="w-32 rounded border border-[#26304a] bg-[#0f1420] px-2 py-1 font-mono"
            />
          </label>
          <label className="flex items-center gap-2 text-sm text-[#8b95ad]">
            or your own static RV64 ELF
            <input
              type="file"
              onChange={(e) => setUpload(e.target.files?.[0] ?? null)}
              className="text-xs"
            />
          </label>
          <button
            onClick={run}
            disabled={busy}
            className="rounded bg-[#7ee787] px-4 py-1.5 font-semibold text-[#0b1020] disabled:opacity-50"
          >
            {busy ? 'Running…' : `Run ${upload?.name ?? program}`}
          </button>
        </div>

        {!upload && (
          <p className="-mt-3 text-sm text-[#8b95ad]">
            <code>{program}</code>: {PROGRAMS[program].about}
          </p>
        )}

        <div className="h-96 overflow-hidden rounded-lg border border-[#26304a] bg-[#0f1420] p-3">
          <Terminal
            ref={terminal}
            onData={(data) => running.current?.input(data)}
            onResize={(rows, cols) => running.current?.resize(rows, cols)}
          />
        </div>

        {result && (
          <p className="text-sm text-[#8b95ad]">
            {result.description} · {result.blocks.toLocaleString()} blocks
            interpreted in {result.milliseconds.toFixed(1)} ms (not counting
            time waiting for the keyboard)
          </p>
        )}
      </div>
    </main>
  )
}
