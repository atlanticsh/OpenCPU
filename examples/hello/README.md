# OpenCPU · hello

RISC-V Linux programs running in the browser, executed by OpenCPU compiled
to WebAssembly inside a Web Worker, with an xterm.js terminal.

- `shell`: Alpine's BusyBox, unmodified, booted from a tar image that
  becomes the guest's file system: a login shell and its 300 commands,
  pipes, `vi`, Ctrl-C, terminal resizing (`SIGWINCH`). It starts when the
  page opens; `/etc/profile` runs `neofetch` and `about` as if typed, and
  `help` lists every command. These scripts and the rest of the image's own
  files are in `image/`.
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

`bun run image` builds `public/busybox.tar` (`scripts/image.sh`). BusyBox is
GPL-2.0 and not committed: the script fetches Alpine's static riscv64
build (about 1 MB), or takes a path to one (`sh scripts/image.sh
/path/to/busybox`). `bun run dev` and `bun run build` build the image when
it is missing.

## Deploy

The demo is live at <https://atlantic.sh/opencpu/playground>. `bun run
deploy` builds it with the base path `/opencpu/playground/` and publishes
`dist/` with the [`cf`](https://developers.cloudflare.com/cf/) CLI as a
static-assets Worker (`cloudflare.config.ts`): a route on that path runs in
front of the Worker that serves the rest of the domain. The page credits
BusyBox (GPL-2.0) with links to its source, which distributing the image
requires.

## How it fits together

- `crates/opencpu-wasm`: the `GuestProcess` class exported to JavaScript.
  It loads the ELF, runs it in slices (`step`), and calls back with every
  write to stdout and stderr.
- `src/opencpu/worker.ts`: runs a program in a Web Worker, yielding between
  slices and sleeping while the program waits for the keyboard.
- `src/opencpu/run.ts`: starts a worker per run and streams its output.
- `src/components/Terminal.tsx`: the xterm.js terminal.
- `src/routes/index.tsx`: the page.
