import { useEffect, useImperativeHandle, useRef } from 'react'
import { Terminal as XTerm } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'

export type TerminalHandle = {
  write: (data: string | Uint8Array) => void
  clear: () => void
}

/** An xterm.js terminal that fills its container. */
export function Terminal({ ref }: { ref: React.Ref<TerminalHandle> }) {
  const container = useRef<HTMLDivElement>(null)
  const term = useRef<XTerm | null>(null)

  useEffect(() => {
    const xterm = new XTerm({
      convertEol: true,
      cursorBlink: false,
      disableStdin: true,
      fontFamily: '"JetBrains Mono", "Fira Code", ui-monospace, monospace',
      fontSize: 15,
      theme: { background: '#0f1420', foreground: '#d7dce6' },
    })
    const fit = new FitAddon()
    xterm.loadAddon(fit)
    xterm.open(container.current!)
    fit.fit()
    term.current = xterm
    const onResize = () => fit.fit()
    window.addEventListener('resize', onResize)
    return () => {
      window.removeEventListener('resize', onResize)
      xterm.dispose()
    }
  }, [])

  useImperativeHandle(ref, () => ({
    write: (data) => term.current?.write(data),
    clear: () => term.current?.reset(),
  }))

  return <div ref={container} className="h-full w-full" />
}
