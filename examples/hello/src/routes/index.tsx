import { createFileRoute } from '@tanstack/react-router'
import { useRef, useState } from 'react'
import { Terminal } from '../components/Terminal'
import type { TerminalHandle } from '../components/Terminal'
import { runProgram } from '../opencpu/run'
import type { RunResult } from '../opencpu/run'

export const Route = createFileRoute('/')({ component: Home })

const GREEN = '\x1b[32m'
const RED = '\x1b[31m'
const DIM = '\x1b[2m'
const RESET = '\x1b[0m'

function Home() {
  const terminal = useRef<TerminalHandle>(null)
  const [args, setArgs] = useState('a b')
  const [running, setRunning] = useState(false)
  const [result, setResult] = useState<RunResult | null>(null)
  const [upload, setUpload] = useState<File | null>(null)

  async function run() {
    const term = terminal.current
    if (!term || running) return
    setRunning(true)
    setResult(null)
    const name = upload?.name ?? 'hello'
    try {
      const elf = upload
        ? await upload.arrayBuffer()
        : await (await fetch('/hello.elf')).arrayBuffer()
      const argv = [name, ...args.split(' ').filter(Boolean)]
      term.write(`${GREEN}$${RESET} opencpu run ${argv.join(' ')}\n`)
      const exit = await runProgram(elf, argv, (fd, bytes) =>
        term.write(
          fd === 2 ? `${RED}${new TextDecoder().decode(bytes)}${RESET}` : bytes,
        ),
      )
      term.write(`${DIM}[${exit.description}]${RESET}\n\n`)
      setResult(exit)
    } catch (error) {
      term.write(`${RED}opencpu: ${String(error)}${RESET}\n\n`)
    } finally {
      setRunning(false)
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
            A RISC-V Linux program, running in your browser
          </h1>
          <p className="mt-3 text-[#8b95ad]">
            <code>hello</code> is a C program compiled for RISC-V and linked
            against musl. OpenCPU, compiled to WebAssembly, decodes its machine
            code, lifts it to its IR and interprets it in a Web Worker,
            answering its Linux system calls itself. No server involved.
          </p>
        </header>

        <div className="flex flex-wrap items-center gap-4">
          <label className="flex items-center gap-2 text-sm">
            Arguments
            <input
              value={args}
              onChange={(e) => setArgs(e.target.value)}
              className="rounded border border-[#26304a] bg-[#0f1420] px-2 py-1 font-mono"
            />
          </label>
          <label className="flex items-center gap-2 text-sm text-[#8b95ad]">
            Your own static RV64 ELF
            <input
              type="file"
              onChange={(e) => setUpload(e.target.files?.[0] ?? null)}
              className="text-xs"
            />
          </label>
          <button
            onClick={run}
            disabled={running}
            className="rounded bg-[#7ee787] px-4 py-1.5 font-semibold text-[#0b1020] disabled:opacity-50"
          >
            {running ? 'Running…' : `Run ${upload?.name ?? 'hello'}`}
          </button>
        </div>

        <div className="h-96 overflow-hidden rounded-lg border border-[#26304a] bg-[#0f1420] p-3">
          <Terminal ref={terminal} />
        </div>

        {result && (
          <p className="text-sm text-[#8b95ad]">
            {result.description} · {result.blocks.toLocaleString()} blocks
            interpreted in {result.milliseconds.toFixed(1)} ms
          </p>
        )}
      </div>
    </main>
  )
}
