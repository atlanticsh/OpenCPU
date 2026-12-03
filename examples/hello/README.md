# OpenCPU · hello

RISC-V Linux programs running in the browser: C programs compiled for RV64
and linked against musl, executed by OpenCPU compiled to WebAssembly inside a
Web Worker, with an xterm.js terminal.

- `hello`: stdio, `malloc`, strings and 64-bit arithmetic.
- `interact`: reads a line (with line editing and Ctrl-C), then single keys in
  raw mode. The terminal handling (echo, editing, `termios`, signals) is
  OpenCPU's line discipline; xterm.js only displays bytes and sends keys.

You can also pick your own static RV64 Linux executable.

## Run

Needs Rust with the `wasm32-unknown-unknown` target, `wasm-bindgen` 0.2.128
(the version `opencpu-wasm` pins) and Bun.

```sh
bun install
bun run dev        # builds the Wasm package, then starts Vite on :3000
```

`bun run wasm` alone rebuilds `opencpu/` (the generated JavaScript package)
and copies the programs into `public/`; both are generated, not committed.

## How it fits together

- `crates/opencpu-wasm`: the `GuestProcess` class exported to JavaScript.
  It loads the ELF, runs it in slices (`step`), and calls back with every
  write to stdout and stderr.
- `src/opencpu/worker.ts`: runs a program in a Web Worker, yielding between
  slices and sleeping while the program waits for the keyboard.
- `src/opencpu/run.ts`: starts a worker per run and streams its output.
- `src/components/Terminal.tsx`: the xterm.js terminal.
- `src/routes/index.tsx`: the page.
