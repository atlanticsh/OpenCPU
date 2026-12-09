# Roadmap to beta 1.0

The execution plan from the current state (2026-12-07) to **beta 1.0**: a
working product built on OpenCPU's user mode, where Python and Node.js
run in the browser, applications drive them through the Node SDK, and
three example products show it end to end.

> **Since 2026-12-09** the browser runtime (the WebAssembly bindings that
> were `opencpu-wasm`), the image recipes (`images/`), the network gateway
> (`proxy/`), the playground (`examples/hello`) and the benchmarks
> (`bench/`) are Atlantic's, in the private repository `atlanticsh/runtime`;
> the SDK downloads the runtime from Atlantic's servers, as WebContainers'
> does, under terms in the style of Docker's (free for individuals,
> education, open source and small businesses). Milestones below that
> name those parts are carried out there; paths to them in this document
> point to that repository.

This document orders the work and says when each part is done: its
phases are the **milestones**. The [work breakdown](roadmap.md) splits
each milestone into epics, stories, tasks and subtasks, keeps the
current-state table, the completed work with its measured results and
the backlog after the beta. The detailed designs live elsewhere and are
linked: the SDK's documentation (`opencpu-sdk/documentation/node/`,
especially *runtime requirements* and *implementation plan*) and the
registry's `AGENTS.md`.

## Beta 1.0

### In scope

| Area | Beta 1.0 means |
|---|---|
| **User mode** | Linux programs from Alpine riscv64 run unmodified in the browser and the CLI, as today, plus everything the SDK needs: machines that live without a first program, processes started by the host with their own streams, terminals, limits, file access and watches from the host, snapshots. Every change checked against qemu-riscv64 as today. |
| **Python** | Alpine CPython 3.14 in the browser: the REPL, scripts, the standard library (sqlite, asyncio, threading, subprocess), `pip install` of pure Python packages and `apk add` of native ones (`py3-numpy`). Ready to run in under 1 s on a repeat visit. |
| **Node.js** | Node.js APIs on the browser's own V8 (not emulated), over the same files and processes as the guest: modules, `fs`, `process`, `child_process` (Node runs `python3`, the guest's `sh` runs `node`), `net`/`http` on the guest's network, `npm install`, and a Vite + React development server with hot reload in a preview. |
| **Node SDK** | `opencpu` as documented: `Computer`, `run`, `create`, `exec`, `spawn` (pipes and terminals), `fs` with `watch`, event streams (the machine's status from starting through loading, running and idle to stopped, and everything it does, live, as server-sent events), snapshots, previews, persistence, networking with a gateway, keys and sessions. Published on npm. |
| **Registry** | `registry.atlantic.sh/opencpu` serving the images the examples use (`alpine`, `python`, `node`, `git`, `judge`), with warm snapshots and the sources of their software. |
| **Network** | Guests reach package registries from the browser: through Atlantic's managed gateway (with sessions from `id.atlantic.sh`) or a self-hosted one, and the free `fetch()` bridge for HTTP(S) with CORS. |
| **Examples** | E1 code judge, E2 Git and Linux course, E3 site generator (on Vite), in `examples/`, each with its automated test, deployed as public demos. |

### Out of scope for beta 1.0

System mode (`opencpu-system`), guest architectures other than RISC-V,
images other than Alpine, Java, Rust, PHP and .NET toolchains, parallel
guest threads, the native Cranelift CLI (P5), Next.js, SDKs for other
languages, and billing (quotas are enforced; charging comes later).

## Where we are (2026-12-07)

| Area | State |
|---|---|
| CPU and JIT | RV64GC complete, checked against riscv-tests, `llvm-mc` and a reference model; Wasm JIT shared across processes. In the browser the JIT takes 2.6–21× qemu's native time (median about 7×). |
| User mode | U1–U7 and U9–U10 done (dynamic linking, memory, threads, event I/O, signals, job control and pseudo-terminals, local sockets, permissions, `/proc`, `inotify`, record locks, resources); U8 part 1 (CLI network) and part 2 locally (Wisp). |
| Images and snapshots | On-demand images (B6) and whole-system snapshots (P6). Python from a snapshot answers in 257 ms in the browser; without one, it starts in 3.8 s. |
| Browser | The playground (`examples/hello`): BusyBox shell and Python from the registry in a worker, OPFS persistence, guest servers in a tab through a Service Worker. |
| Runtime for the SDK (F1) | Machines, host channels and terminals, exit reports, the host file API and watches, process and activity reports, machine snapshots and `GuestMachine` done (F1-E1–E8); released as `opencpu-user` 0.9.0 and `opencpu-wasm` 0.6.0 (`v0.9.0`). |
| SDK | Phases 0–2 implemented (`opencpu-sdk/node`): machines, `run`/`exec`/`spawn`, limits, the registry client with checked blocks, files and persistence; tested in Node, Chromium and Firefox. Not released. |
| Registry and images (F2) | `registry.atlantic.sh` live with `/opencpu` and `/health`; `alpine`, `python`, `judge` and `git` built from recipes (`images/`) and published with their sources; the playground loads its shell and Python from it. |
| Gateway | `proxy/` (Wisp, Cloudflare Worker and Bun server) works locally; not deployed; no token checks. |
| Accounts | `id.atlantic.sh` decided; nothing built. |
| Node.js | Not started (N1–N4). |

## Repositories

| Repository | Holds | License |
|---|---|---|
| `atlanticsh/OpenCPU` | the CPU core, user mode, Wasm bindings, CLI, image tools, the Wisp proxy, the example products, this roadmap | Apache-2.0 core; AGPL-3.0 or commercial platform crates; AGPL-3.0 proxy |
| `atlanticsh/opencpu-sdk` | `opencpu` and its documentation; later, the Node.js runtime layer it ships | proprietary, free to download |
| `atlanticsh/registry` | the Atlantic Registry Worker | Atlantic's |
| `id.atlantic.sh` (repository to create) | Atlantic accounts: sign-in, keys, sessions, the signing key the gateway trusts | Atlantic's |

## Phases

Phases are ordered by dependency. Each lists its deliverables, the
repository, what it needs, its size (**S** days, **M** one to two weeks,
**L** several weeks, as in the work breakdown) and what must pass
before it is done. "Checked against qemu" means outputs recorded under
qemu-riscv64, as every user-mode feature is.

```mermaid
flowchart TD
    F1[F1 Runtime for the SDK] --> F3[F3 SDK core]
    F2[F2 Image pipeline] --> F3
    F3 --> F4[F4 E1 code judge]
    F1 --> F5[F5 Terminals and watches]
    F3 --> F5 --> F6[F6 E2 Git course]
    F3 --> F7[F7 Previews] --> F8[F8 E3 static]
    F1 --> F9[F9 Node.js runtime]
    F7 --> F9
    F9 --> F10[F10 npm and Vite] --> F11[F11 E3 on Vite]
    F12[F12 Accounts and gateway] --> F13[F13 Network in the SDK]
    F10 --> F13
    F3 --> F14[F14 Python readiness]
    F11 --> F15[F15 Beta hardening and release]
    F4 --> F15
    F6 --> F15
    F13 --> F15
    F14 --> F15
```

### F1 — Runtime for the SDK (OpenCPU) — **L**

**Status (2026-12-07):** ✅ released as `opencpu-user` 0.9.0 and
`opencpu-wasm` 0.6.0 (`v0.9.0`); accepted by the machine tests (with
their JIT variants), the BusyBox machine tests and `GuestMachine` driven
from Node (see the [work breakdown](roadmap.md#f1--runtime-for-the-sdk-)).

What the SDK needs from user mode: requirements R1–R16 of the SDK's
*runtime requirements*.

- **Machines and host processes** (R1, R14): `Process::boot` without a
  first program (an init that adopts and reaps orphans, never exits);
  `Process::spawn(SpawnSpec)` for top-level processes; `/workspace` and
  the default user's home.
- **Host channels** (R2): per-process stdin/stdout/stderr pipes whose far
  ends the host holds (`channel_write`, `channel_read`, `channel_close`,
  `channels_ready`).
- **Credentials, limits, cwd, environment at spawn** (R4), with
  `RLIMIT_CPU`'s hard limit one second after the soft one.
- **Exit reports** (R5): status, CPU time, peak memory, and which limit
  ended the process (an `RLIMIT_AS` refusal recorded for out-of-memory
  deaths); **signals from the host** (R6).
- **Host file operations** (R7): read, write, mkdir, readdir, stat,
  remove, rename, chmod, acting as a user, with errnos and `inotify`
  events, reading image files through the host.
- **Host terminals** (R3): `Stdio::Terminal`, a pty whose master the host
  holds, with resize.
- **Host watches** (R8) on the `inotify` machinery.
- **Process lifecycle reports** (R15): every program's start (argv, cwd,
  user, parent) and end, for the SDK's event streams.
- **Activity and image loads** (R16): what the machine waits on (image
  pieces and for which file, input, network, timers, children) and which
  image files were fetched, for the status phases (`loading`, `running`,
  `waiting`, `idle`).
- **Snapshot rules** (R9): init and the channel table saved; machines
  with open host channels or ptys refused.
- **`GuestMachine`** (R13): the `wasm-bindgen` class exposing all of the
  above, next to `GuestProcess`.

**Done when** Rust tests boot a machine, spawn programs from the test
suite with pipes and terminals, read their output and exit reports, kill
them, use the host file API as `user` and `root` (permission errors
included), receive watch events from host and guest changes, and
snapshot and restore between commands; the `*_jit` variants pass; a
`wasm-bindgen` test drives `GuestMachine` in Node. Release
`opencpu-user` 0.9 and `opencpu-wasm` 0.6.

### F2 — Image pipeline and first images (OpenCPU + registry) — **M**

**Status (2026-12-07):** ✅ `alpine`, `python`, `judge` and `git` built
from recipes and published at `registry.atlantic.sh/opencpu` with their
sources; the playground loads its shell and Python from there (see the
[work breakdown](roadmap.md#f2--image-pipeline-and-first-images-)).

- An image recipe format and a build script in OpenCPU
  (`images/<name>/recipe.toml`: Alpine packages, extra files, the warm
  snapshot's command), producing `image.img`, `warm.snap`,
  `manifest.json` and `sources.json` (every package with its license and
  source archive).
- A publish script (in the registry repository) that uploads a version's
  files and its sources, then updates `v1/index.json` last.
- Images: `alpine` (BusyBox, apk), `python` (3.14), `judge` (Python, tcc,
  Ruby), `git` (git, bash, less, vi, sqlite3). `node` comes with F9.

**Done when** the four images are on `registry.atlantic.sh/opencpu` with
their sources, a fresh browser boots each from the registry, and the
playground loads its images from the registry instead of `public/`.
*Needs*: permission to download the packages and their sources.

### F3 — SDK core (opencpu-sdk) — **L**

SDK implementation plan phases 0–2: the package skeleton and types,
`Computer`, `run`, `create`, `exec`, `spawn` with pipes, limits and
results, the browser and Node adapters, the worker and its protocol, the
registry client (names, manifests, warm snapshots, cache, integrity),
`machine.fs`, `files`, persistence.

**Done when** the SDK's phase 1 and 2 tests pass in Chromium, Firefox,
WebKit and Node; `print(2+2)` through `computer.run` on a warm cache
answers in under 1 s (measured and recorded).

**Status (2026-12-07):** 🟡 implemented; 32 tests pass in Node and 29 in
Chromium and Firefox; `print(2+2)` through `computer.run` answers in
470 ms (Chromium), 730 ms (Firefox) and 490 ms (Node) on a warm cache,
through a Python *zygote*. Left: WebKit (in CI: this machine lacks its
libraries) and the release.
*Needs*: F1, F2.

### F4 — E1 code judge (OpenCPU `examples/judge`) — **M**

The LeetCode-like platform on the SDK: problem list, editor, Python, C
(`tcc`) and Ruby, verdicts and CPU times, a clean machine per submission
from a snapshot.

**Done when** E1's criteria pass in a
Playwright test: three problems per language; wrong, slow, crashing and
fork-bomb solutions get the right verdicts without freezing the page; a
repeat visit's first run starts in under a second.
*Needs*: F3.

### F5 — Terminals, watches and event streams in the SDK (opencpu-sdk) — **M**

SDK phases 4, 5 and 5b: `spawn({ tty })`, `resize`, `'data'`, `capture`;
UI components for React, Svelte and Vue (`opencpu/react`,
`opencpu/svelte`, `opencpu/vue`: a terminal built on xterm.js, a status
line, hooks or stores for machines and commands), with xterm.js inside
them rather than as a package of its own; `fs.watch` with coalescing; event streams
(`machine.status`, `machine.events`, `machine.stream`, `computer.stream`,
replay with `since`, SSE and JSON lines, `opencpu/events`) so that
applications show their users what a machine is doing as it happens.

**Done when** the SDK's terminal, watch and event-stream tests pass
(prompt, line editing, Ctrl-C, `vi`, `stty size` after resize, through
the terminal component in React, Svelte and Vue; events for
page writes and `git commit`; a cold `python3 main.py` going from
`starting` through `loading` and `running` to `stopped`; a command's tree
of processes with its output and exits in order, replayed after a
reconnect and read back from SSE).
*Needs*: F1 (R3, R8), F3.

### F6 — E2 Git and Linux course (OpenCPU `examples/git-course`) — **M**

Lessons as data (text plus check commands), a real terminal, automatic
checks on file changes, progress kept across reloads, a lesson reset.

**Done when** the course's lessons are completed in a Playwright test,
each check passing only after its step, with `vi`, `less` and Ctrl-C
working and progress surviving a reload.
*Needs*: F2 (`git` image), F5.

### F7 — Previews (OpenCPU + opencpu-sdk) — **M**

- OpenCPU: streaming responses from guest servers (head first, then the
  body as it arrives) and raw TCP into the guest for WebSockets (U8
  part 2, browser side).
- SDK phase 6: the Service Worker with machine ids and streamed
  responses, WebSockets inside previews (the injected client), `serverUrl`,
  `'server'` events, and the TCP forwarder on Node.
- Integrations with bundlers and frameworks (`opencpu/vite`,
  `opencpu/next`, and the same for others such as webpack or Rspack;
  SvelteKit, Nuxt and Astro are covered by the Vite plugin): they serve
  the SDK's worker, Wasm module and preview Service Worker from the
  application's origin and set the headers previews need, with one line
  of config.

**Done when** an `http.server` site loads in an iframe with its assets, a
server-sent-events endpoint streams, a WebSocket echo server in the guest
answers a page inside the preview, a missing server gives 502, and an
example app opens a preview through `opencpu/vite` and `opencpu/next`.
*Needs*: F3.

### F8 — E3 site generator, static (OpenCPU `examples/site-builder`) — **M**

The chat with a mocked AI streaming files into the machine, a timeline
rendering the machine's event stream (its status, files written, commands
with live output and results, the preview when the server opens), a static server,
the live preview reloading on changes, the file editor, a zip download.

**Done when** three prompts produce three sites whose previews load, the
timeline shows each file and command as it happens, editing a file
updates the preview, and the zip holds the site.
*Needs*: F5 (watch), F7.

### F9 — Node.js runtime on V8 (opencpu-sdk, with OpenCPU support) — **L**

Node runs on the browser's own engine, in the machine's worker, over the
machine's files, processes and network (decision 1 of the user-mode
roadmap). Built on an existing implementation of Node's APIs for the
platform-independent modules (`path`, `events`, `util`, `buffer`,
`stream`, `url`, `querystring`, `string_decoder`, `assert`), with our own:

- **N1 — modules and `fs`**: CommonJS and ESM loaders resolving from the
  guest's files (`node_modules`, `package.json` `exports`); `fs` and
  `fs/promises` (synchronous calls answered directly by `GuestMachine`,
  which shares the worker); `process` (argv, env, cwd, exit, stdio on the
  process's channels, signals); `os`; timers on the worker's event loop
  interleaved with the guest's slices.
- **N2 — processes**: a `node` program in the guest is a *host program*:
  an `execve` of it hands the process to the host, which runs a Node
  instance with the process's descriptors as its stdio (OpenCPU: an
  `execve` hook in the `Host` trait, checked by tests). `child_process`
  (`spawn`, `exec`, `execFile`, `fork`, sync variants) starts guest
  processes through `Process::spawn`, so Node runs `python3` and the
  guest's `sh` runs `node`.
- **N3 — network**: `net`, `dgram`, `dns`, `http`, `https`, `tls` over the
  guest's network stack (loopback inside the machine, the gateway
  outside), so a Node server is reachable by guest programs and by
  previews; `crypto` on WebCrypto plus Wasm for what it lacks (hashes,
  ciphers Node needs that WebCrypto does not have); `zlib` and
  `worker_threads`.
- **The `node` image**: Alpine with the guest-side `node` and `npm`
  entries pointing at the host program, and Node's own JavaScript
  standard library where it is platform independent.

**Done when** a test suite of Node programs (fs, streams, child
processes, an `http` server reached by `curl` in the guest and by a
preview, `crypto` hashes, timers) produces the same output as Node on
Linux; `node -e`, a REPL in a terminal, and `node script.js` work from
the SDK and from the guest's shell.
*Needs*: F1, F7.

### F10 — npm and Vite (opencpu-sdk + images) — **L**

- `npm install` running on the Node layer: the registry through the
  gateway or the `fetch()` bridge, tarballs, `node_modules` in the guest,
  lifecycle scripts through `sh`.
- Native-module substitutes: `esbuild-wasm` for `esbuild`, Rollup's Wasm
  build for its native binaries, chosen by resolution rules in the Node
  layer.
- `npx`, and Vite's development server with React and hot reload over
  the preview's WebSocket.

**Done when** `npm create vite@latest`, `npm install` and `npm run dev`
of a React template work in the browser, the preview loads, and an edit
updates it through hot reload; `npm run build` produces the site.
*Needs*: F9, and network (F12 or the `fetch()` bridge).

### F11 — E3 on Vite (OpenCPU `examples/site-builder`) — **S**

The site generator's machine uses the `node` image: generated projects
are Vite + React, the preview has hot reload, and the download is the
project.

**Done when** E3's criteria pass with Vite instead of the static server.
*Needs*: F8, F10.

### F12 — Accounts and the gateway (id.atlantic.sh + OpenCPU `proxy/`) — **L**

- `id.atlantic.sh` (its own repository): sign-in, an account per user or
  team, secret and publishable keys (live and test), origins for
  publishable keys, `POST /v1/sessions` and `/v1/sessions/public`
  issuing Ed25519-signed tokens, quotas per account, a minimal dashboard.
- The gateway: OpenCPU's `proxy/` verifies tokens from the WebSocket
  subprotocol with `id.atlantic.sh`'s public key, applies `origins`,
  `network.allow` and quotas, refuses private addresses, and meters
  bytes and time per account. Deployed as Atlantic's managed gateway on
  an ordinary host (a VM or container with its own address), running the
  Bun server: a Cloudflare Worker's `connect()` cannot reach Cloudflare's
  own addresses (every site behind Cloudflare), ports 25 or private
  addresses, and has no UDP (decided 2026-12-07).
- The `fetch()` bridge (B9) for free HTTP(S) to servers with CORS: in
  OpenCPU, DNS answers recorded per hostname, TLS ended in Wasm with a
  per-session CA installed in the images, requests reissued with
  `fetch()`.

**Done when** a session made with a secret key lets a page's machine
`pip download` a pinned package through the managed gateway, a host
outside `allow` is refused inside the guest, an expired token cannot open
new streams, quotas stop a session, and `pip install` of a package from
PyPI works through the `fetch()` bridge without any gateway.
*Needs*: the decisions on hosting (see Risks).

### F13 — Network and accounts in the SDK (opencpu-sdk) — **M**

SDK phase 8: `network` options, `apiKey` and `token`, token renewal, the
secret-key guard, `createSession` in `opencpu/server`, the host
gateway on servers, the `fetch()` bridge as a gateway.

**Done when** the SDK's network tests pass against a local proxy and
against the managed gateway with test keys.
*Needs*: F3, F12.

### F14 — Python readiness (OpenCPU) — **M**

- Python ready to run in under 1 s on a repeat visit, without a guest
  program having to be kept warm: profile the restore path (snapshot
  decompression, pages of mapped libraries read on demand instead of
  whole files, B6's remaining work) and the first slices after it.
- The cold start (no snapshot) measured again after F1–F3 and improved
  where the profile points (first-tier compilation, P-workstream items),
  with a target of under 2 s in the browser.
- `pip install requests` and `apk add py3-numpy` working in the `python`
  image with network; a subset of CPython's test suite run in the CLI.

**Done when** the targets are measured in the browser benchmark
(`bench/browser.py`) and recorded in the work breakdown, and the
package installs work in a Playwright test.
*Needs*: F3 for the measurements through the SDK, F12 or the bridge for
installs.

### F15 — Beta hardening and release — **M**

- **Security review** of the guest–host boundary: every system call that
  reads guest memory, the worker protocol, the Service Worker, the
  gateway's address checks; fuzzing the system call layer with random
  arguments in the CLI.
- **Compatibility runs**: the BusyBox, Python, Ruby and Go suites, the
  Node test suite, and E1–E3's tests in Chromium, Firefox and WebKit, on
  every release candidate.
- **Documentation**: the SDK's documentation published, the user-mode
  roadmap and READMEs updated with measured numbers, a getting-started
  page for each example.
- **Releases**: OpenCPU crates released (versions per the changelog
  rules), `opencpu` 1.0.0-beta.1 on npm, images versioned on the
  registry, the examples deployed as public demos, the release tagged.

**Done when** every exit criterion below holds.

## Critical path and parallel work

The longest chain is **F1 → F3 → F9 → F10 → F11 → F15**: the runtime
work, the SDK core, Node, npm and Vite, then the site generator on Vite.
Everything else can run beside it:

- F2 (images) alongside F1;
- F4 (E1) as soon as F3 is done, while F9 starts;
- F5–F6 (terminals, E2) and F7–F8 (previews, E3 static) alongside F9;
- F12 (accounts and gateway) in its own repository from the start, since
  it depends on nothing here;
- F14 (Python readiness) after F3.

With one developer and agents, the order in which to start is: F1 and F2,
then F3, then F4 and F12, then F5–F8 and F9 in parallel, then F10, F13,
F14, F11, F15.

## Exit criteria for beta 1.0

- [ ] F1–F15 done, each with its tests passing in CI.
- [ ] E1, E2 and E3 deployed as public demos, built only on the published
      SDK, each with a Playwright test passing in three browsers.
- [ ] Python answers its first command in under 1 s on a repeat visit,
      and starts cold in under 2 s, measured in the browser benchmark.
- [ ] `npm install` and `npm run dev` of a Vite + React project work in the
      browser, with hot reload in a preview.
- [ ] `pip install requests` works through the `fetch()` bridge and the
      managed gateway.
- [ ] No known way for a guest to reach the page, the device, private
      networks or another machine; the security review's findings fixed.
- [ ] `opencpu` 1.0.0-beta.1 on npm with its documentation; OpenCPU's
      crates and the registry's images released and versioned.

## Risks

| Risk | Effect | Answer |
|---|---|---|
| Node's API surface is large (fs edge cases, streams, `crypto`) | F9–F10 grow past their size | Reuse an existing implementation of the platform-independent modules; test against Node's own behavior; cover what npm and Vite need first |
| Native npm packages (esbuild, Rollup, SWC) | `npm run dev` fails | Wasm builds of each, chosen by resolution; list the unsupported ones |
| Gateway hosting cost | the managed network is expensive | the `fetch()` bridge covers registries for free; the gateway runs on an ordinary host, not a Cloudflare Worker (whose `connect()` cannot reach sites behind Cloudflare, has no UDP, and allows six connections at once only while they open) |
| Python's cold start stays above 2 s | the first visit feels slow | warm snapshots on the registry make repeat visits fast; first-tier compilation and the P workstream for the cold path |
| GPL obligations for published images | legal exposure | `sources.json` and mirrored sources published with every image, checked by the publish script |
| One developer across four repositories | phases stall | the parallel plan above, with agents on independent phases; each phase ends with tests so work can be handed over |

## Keeping this document current

When a phase is done, mark it ✅ with its measured results and the
release it shipped in; its stories in the [work breakdown](roadmap.md)
are marked as they are accepted. When scope changes, change *Beta 1.0*
first, then the phases, then their epics.
