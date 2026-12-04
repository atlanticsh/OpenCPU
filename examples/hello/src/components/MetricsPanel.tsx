import { Activity } from 'lucide-react'
import { useState } from 'react'
import type { Stats } from '../opencpu/run'

/** Samples kept for the sparkline: 30 s at one every 500 ms. */
export const HISTORY = 60

const compact = new Intl.NumberFormat('en', {
  notation: 'compact',
  maximumFractionDigits: 1,
})
const whole = new Intl.NumberFormat('en')

function bytes(n: number): string {
  if (n >= 2 ** 30) return `${(n / 2 ** 30).toFixed(1)} GiB`
  if (n >= 2 ** 20) return `${(n / 2 ** 20).toFixed(1)} MiB`
  return `${Math.round(n / 2 ** 10)} KiB`
}

/** Per-second rate of `key` between two samples. */
function rate(a: Stats, b: Stats, key: 'instructions' | 'syscalls'): number {
  const seconds = (b.time - a.time) / 1000
  return seconds > 0 ? Math.max(0, (b[key] - a[key]) / seconds) : 0
}

/**
 * Live counters of the guest, from the worker that runs it: speed, its
 * processes and threads, system calls, translated and compiled blocks and
 * memory.
 */
export function MetricsPanel({
  samples,
  running,
}: {
  samples: Array<Stats>
  running: boolean
}) {
  const last = samples.at(-1)
  const previous = samples.at(-2)
  const speeds = samples.slice(1).map((s, i) => ({
    time: s.time,
    value: rate(samples[i], s, 'instructions'),
  }))
  const speed = last && previous ? rate(previous, last, 'instructions') : 0
  const syscalls = last && previous ? rate(previous, last, 'syscalls') : 0

  return (
    <aside
      aria-label="Metrics"
      className="flex h-full w-full flex-col overflow-hidden rounded-2xl border border-line bg-surface/85 shadow-[0_40px_120px_-30px_rgba(0,0,0,0.9)] ring-1 ring-white/[0.03] backdrop-blur-xl"
    >
      <div className="flex h-11 shrink-0 items-center gap-2 border-b border-line px-3.5">
        <Activity className="size-4 text-muted" aria-hidden />
        <span className="font-mono text-[13px] text-[#c6c6c6]">metrics</span>
        <span
          className={`ml-auto size-1.5 rounded-full ${
            running ? 'animate-pulse bg-[#54d36f]' : 'bg-[#676768]'
          }`}
          aria-label={running ? 'live' : 'stopped'}
        />
      </div>

      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
        <section>
          <h3 className="eyebrow text-muted">Instructions / second</h3>
          <p className="mt-1 font-mono text-3xl tracking-tight tabular-nums">
            {compact.format(speed)}
          </p>
          <Sparkline points={speeds} />
          <p className="mt-1.5 flex justify-between font-mono text-[11px] text-[#676768]">
            <span>30 s ago</span>
            <span>now</span>
          </p>
        </section>

        <dl className="grid grid-cols-2 gap-2">
          <Tile
            label="Processes"
            value={last ? whole.format(last.processes) : '–'}
          />
          <Tile
            label="Threads"
            value={last ? whole.format(last.threads) : '–'}
          />
          <Tile label="Syscalls / s" value={compact.format(syscalls)} />
          <Tile
            label="Blocks translated"
            value={last ? compact.format(last.translated) : '–'}
          />
          <Tile
            label="Memory in use"
            value={last ? bytes(last.memoryUsed) : '–'}
          />
          <Tile
            label="Reserved"
            value={last ? bytes(last.memoryReserved) : '–'}
          />
          <Tile
            label="Compiled to Wasm"
            value={last ? compact.format(last.compiled) : '–'}
          />
          <Tile
            label="Instructions run"
            value={last ? compact.format(last.instructions) : '–'}
          />
        </dl>

        <p className="mt-auto text-xs leading-relaxed text-muted">
          Counted inside the WebAssembly worker that runs the guest. Blocks
          are interpreted at first; hot ones are compiled to WebAssembly and
          run by the browser's own engine.
        </p>
      </div>
    </aside>
  )
}

function Tile({
  label,
  value,
  wide,
}: {
  label: string
  value: string
  wide?: boolean
}) {
  return (
    <div
      className={`rounded-xl border border-line bg-white/[0.02] px-3 py-2.5 ${
        wide ? 'col-span-2' : ''
      }`}
    >
      <dt className="text-[11px] text-muted">{label}</dt>
      <dd className="mt-0.5 font-mono text-base tabular-nums">{value}</dd>
    </div>
  )
}

const WIDTH = 240
const HEIGHT = 56

/** The speed over the last 30 s, with a hover readout. */
function Sparkline({
  points,
}: {
  points: Array<{ time: number; value: number }>
}) {
  const [hover, setHover] = useState<number | null>(null)
  if (points.length < 2) {
    return (
      <div className="mt-3 h-14 rounded-md border border-dashed border-line" />
    )
  }
  const max = Math.max(...points.map((p) => p.value), 1)
  // Newest at the right edge; older samples fill toward the left.
  const step = WIDTH / (HISTORY - 1)
  const x = (i: number) => WIDTH - (points.length - 1 - i) * step
  const y = (v: number) => HEIGHT - 2 - (v / max) * (HEIGHT - 6)
  const line = points.map(
    (p, i) => `${x(i).toFixed(1)},${y(p.value).toFixed(1)}`,
  )
  const area = `${x(0).toFixed(1)},${HEIGHT} ${line.join(' ')} ${WIDTH},${HEIGHT}`
  const now = points[points.length - 1].time
  const shown = hover === null ? null : points[hover]

  return (
    <div className="relative mt-3">
      <svg
        viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
        preserveAspectRatio="none"
        className="h-14 w-full overflow-visible"
        role="img"
        aria-label={`Instructions per second over the last 30 seconds, up to ${compact.format(max)}`}
        onMouseLeave={() => setHover(null)}
        onMouseMove={(e) => {
          const box = e.currentTarget.getBoundingClientRect()
          const at = ((e.clientX - box.left) / box.width) * WIDTH
          const i = Math.round(points.length - 1 - (WIDTH - at) / step)
          setHover(Math.min(points.length - 1, Math.max(0, i)))
        }}
      >
        <line
          x1="0"
          x2={WIDTH}
          y1={HEIGHT - 0.5}
          y2={HEIGHT - 0.5}
          stroke="#232323"
          vectorEffect="non-scaling-stroke"
        />
        <polygon points={area} fill="#4e94ff" fillOpacity="0.12" />
        <polyline
          points={line.join(' ')}
          fill="none"
          stroke="#4e94ff"
          strokeWidth="2"
          strokeLinejoin="round"
          strokeLinecap="round"
          vectorEffect="non-scaling-stroke"
        />
        {hover !== null && (
          <line
            x1={x(hover)}
            x2={x(hover)}
            y1="0"
            y2={HEIGHT}
            stroke="#676768"
            strokeDasharray="2 2"
            vectorEffect="non-scaling-stroke"
          />
        )}
      </svg>
      {shown && hover !== null && (
        <div
          className="pointer-events-none absolute -top-9 rounded-md border border-line bg-black/90 px-2 py-1 font-mono text-[11px] whitespace-nowrap text-[#e7e7e8]"
          style={{
            left: `${(x(hover) / WIDTH) * 100}%`,
            // Kept inside the panel near its edges.
            transform: `translateX(${
              x(hover) > WIDTH * 0.7
                ? '-100%'
                : x(hover) < WIDTH * 0.3
                  ? '0'
                  : '-50%'
            })`,
          }}
        >
          {compact.format(shown.value)}/s ·{' '}
          {((now - shown.time) / 1000).toFixed(1)} s ago
        </div>
      )}
    </div>
  )
}
