# OpenCPU · hello

RISC-V Linux programs running in the browser, executed by OpenCPU compiled
to WebAssembly inside a Web Worker, with an xterm.js terminal.

- `shell`: Alpine's BusyBox, unmodified, booted from an image (`opencpu
  image`) that becomes the guest's file system: a login shell and its 300
  commands, pipes, `vi`, Ctrl-C, terminal resizing (`SIGWINCH`). It
  starts when the page opens; `/etc/profile` runs `neofetch` and `about`
  as if typed, and `help` lists every command. These scripts and the rest
  of the image's own files are in `image/`. What the user changes in the
  files is kept in this browser (OPFS) and is there on the next visit;
  the eraser button in the title bar forgets it.
- `python`: Python 3 from Alpine, restored from a snapshot taken at its
  prompt with `json`, `ssl` and `sqlite3` imported, over its image: the
  4 MB snapshot holds Python's memory, and files come from the image as
  Python needs them (6 MB of its 12.3 MB on the first visit, cached for
  the next). `bun run snapshot:python` builds `public/python.img` and
  `public/python.snap` (`scripts/python-snapshot.sh`, which fetches the
  Alpine packages, about 35 MB, and runs `opencpu image` and `opencpu
  snapshot`). Python and the packages keep their licenses, so neither is
  committed.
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

`bun run image` builds `public/busybox.img` (`scripts/image.sh`). BusyBox is
GPL-2.0 and not committed: the script fetches Alpine's static riscv64
build (about 1 MB), or takes a path to one (`sh scripts/image.sh
/path/to/busybox`). `bun run dev` and `bun run build` build the image when
it is missing.

Images are read with HTTP range requests (`src/opencpu/image.ts`): the
header and index first, then the chunks the guest asks for, fetched
together when they are neighbours and kept in Cache Storage under the
image's id. A server that ignores `Range` still works: the whole image
arrives in the first answer.

## Network

Guests reach the internet through a Wisp proxy (`../../proxy`). In
development, run it beside Vite:

```sh
bun run proxy      # ws://localhost:8790/, for pages on localhost:3000
```

The page asks for it at `ws://localhost:8790/` in development and at
`/opencpu/wisp` on its own host once deployed; `?wisp=URL` picks another
and `?wisp=off` leaves the guest offline. A server the guest starts (on
127.0.0.1 or every address) shows as a `:PORT` link in the terminal's
title bar: it opens `port/PORT/` in a new tab, where a Service Worker
(`public/opencpu-sw.js`) passes each request to the guest. Requests from
that tab for absolute paths (`/style.css`) go to the same port.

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
- `src/opencpu/http.ts`, `src/opencpu/ports.ts`, `public/opencpu-sw.js`:
  browser requests for guest servers, as HTTP over connections into the
  guest.
- `src/components/Terminal.tsx`: the xterm.js terminal.
- `src/routes/index.tsx`: the page.
