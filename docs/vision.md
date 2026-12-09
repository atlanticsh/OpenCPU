# OpenCPU vision

> Project direction draft (December 2026). Items listed under **Open questions**
> are still undecided.

## In one sentence

**OpenCPU is open infrastructure written in Rust for translating machine code
from one CPU to another, with WebAssembly as a first-class target.**

**The OpenCPU name refers to the core.** Products built on top of it have
their own names and brands. The first, tentatively named **Wemux**, is a
runtime for running major programming languages entirely on the user's
device, inside the browser. It offers a lightweight, kernel-free model that
competes directly with WebContainers and a full model that runs an entire
Linux system.

## The problem

Playgrounds, teaching platforms and app generation tools (Replit, Lovable,
CodeSandbox…) run user code on **servers**, with a cloud container or VM
for every session. Compute, isolation and idle capacity costs grow with the
number of users. Running remotely also adds latency and a network
dependency.

Much of this work could run **on the user's own device**, which already has
CPU capacity to spare. That requires a way to run **unmodified** Linux
software inside the browser at acceptable speeds, with isolation provided
by the browser sandbox.

## The layers

```
┌──────────────────────────────────────────────────────────────────────────┐
│ Products with their own brands                                           │
│ Wemux (tentative) · frozen images for each language + JS SDK             │
└────────────────────┬──────────────────────────────────┬──────────────────┘
                     │                                  │
┌────────────────────┴──────────────┐  ┌────────────────┴──────────────────┐
│ User mode (opencpu-user)          │  │ System mode (opencpu-system)      │
│ ELF loader · syscall layer        │  │ Privileged CPU · soft-MMU         │
│ Virtual FS · process snapshots    │  │ Devices · machine snapshots       │
└────────────────────┬──────────────┘  └────────────────┬──────────────────┘
                     └────────────────┬─────────────────┘
┌─────────────────────────────────────┴────────────────────────────────────┐
│ Runtime (opencpu-runtime)                                                │
│ Dispatcher · block cache · guest memory interface                        │
└─────────────────────────────────────┬────────────────────────────────────┘
┌─────────────────────────────────────┴────────────────────────────────────┐
│ Translation core                                                         │
│ Decoders ─► Lifters ─► IR ─► Optimizations ─► Backends                   │
│ (per ISA)   (per ISA)  (shared)               Wasm · Cranelift ·         │
│                                              interpreter                 │
└──────────────────────────────────────────────────────────────────────────┘
```

**OpenCPU** includes the entire translation core, from the decoder onward, and
the generic runtime. The **IR** is the most valuable part because it lets us
add ISAs and hosts with N frontends and M backends in place of N×M translators.

### Proposed crates (crates.io)

| Crate | Contents |
|---|---|
| `opencpu` | Facade that reexports the other crates and serves as the documentation entry point |
| `opencpu-ir` | IR types, operations and terminators, with a stable specification |
| `opencpu-decode-riscv`, `-aarch64`, `-x86` | Bytes → structured instruction and a disassembler |
| `opencpu-lift-riscv`, `-aarch64`, `-x86` | Instruction → IR |
| `opencpu-opt` | IR passes for dead flags, constants and redundant registers |
| `opencpu-interp` | IR interpreter for correctness checks and fallback |
| `opencpu-backend-wasm` | IR → WebAssembly modules (primary target) |
| `opencpu-backend-cranelift` | IR → native code (x86-64, ARM64 and RISC-V hosts) |
| `opencpu-runtime` | Dispatcher, block cache and guest memory interface shared by both modes |
| `opencpu-user` | User mode with an ELF loader, Linux syscall layer and process snapshots |
| `opencpu-system` | System mode with a privileged CPU, soft-MMU, devices and machine snapshots |

All the names above exist in the workspace (`crates/`) as `0.0.0` placeholders
ready to publish on crates.io to reserve their names.

### Packages (npm) and the runtime

The SDK is published as `opencpu` (unscoped), with subpaths for what only
some applications need (`opencpu/server`, `opencpu/events`). Since
2026-12-09 it is a loader: the browser runtime (the WebAssembly bindings
over `opencpu-user`) is Atlantic's proprietary product, kept in a private
repository and served from Atlantic's servers, as WebContainers' engine
is; its terms follow Docker's (free for individuals, education, open
source and small businesses, paid above that). The `@opencpu` npm
organization is kept for the core.

## First product (tentatively named Wemux)

A runtime for **playgrounds, education and sandboxes** that competes directly
with **WebContainers**.

| | WebContainers | Wemux |
|---|---|---|
| Languages | Node.js (reimplemented in the browser) | Major languages include Node (in the browser's V8, connected to our processes and files), Python, Go, Ruby, PHP, Java, Rust and C/C++ |
| How it runs | Custom Node runtime without native binaries | **Unmodified** Linux binaries translated by OpenCPU |
| Native extensions | Wasm/JS only | Yes (`numpy`, `sharp`, `bcrypt`, database drivers…) |

### Two execution models

The product will have **two models** built on the same core. They serve
different markets and let us measure the costs and benefits of each approach
with side-by-side benchmarks.

| | **Lightweight model** (user mode, `opencpu-user`) | **Full model** (system mode, `opencpu-system`) |
|---|---|---|
| What runs | Language processes on a custom syscall layer, like `qemu-user` | An entire virtual machine with an **unmodified upstream Linux kernel** |
| Who handles syscalls | OpenCPU's Rust/Wasm layer | The guest Linux kernel on emulated hardware |
| Compatibility | Partial, covering what the runtimes actually use | Full, including systemd, `/proc`, cgroups, databases and Docker-like environments |
| Footprint | Small images and snapshots, with near-instant startup | Larger images and snapshots (kernel and RAM), with more expensive syscalls |
| Market | Playgrounds, education, interactive documentation and embedded sandboxes | Full development environments, Linux and DevOps courses, and apps that need a real system |
| Competitors | WebContainers | WebVM/CheerpX, v86, container2wasm |

The **full model** emulates a reference board, starting with RISC-V `virt`
(CPU with M/S/U modes, Sv39/Sv48 MMU, CLINT/ACLINT, PLIC, 16550 UART and
virtio devices), and boots OpenSBI and upstream Linux. Compiling the kernel
to Wasm, as unkernel does, is outside the current scope because maintaining
a kernel port would be a separate project.

Both models **share** the decoders, lifters, IR, optimizations, backends,
dispatcher and block cache. Each mode adds its own components.

- User mode has an ELF loader, syscall layer, virtual file system and emulated
  `fork`/`execve`.
- System mode has privileged instructions and CSRs in the lifter (P2 in
  [the CPU requirements](cpu-requirements.md)), a soft-MMU with a TLB, interrupts,
  devices and firmware.

The core needs a **replaceable memory interface** from the start (base plus
offset in user mode, soft-MMU in system mode) and a **block cache keyed by
`(pc, mode, privilege)`**.

The lightweight model's syscall layer needs early support for features that
runtimes depend on. These include multiple processes (`fork`/`execve` for
`npm`, `pip` and shells), threads (Node, Go, Java), `epoll`/`poll`, sockets
(for `localhost` dev servers exposed to the browser) and a virtual file system.

### Specialized frozen images

In both models, each language has a **preconfigured, frozen image** that
starts **already initialized**, like a Firecracker microVM restored from a
snapshot. This skips boot and runtime loading.

```
Build (CI, once per release)                   Execution (user's browser)
────────────────────────────                   ──────────────────────────
Minimal language rootfs                        Download snapshot + rootfs (CDN, cache)
  └─► Start the runtime (node, python…)        Restore frozen state
  └─► Warm up (imports, module cache)    ──►   Writable overlay (memory / OPFS)
  └─► Freeze state in a snapshot               Ready in milliseconds
```

| Image component | Lightweight model | Full model |
|---|---|---|
| File system | Rootfs containing only the language runtime | Disk with a minimal distribution and the runtime |
| Snapshot | Process memory, registers, file descriptors, working directory and environment | Machine RAM, CPU state and device state |
| Writable overlay | User changes in memory or OPFS | User changes in memory or OPFS, exposed as a virtio disk |

The rootfs or disk is read-only. Its format allows on-demand downloads via
range requests (as with EROFS or SquashFS), with browser caching.

The core and runtime have three requirements.

1. **Execution state must be serializable and portable.** This includes
   `CpuState`, guest memory and syscall-layer or device state. Translated
   code is regenerated on the target. A future optimization could ship
   pretranslated code separately.
2. **Restoration must be cheap.** Map guest memory on demand with
   copy-on-write from the snapshot to avoid a full copy at startup.
3. **Builds must be deterministic.** CI must produce reproducible images.

### Benchmarks

Measure the same language image in both models against external baselines.

| Metric | What it measures |
|---|---|
| Time to readiness | Time from opening the page to a usable prompt or REPL, with and without cache |
| Download size | Bytes downloaded before the runtime is ready (image + snapshot + core) |
| Memory | Peak memory usage of the tab |
| Syscalls | Latency of `getppid`, a 64 B `read`, and `write` followed by `read` on a pipe |
| Processes | `fork` + `exit` + `wait`, and `execve` of a small binary |
| CPU | A shell loop, `sort`, CoreMark or equivalent, SHA-256/AES in OpenSSL |
| Real workflows | `npm install` for a small project, `pip install` for a pure Python package, tests for an example app |

Baselines include native execution, `qemu-user`, `qemu-system`,
WebContainers (Node only), and unkernel and WebVM where possible. Always
measure in Node and in at least two browsers (Chromium and Firefox).

### First guest ISA

Use **RISC-V (RV64GC)** to validate the core. Its instruction format is the
simplest, its privileged architecture and `virt` board are the easiest to
emulate, and Debian (since version 13) and Alpine have official riscv64
ports. That gives us real packages before we need x86. AArch64 comes next
because of its large ecosystem, followed by x86-64 because of its complexity.

## Landscape and differentiators

| Project | Approach | License or model |
|---|---|---|
| WebContainers (StackBlitz) | Reimplements Node.js in the browser without support for native binaries | Proprietary, with a commercial license for production use |
| CheerpX / WebVM (Leaning Technologies) | JIT from x86 to Wasm | Proprietary, with a commercial license |
| v86 | Emulates an entire x86 PC | BSD |
| container2wasm | Emulator and container compiled to Wasm | Apache-2.0 |
| unkernel (kwemu) | Linux compiled to Wasm with a JIT-emulated AArch64 CPU | MIT SDK, GPL kernel |
| QEMU (TCG) / Unicorn | General-purpose translation in C, with a monolithic design that makes embedding difficult and a focus outside the web | GPL |

**OpenCPU's differentiator** is the combination of **modular, embeddable
infrastructure written in Rust**, a documented IR and **Wasm as a
first-class backend**. Other general-purpose translation infrastructure
currently lacks that combination. Wemux demonstrates the core, which can
also serve x86↔ARM compatibility, emulators, embedded systems, security and
ISA research.

## Business model hypotheses

Running on the device eliminates server-side **compute** costs. The services
that still require servers are potential sources of revenue.

- **Networking.** Browsers cannot open TCP sockets, so the guest needs a
  proxy, such as one using the Wisp protocol.
- **Distribution.** System images and package mirrors or caches served over
  a CDN.
- **Persistence and collaboration.** Disk synchronization across devices,
  shared environments and snapshots.

The proposed **open core** model has four parts.

- The translation core (IR, decoders, lifters, optimizer, interpreter and
  backends) uses Apache-2.0 to encourage adoption and grow a community.
- The platforms (`opencpu-runtime`, `opencpu-user`, `opencpu-system`,
  `opencpu-wasm`, CLI) are dual-licensed under AGPL-3.0 and a commercial
  license, with a contributor license agreement. Embedding them in a
  closed-source product requires the commercial license.
- Services (images, snapshots, prebuilt wheels, CDN and proxy) are
  proprietary and have their own terms, including a restriction on using
  them to build a competing service.
- Paid offerings include an SDK with managed infrastructure (network
  proxy, image CDN and synchronization), an enterprise plan for teaching
  platforms and playgrounds, support and an SLA. Networking modes and
  API keys are covered in [Networking and accounts](#networking-and-accounts-decided-on-2026-12-05).

## Networking and accounts (decided on 2026-12-05)

OpenCPU runs entirely on the device. Internet access from the browser can
require a server because browsers cannot open sockets. Of the four
networking modes, only the paid cloud plan uses Atlantic infrastructure.

| Mode | How it connects | What it can reach | Cost to Atlantic |
|---|---|---|---|
| Local (CLI) | Host machine sockets (`HostNet`) | Unrestricted | Zero |
| Browser, free | Bridge through the browser's own `fetch()`. Synthetic DNS records the hostname, TLS terminates inside Wasm using a per-session CA installed in the image, and the bridge reissues the HTTP request through `fetch()` | HTTP(S) to servers with CORS (package registries, CDNs and many APIs). Raw TCP and UDP are unavailable | Zero |
| Browser, cloud plan | Atlantic Wisp proxy (`WispNet`) | TCP and UDP/DNS without CORS restrictions | Paid by the customer |
| Browser, self-hosted | Customer's Wisp proxy (`proxy/`, AGPL or commercial license) | Unrestricted | Zero |

The SDK launches with accounts and API keys. **Secret keys stay on the
server** because any visitor could copy them from the browser.

- **Secret key** (`sk_…`). The customer server uses it to create **session
  tokens** through `POST /v1/sessions`. Tokens expire in minutes and are
  scoped to origins, resources such as networking and images, and quotas.
  The SDK receives either a token or a function that fetches a new one when
  the current token expires.
- **Publishable key** (`pk_…`). Serverless sites, such as documentation and
  static playgrounds, can use this key. It works only for registered origins
  and has low quotas because clients outside a browser can spoof the origin.
- The proxy verifies the token's Ed25519 signature locally to avoid a
  database lookup for each connection. It meters bytes and connection time
  by account. The client puts the token in the WebSocket subprotocol, which
  browsers let it set, to keep tokens out of URL logs.
- For self-hosted deployments, the same proxy accepts tokens from the
  customer's issuer using their public key, or runs without authentication
  on a closed network. Only the URL changes in the SDK.
- The `fetch()` bridge and proxy token verification are open source. The
  SDK (`opencpu`, kept in its own repository) is proprietary and free
  to download; the account service, key issuance, billing and dashboard
  are proprietary too. Anyone can build their own SDK on the open core
  (Apache-2.0) and user mode (AGPL-3.0, or the commercial license).

Proposed plans are free (local and `fetch()` bridge), paid (Atlantic proxy
with quotas, plus hosted images and snapshots) and enterprise
(self-hosted with a commercial license and SLA). Cloudflare Workers can
support at most an entry-level plan under the stated limits of six concurrent
connections per WebSocket, no access to sites behind Cloudflare and no UDP.

## Risks

1. **Name.** **OpenCPU for R** already exists (`opencpu.org`, `opencpu` on
   CRAN). It is an API server for R. Assess branding and search conflicts
   before investing in branding. The name was available on crates.io as of
   2026-12-02, and we already own the `opencpu` npm organization.
2. **Performance.** Emulated code falls well behind native code on
   CPU-intensive workloads. The Wasm JIT is required for the product to be
   viable.
3. **Browser limits.** Wasm32 memory is limited to 4 GiB, the project depends
   on recent features (JSPI and threads with cross-origin isolation), and
   direct sockets are unavailable.
4. **Competition.** StackBlitz and Leaning Technologies have a head start
   measured in years.
5. **Scope.** Generality is expensive. Keep the **architecture general and
   deliver working features end to end**, completing one path before
   starting another.

## Roadmap

| Phase | Deliverable | Completion criterion |
|---|---|---|
| 0 | `opencpu-decode-riscv` + `opencpu-ir` + `opencpu-lift-riscv` + `opencpu-interp` | Decoder tests agree with `objdump` and riscv-tests pass in the interpreter |
| 1 | `opencpu-backend-wasm` + `opencpu-runtime` | A static RV64 "Hello, world" runs in Node and the browser |
| 2a | Lightweight model with a syscall layer, ELF loader and virtual file system | An interactive BusyBox shell runs in the browser without a kernel |
| 2b | Full model with M/S/U modes, Sv39 soft-MMU, CLINT, PLIC, UART and virtio-blk | OpenSBI and upstream Linux boot to a shell in the browser |
| 3 | Snapshot and restore in both models, plus the first frozen image (Python or Node) | The same image opens already initialized in both models |
| 4 | Benchmark suite | A table comparing the two models with native execution, QEMU and WebContainers |
| 5 | Product JS SDK and public playground | An embeddable page runs Node and Python and lets users choose the execution model |
| 6 | More images (Go, Ruby, PHP, Java…), Cranelift, AArch64 and x86-64 | Based on user demand |

## Open questions

1. ~~Core license~~. Decided on Apache-2.0 for the core and AGPL-3.0 plus
   commercial licensing for the platforms. Drafting the commercial
   agreement and contributor license agreement with a lawyer is still
   pending. See [LICENSING.md](../LICENSING.md).
2. What should the first product be called?
3. Which features belong in the open core and which belong in the paid
   product? Frozen images and distribution infrastructure are candidates
   for the paid product.
4. Which ISA should the images target? RISC-V validates the core, but
   language binaries and packages get more testing on x86-64 and AArch64.
   When should we migrate?

For CPU details that inform the IR design, see the
[CPU requirements](cpu-requirements.md).

For the work from the current state to beta 1.0, see the
[roadmap to beta 1.0](beta-roadmap.md) (milestones) and its
[work breakdown](roadmap.md) (epics, stories and tasks, and the backlog
after the beta).
