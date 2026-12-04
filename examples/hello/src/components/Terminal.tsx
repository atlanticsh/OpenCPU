import { useEffect, useImperativeHandle, useRef } from 'react'
import { Terminal as XTerm } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'

export type TerminalHandle = {
  write: (data: string | Uint8Array) => void
  clear: () => void
  focus: () => void
  size: () => { rows: number; cols: number }
}

type Props = {
  ref: React.Ref<TerminalHandle>
  /** Keystrokes typed into the terminal, as the terminal emulator sends them. */
  onData?: (data: string) => void
  onResize?: (rows: number, cols: number) => void
  /** Called once the terminal is open and sized. */
  onReady?: () => void
}

const FONT = '"Geist Mono Variable", ui-monospace, monospace'

/** ANSI colors in Atlantic's dark palette. */
const THEME = {
  background: 'rgba(0, 0, 0, 0)',
  foreground: '#e7e7e8',
  cursor: '#f7f6f7',
  cursorAccent: '#0b0b0b',
  selectionBackground: 'rgba(78, 148, 255, 0.35)',
  black: '#2f2f2f',
  red: '#ff5e59',
  green: '#54d36f',
  yellow: '#efb000',
  blue: '#4e94ff',
  magenta: '#c084fc',
  cyan: '#5cc8e0',
  white: '#d9d8d9',
  brightBlack: '#676768',
  brightRed: '#ff837a',
  brightGreen: '#91e19c',
  brightYellow: '#f5c86f',
  brightBlue: '#90bdff',
  brightMagenta: '#d8b4fe',
  brightCyan: '#a5e6f3',
  brightWhite: '#f7f6f7',
}

/**
 * An xterm.js terminal that fills its container. It does no line editing or
 * echo itself and does not translate `\n`: the program's terminal line
 * discipline (inside OpenCPU) does, as a kernel would.
 */
export function Terminal({ ref, onData, onResize, onReady }: Props) {
  const container = useRef<HTMLDivElement>(null)
  const term = useRef<XTerm | null>(null)
  const callbacks = useRef({ onData, onResize, onReady })
  callbacks.current = { onData, onResize, onReady }

  useEffect(() => {
    let disposed = false
    let cleanup = () => {}
    // Measure the cell size with the real font, not a fallback.
    void document.fonts.load(`14px ${FONT}`).finally(() => {
      if (disposed) return
      const xterm = new XTerm({
        allowTransparency: true,
        cursorBlink: true,
        fontFamily: FONT,
        // Smaller on phones, so that more columns fit.
        fontSize: window.innerWidth < 640 ? 12 : 14,
        lineHeight: 1.25,
        theme: THEME,
      })
      const fit = new FitAddon()
      xterm.loadAddon(fit)
      xterm.open(container.current!)
      fit.fit()
      term.current = xterm
      const dataListener = xterm.onData((data) =>
        callbacks.current.onData?.(data),
      )
      const resizeListener = xterm.onResize(({ rows, cols }) =>
        callbacks.current.onResize?.(rows, cols),
      )
      // Refit whenever the window around it changes size.
      const observer = new ResizeObserver(() => fit.fit())
      observer.observe(container.current!)
      cleanup = () => {
        observer.disconnect()
        dataListener.dispose()
        resizeListener.dispose()
        xterm.dispose()
        term.current = null
      }
      callbacks.current.onReady?.()
    })
    return () => {
      disposed = true
      cleanup()
    }
  }, [])

  useImperativeHandle(ref, () => ({
    write: (data) => term.current?.write(data),
    clear: () => term.current?.reset(),
    focus: () => term.current?.focus(),
    size: () => ({
      rows: term.current?.rows ?? 24,
      cols: term.current?.cols ?? 80,
    }),
  }))

  return <div ref={container} className="h-full w-full" />
}
