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
}

/**
 * An xterm.js terminal that fills its container. It does no line editing or
 * echo itself and does not translate `\n`: the program's terminal line
 * discipline (inside OpenCPU) does, as a kernel would.
 */
export function Terminal({ ref, onData, onResize }: Props) {
  const container = useRef<HTMLDivElement>(null)
  const term = useRef<XTerm | null>(null)
  const callbacks = useRef({ onData, onResize })
  callbacks.current = { onData, onResize }

  useEffect(() => {
    const xterm = new XTerm({
      cursorBlink: true,
      fontFamily: '"JetBrains Mono", "Fira Code", ui-monospace, monospace',
      fontSize: 15,
      theme: { background: '#0f1420', foreground: '#d7dce6' },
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
    const onWindowResize = () => fit.fit()
    window.addEventListener('resize', onWindowResize)
    return () => {
      window.removeEventListener('resize', onWindowResize)
      dataListener.dispose()
      resizeListener.dispose()
      xterm.dispose()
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
