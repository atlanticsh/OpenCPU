# Licensing

OpenCPU is split into two licensing groups. Each crate states its license in
its `Cargo.toml` and carries the full text in its own `LICENSE` file.

## Core: Apache-2.0

The CPU translation core is licensed under the
[Apache License 2.0](LICENSE-APACHE):

| Crate | Role |
|---|---|
| `opencpu` | Umbrella crate |
| `opencpu-ir` | Intermediate representation |
| `opencpu-decode-riscv`, `opencpu-decode-aarch64`, `opencpu-decode-x86` | Instruction decoders |
| `opencpu-lift-riscv`, `opencpu-lift-aarch64`, `opencpu-lift-x86` | Lifters to the IR |
| `opencpu-opt` | IR optimizations |
| `opencpu-interp` | IR interpreter |
| `opencpu-backend-wasm`, `opencpu-backend-cranelift` | Code generation backends |

Examples, benchmarks and documentation are also Apache-2.0 unless a file says
otherwise.

## Platforms: AGPL-3.0 or commercial

The crates that turn the core into a running Linux environment are licensed
under the [GNU Affero General Public License v3.0 only](LICENSE-AGPL):

| Crate | Role |
|---|---|
| `opencpu-runtime` | Dispatcher, translation cache, guest memory interface |
| `opencpu-user` | User mode: Linux syscall layer, processes, file system |
| `opencpu-system` | System mode: full RISC-V machine |
| `opencpu-cli` | Command-line tool (it links `opencpu-user`) |

Anything that links these crates, including a WebAssembly build served to
browsers, is covered by the AGPL.

The browser runtime that Atlantic's SDK uses (the WebAssembly bindings,
formerly `opencpu-wasm` here), the image recipes, the network gateway and
the playground are Atlantic's proprietary products since 2026-12-09, kept
in a separate repository; the versions published here before that date
remain under the licenses they were published with. In short: if you distribute it, or let users
interact with a modified version over a network, you must offer them the
complete corresponding source code of your work under the AGPL.

### Commercial license

If you cannot meet the AGPL's terms (for example, to embed OpenCPU in a
closed-source product or service), a commercial license from Atlantic is
available for these crates. Contact the maintainers through the
[repository](https://github.com/atlanticsh/OpenCPU) to ask for one.

## Third-party software

Programs used in tests (BusyBox, Python and Alpine packages) keep their own
licenses. They are not part of the repository: scripts fetch them when needed.
See the README files next to those scripts.

## Contributions

Contributions require agreeing to the contributor license agreement described
in [CONTRIBUTING.md](CONTRIBUTING.md), so that the platform crates can stay
available under both the AGPL and the commercial license.

This file summarizes the licenses; the license texts themselves are
authoritative.
