# OpenCPU · hello

A RISC-V Linux program running in the browser: `hello.elf`, a C program
compiled for RV64 and linked against musl, is executed by OpenCPU compiled to
WebAssembly, inside a Web Worker. Its output appears in an xterm.js terminal.
You can also pick your own static RV64 Linux executable.

## Run

Needs Rust with the `wasm32-unknown-unknown` target, `wasm-bindgen` 0.2.128
(the version `opencpu-wasm` pins) and Bun.

```sh
bun install
bun run dev        # builds the Wasm package, then starts Vite on :3000
```

`bun run wasm` alone rebuilds `opencpu/` (the generated JavaScript package)
and copies `hello.elf` into `public/`; both are generated, not committed.

## How it fits together

- `crates/opencpu-wasm`: the `GuestProcess` class exported to JavaScript.
  It loads the ELF, runs it in slices (`step`), and calls back with every
  write to stdout and stderr.
- `src/opencpu/worker.ts`: runs a program in a Web Worker, yielding between
  slices.
- `src/opencpu/run.ts`: starts a worker per run and streams its output.
- `src/components/Terminal.tsx`: the xterm.js terminal.
- `src/routes/index.tsx`: the page.
