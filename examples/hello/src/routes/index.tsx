import { createFileRoute } from '@tanstack/react-router'
import {
  Activity,
  ArrowUpRight,
  Code,
  Eraser,
  Keyboard,
  Maximize2,
  Minimize2,
  RotateCcw,
  Sparkles,
  Square,
  SquareTerminal,
  Upload,
} from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { LucideIcon } from 'lucide-react'
import { HISTORY, MetricsPanel } from '../components/MetricsPanel'
import { Terminal } from '../components/Terminal'
import type { TerminalHandle } from '../components/Terminal'
import { removeFiles } from '../opencpu/files'
import {
  announce,
  portUrl,
  registerServiceWorker,
  servePorts,
} from '../opencpu/ports'
import { runProgram } from '../opencpu/run'
import type { RunResult, RunningProgram, Source, Stats } from '../opencpu/run'

export const Route = createFileRoute('/')({ component: Playground })

const DIM = '\x1b[2m'
const GREEN = '\x1b[32m'
const RED = '\x1b[31m'
const RESET = '\x1b[0m'

const REPOSITORY = 'https://github.com/atlanticsh/OpenCPU'

/**
 * The Wisp proxy the guest's network goes through: `bun run proxy` on this
 * machine in development, the one beside the deployed page otherwise.
 * `?wisp=URL` picks another, `?wisp=off` leaves the guest offline.
 */
function networkUrl(): string | undefined {
  const asked = new URLSearchParams(location.search).get('wisp')
  if (asked === 'off') return undefined
  if (asked) return asked
  if (import.meta.env.DEV) return 'ws://localhost:8790/'
  const scheme = location.protocol === 'https:' ? 'wss' : 'ws'
  return `${scheme}://${location.host}/opencpu/wisp`
}

type Program = {
  label: string
  icon: LucideIcon
  /** In `public/` (built by `bun run wasm` and `bun run image`), relative
   * to the app's base URL. */
  file: string
  /** For an image (`opencpu image`): the program to start in it, and
   * where. */
  image?: { path: string; cwd: string; argv0: string }
  /** Keep the user's changes to the image's files in this browser, under
   * this name. */
  persist?: string
  /** A snapshot (`opencpu snapshot`) to go on from, made over the image
   * in this file of `public/` if any. */
  snapshot?: { image?: string }
  args: Array<string>
  title: string
}

const PROGRAMS = {
  shell: {
    label: 'shell',
    icon: SquareTerminal,
    file: 'busybox.img',
    image: { path: '/bin/sh', cwd: '/home/guest', argv0: '-sh' },
    persist: 'shell',
    args: [],
    title: 'guest@opencpu: ~',
  },
  python: {
    label: 'python',
    icon: Code,
    // Built by `bun run snapshot:python`: Python 3 from Alpine, saved at
    // its prompt with json, ssl and sqlite3 imported, over its image (the
    // snapshot holds the memory; files come from the image as needed).
    file: 'python.snap',
    snapshot: { image: 'python.img' },
    args: [],
    title: 'python3',
  },
  hello: {
    label: 'hello',
    icon: Sparkles,
    file: 'hello.elf',
    args: ['a', 'b'],
    title: 'hello',
  },
  interact: {
    label: 'interact',
    icon: Keyboard,
    file: 'interact.elf',
    args: [],
    title: 'interact',
  },
} satisfies Record<string, Program>
type ProgramName = keyof typeof PROGRAMS

const ENV = [
  'TERM=xterm-256color',
  'USER=guest',
  'LOGNAME=guest',
  'SHELL=/bin/sh',
]

/** What runs in the window: a built-in program, or an uploaded ELF. */
type Selection =
  { kind: 'builtin'; name: ProgramName } | { kind: 'upload'; file: File }

function Playground() {
  const terminal = useRef<TerminalHandle>(null)
  const running = useRef<RunningProgram | null>(null)
  const lastRun = useRef<Selection>({ kind: 'builtin', name: 'shell' })
  const upload = useRef<HTMLInputElement>(null)
  const [selection, setSelection] = useState<Selection>(lastRun.current)
  const [state, setState] = useState<'idle' | 'running' | 'exited'>('idle')
  const [result, setResult] = useState<RunResult | null>(null)
  const [expanded, setExpanded] = useState(false)
  const [showMetrics, setShowMetrics] = useState(true)
  const [samples, setSamples] = useState<Array<Stats>>([])
  const [ports, setPorts] = useState<Array<number>>([])
  const runId = useRef(0)

  useEffect(() => registerServiceWorker(), [])

  const title =
    selection.kind === 'upload'
      ? selection.file.name
      : PROGRAMS[selection.name].title

  async function start(next: Selection) {
    const term = terminal.current
    if (!term) return
    running.current?.stop()
    running.current = null
    lastRun.current = next
    setSelection(next)
    setResult(null)
    setSamples([])
    setPorts([])
    servePorts(null)
    const id = ++runId.current
    setState('running')
    term.clear()
    term.focus()
    try {
      let source: Source
      let argv: Array<string>
      let envp: Array<string>
      if (next.kind === 'upload') {
        source = { kind: 'elf', elf: await next.file.arrayBuffer() }
        argv = [next.file.name]
        envp = ['HOME=/', ...ENV]
        term.write(`${GREEN}$${RESET} opencpu run ${argv.join(' ')}\r\n`)
      } else {
        const program: Program = PROGRAMS[next.name]
        const url = (file: string) => import.meta.env.BASE_URL + file
        if (program.image) {
          // Fetched by the worker, in pieces.
          const { path, cwd, argv0 } = program.image
          source = {
            kind: 'image',
            url: url(program.file),
            path,
            cwd,
            persist: program.persist,
          }
          argv = [argv0]
          envp = ['HOME=/home/guest', ...ENV]
        } else {
          const response = await fetch(url(program.file))
          if (!response.ok) {
            throw new Error(`${program.file}: ${response.status}`)
          }
          const bytes = await response.arrayBuffer()
          if (program.snapshot) {
            const { image } = program.snapshot
            source = {
              kind: 'snapshot',
              snapshot: bytes,
              image: image && url(image),
            }
            argv = []
            envp = []
          } else {
            source = { kind: 'elf', elf: bytes }
            argv = [next.name, ...program.args]
            envp = ['HOME=/', ...ENV]
            term.write(`${GREEN}$${RESET} opencpu run ${argv.join(' ')}\r\n`)
          }
        }
      }
      // A single program's stderr shows in red. A shell writes its prompt
      // and line editing to stderr, so there it stays as is.
      const red = (fd: number) => fd === 2 && source.kind === 'elf'
      const started = runProgram(
        source,
        argv,
        envp,
        term.size(),
        (fd, out) =>
          term.write(
            red(fd) ? `${RED}${new TextDecoder().decode(out)}${RESET}` : out,
          ),
        (stats) => {
          // Only the run on screen: a stopped one may still send a last
          // sample.
          if (runId.current !== id) return
          setSamples((all) => [...all, stats].slice(-(HISTORY + 1)))
        },
        {
          network: networkUrl(),
          onPorts: (open) => {
            if (runId.current !== id) return
            setPorts(open)
            announce(open)
          },
        },
      )
      running.current = started
      servePorts(started)
      const exit = await started.done
      if (running.current !== started) return // replaced by another run
      running.current = null
      servePorts(null)
      setPorts([])
      setResult(exit)
      setState('exited')
      const what = exit.type === 'exit' ? exit.description : 'stopped'
      term.write(`\r\n${DIM}[${what}] Press Enter to run it again.${RESET}\r\n`)
    } catch (error) {
      running.current = null
      setState('exited')
      term.write(`${RED}opencpu: ${String(error)}${RESET}\r\n`)
    }
  }

  function onData(data: string) {
    if (running.current) {
      running.current.input(data)
    } else if (state === 'exited' && data === '\r') {
      void start(lastRun.current)
    }
  }

  const active = (name: ProgramName) =>
    selection.kind === 'builtin' && selection.name === name

  /** Where the running program keeps its files, if it does. */
  const persisted: string | undefined =
    selection.kind === 'builtin'
      ? (PROGRAMS[selection.name] as Program).persist
      : undefined

  /** Forgets the program's saved files and starts it on the image's. */
  async function resetFiles(key: string) {
    running.current?.stop()
    running.current = null
    await removeFiles(key)
    void start(lastRun.current)
  }

  return (
    <main className="relative flex h-dvh min-h-[36rem] flex-col overflow-hidden bg-black text-[#f7f6f7]">
      <div aria-hidden className="dots pointer-events-none absolute inset-0" />
      <div
        aria-hidden
        className="pointer-events-none absolute top-1/3 left-1/2 h-[28rem] w-[56rem] -translate-x-1/2 -translate-y-1/2 rounded-full bg-[#2c7fff]/10 blur-[120px]"
      />

      <header className="relative z-10 flex items-center justify-between px-5 py-4 sm:px-8">
        <div className="flex items-center gap-3">
          <a
            href="https://atlantic.sh/opencpu"
            aria-label="Atlantic: OpenCPU"
            className="inline-flex items-center gap-2.5"
          >
            <img
              src={`${import.meta.env.BASE_URL}brand-mark.png`}
              width={28}
              height={28}
              alt=""
              className="size-7 rounded-md bg-black/80"
            />
            <span className="text-lg leading-none font-medium tracking-[-0.055em]">
              atlantic
            </span>
          </a>
          <span className="text-line-strong">/</span>
          <span className="text-sm font-medium tracking-tight">OpenCPU</span>
          <span className="eyebrow hidden rounded-md border border-line px-1.5 py-0.5 text-muted sm:inline">
            playground
          </span>
        </div>
        <a
          href={REPOSITORY}
          className="inline-flex h-8 items-center gap-1.5 rounded-lg bg-[#f7f6f7] px-3 text-sm font-medium text-black transition-colors hover:bg-white"
        >
          GitHub
          <ArrowUpRight className="size-3.5" aria-hidden />
        </a>
      </header>

      <section className="relative z-10 flex min-h-0 flex-1 flex-col items-center justify-center px-3 pt-2 pb-28 sm:px-6 sm:pt-4">
        <div
          className={`flex max-h-[46rem] min-h-[20rem] w-full flex-1 gap-4 ${
            showMetrics ? 'max-w-5xl lg:max-w-7xl' : 'max-w-5xl'
          }`}
        >
          <div
            className={
              expanded
                ? 'fixed inset-x-2 top-2 bottom-24 z-40 flex flex-col sm:inset-x-4 sm:top-4'
                : 'flex min-w-0 flex-1 flex-col'
            }
          >
            <div className="flex h-full flex-col overflow-hidden rounded-2xl border border-line bg-surface/85 shadow-[0_40px_120px_-30px_rgba(0,0,0,0.9)] ring-1 ring-white/[0.03] backdrop-blur-xl">
              <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3.5">
                <SquareTerminal className="size-4 text-muted" aria-hidden />
                <span className="truncate font-mono text-[13px] text-[#c6c6c6]">
                  {title}
                </span>
                <StatusPill state={state} result={result} />
                {ports.map((port) => (
                  <a
                    key={port}
                    href={portUrl(port)}
                    target="_blank"
                    rel="noreferrer"
                    title={`Open the guest server on port ${port} in a new tab`}
                    className="inline-flex h-6 shrink-0 items-center gap-1 rounded-md border border-line px-1.5 font-mono text-[11px] text-[#c6c6c6] transition-colors hover:border-line-strong hover:text-[#f7f6f7]"
                  >
                    :{port}
                    <ArrowUpRight className="size-3" aria-hidden />
                  </a>
                ))}
                <div className="ml-auto flex items-center gap-0.5">
                  <WindowButton
                    label={showMetrics ? 'Hide metrics' : 'Show metrics'}
                    icon={Activity}
                    className="hidden lg:grid"
                    pressed={showMetrics}
                    onClick={() => setShowMetrics(!showMetrics)}
                  />
                  <WindowButton
                    label="Restart"
                    icon={RotateCcw}
                    onClick={() => void start(lastRun.current)}
                  />
                  {persisted && (
                    <WindowButton
                      label="Reset files (they are kept in this browser)"
                      icon={Eraser}
                      onClick={() => void resetFiles(persisted)}
                    />
                  )}
                  <WindowButton
                    label={expanded ? 'Exit full screen' : 'Full screen'}
                    icon={expanded ? Minimize2 : Maximize2}
                    onClick={() => {
                      setExpanded(!expanded)
                      terminal.current?.focus()
                    }}
                  />
                  <WindowButton
                    label="Stop"
                    icon={Square}
                    disabled={state !== 'running'}
                    onClick={() => running.current?.stop()}
                  />
                </div>
              </div>
              <div className="min-h-0 flex-1 px-3.5 pt-3 pb-1">
                <Terminal
                  ref={terminal}
                  onData={onData}
                  onResize={(rows, cols) => running.current?.resize(rows, cols)}
                  onReady={() => void start(lastRun.current)}
                />
              </div>
            </div>
          </div>
          {showMetrics && !expanded && (
            <div className="hidden w-72 shrink-0 lg:flex">
              <MetricsPanel samples={samples} running={state === 'running'} />
            </div>
          )}
        </div>

        <footer className="mt-4 max-w-3xl shrink-0 text-center text-xs leading-relaxed text-muted">
          OpenCPU is free software:{' '}
          <a className="underline hover:text-[#f7f6f7]" href={REPOSITORY}>
            source code
          </a>{' '}
          (WebAssembly runtime: AGPL-3.0; translation core: Apache-2.0). The
          shell image contains{' '}
          <a
            className="underline hover:text-[#f7f6f7]"
            href="https://busybox.net"
          >
            BusyBox
          </a>{' '}
          1.37.0, unmodified, from Alpine Linux&apos;s busybox-static 1.37.0-r32
          package, under the GPL-2.0:{' '}
          <a
            className="underline hover:text-[#f7f6f7]"
            href="https://busybox.net/downloads/busybox-1.37.0.tar.bz2"
          >
            BusyBox source
          </a>{' '}
          and{' '}
          <a
            className="underline hover:text-[#f7f6f7]"
            href="https://gitlab.alpinelinux.org/alpine/aports/-/tree/master/main/busybox"
          >
            Alpine&apos;s build recipe
          </a>
          .
        </footer>
      </section>

      <nav
        aria-label="Programs"
        className="fixed bottom-5 left-1/2 z-50 flex -translate-x-1/2 items-end gap-1 rounded-2xl border border-line bg-surface/80 p-1.5 shadow-[0_20px_60px_-15px_rgba(0,0,0,0.9)] backdrop-blur-xl"
      >
        {(Object.keys(PROGRAMS) as Array<ProgramName>).map((name) => (
          <DockItem
            key={name}
            label={PROGRAMS[name].label}
            icon={PROGRAMS[name].icon}
            active={active(name)}
            onClick={() => void start({ kind: 'builtin', name })}
          />
        ))}
        <span aria-hidden className="mx-1 mb-3 h-8 w-px bg-line" />
        <DockItem
          label="your ELF"
          icon={Upload}
          active={selection.kind === 'upload'}
          onClick={() => upload.current?.click()}
        />
        <input
          ref={upload}
          type="file"
          className="hidden"
          onChange={(e) => {
            const file = e.target.files?.[0]
            e.target.value = ''
            if (file) void start({ kind: 'upload', file })
          }}
        />
      </nav>
    </main>
  )
}

function StatusPill({
  state,
  result,
}: {
  state: 'idle' | 'running' | 'exited'
  result: RunResult | null
}) {
  if (state === 'idle') return null
  if (state === 'running') {
    return (
      <span className="ml-1 inline-flex items-center gap-1.5 rounded-full border border-line px-2 py-0.5 font-mono text-[11px] text-muted">
        <span className="size-1.5 animate-pulse rounded-full bg-[#54d36f]" />
        running
      </span>
    )
  }
  const text =
    result?.type === 'exit'
      ? `exit ${result.status} · ${result.blocks.toLocaleString()} blocks · ${result.milliseconds.toFixed(0)} ms`
      : 'stopped'
  return (
    <span className="ml-1 hidden items-center gap-1.5 rounded-full border border-line px-2 py-0.5 font-mono text-[11px] text-muted sm:inline-flex">
      <span className="size-1.5 rounded-full bg-[#676768]" />
      {text}
    </span>
  )
}

function WindowButton({
  label,
  icon: Icon,
  onClick,
  disabled,
  pressed,
  className = 'grid',
}: {
  label: string
  icon: LucideIcon
  onClick: () => void
  disabled?: boolean
  pressed?: boolean
  className?: string
}) {
  return (
    <button
      type="button"
      title={label}
      aria-label={label}
      disabled={disabled}
      aria-pressed={pressed}
      onClick={onClick}
      className={`${className} size-7 place-items-center rounded-md transition-colors hover:bg-white/[0.06] hover:text-[#f7f6f7] disabled:pointer-events-none disabled:opacity-30 ${
        pressed ? 'text-[#f7f6f7]' : 'text-muted'
      }`}
    >
      <Icon className="size-3.5" aria-hidden />
    </button>
  )
}

function DockItem({
  label,
  icon: Icon,
  active,
  onClick,
}: {
  label: string
  icon: LucideIcon
  active: boolean
  onClick: () => void
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-pressed={active}
      className={`group relative flex w-16 flex-col items-center gap-1 rounded-xl px-1 pt-2 pb-1.5 transition-colors duration-200 sm:w-[4.5rem] ${
        active
          ? 'bg-white/[0.07] text-[#f7f6f7]'
          : 'text-muted hover:bg-white/[0.04] hover:text-[#f7f6f7]'
      }`}
    >
      <Icon
        className="ease-out-expo size-5 transition-transform duration-300 group-hover:-translate-y-0.5"
        aria-hidden
      />
      <span className="font-mono text-[11px]">{label}</span>
      <span
        aria-hidden
        className={`absolute -bottom-1 size-1 rounded-full bg-brand transition-opacity ${
          active ? 'opacity-100' : 'opacity-0'
        }`}
      />
    </button>
  )
}
