# CPU requirements for the OpenCPU IR

This document maps **what a guest CPU can require** of a binary translator,
as a basis for designing the OpenCPU IR.

For each area, it describes what real architectures provide, where they
differ, what Cranelift (CLIF) supports and what the IR needs to represent.

The reference architectures are **x86-64**, **AArch64 (ARM64)** and
**RISC-V (RV64)**. ARM32/Thumb, MIPS and PowerPC appear where they illustrate
cases absent from the main three.

> Priority levels
> - **P0** — Required for the MVP (RV64I in user mode).
> - **P1** — Required to run real programs (libc, floating point, atomics).
> - **P2** — Required for full x86-64/ARM64 support or system mode.
> - **P3** — Uncommon cases needed only for particular guests.

---

## Table of contents

1. [Pipeline and responsibilities](#1-pipeline-and-responsibilities)
2. [Architectural state (registers)](#2-architectural-state-registers)
3. [Data types](#3-data-types)
4. [Integer operations](#4-integer-operations)
5. [Flags and condition codes](#5-flags-and-condition-codes)
6. [Memory](#6-memory)
7. [Control flow](#7-control-flow)
8. [Exceptions, traps and interrupts](#8-exceptions-traps-and-interrupts)
9. [Floating point](#9-floating-point)
10. [SIMD / vectors](#10-simd--vectors)
11. [Atomics and memory model](#11-atomics-and-memory-model)
12. [Execution and privilege modes](#12-execution-and-privilege-modes)
13. [System and miscellaneous instructions](#13-system-and-miscellaneous-instructions)
14. [Self-modifying code and translation cache](#14-self-modifying-code-and-translation-cache)
15. [User mode, syscalls and ABI](#15-user-mode-syscalls-and-abi)
16. [Decoder requirements](#16-decoder-requirements)
17. [Initial IR design proposal](#17-initial-ir-design-proposal)
18. [MVP scope](#18-mvp-scope)
19. [Open questions](#19-open-questions)

---

## 1. Pipeline and responsibilities

```
bytes ─► decoder ─► Inst (per-ISA enum) ─► lifter ─► OpenCPU IR ─► backend ─► host code
         (format)                         (semantics) (shared)    (Cranelift, interpreter, …)
```

| Stage | Responsibility | Outside its scope |
|---|---|---|
| Decoder | Bytes → structured instruction, length and decoding errors | Instruction semantics |
| Lifter | Instruction → sequence of IR operations with exact semantics | Host-specific details |
| IR | Representation of CPU concepts independent of guest and host | Architecture-specific details |
| Backend | IR → execution (CLIF, interpreter, Wasm…) | Guest architecture details |
| Runtime | CPU state, dispatcher, block cache, memory and syscalls | — |

---

## 2. Architectural state (registers)

### 2.1 General-purpose registers (GPRs) — P0

| | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| Count | 16 (`RAX`…`R15`) | 31 (`X0`…`X30`) + `SP`/`XZR` | 32 (`x0`…`x31`) |
| Width | 64 | 64 | 64 |
| Zero register | None | Encoding 31 means **either** `XZR` **or** `SP`, depending on the instruction | Reads of `x0` always return 0 and writes are discarded |
| Subregisters | `AL`, `AH`, `AX`, `EAX`, `RAX` | `Wn` is the low 32 bits of `Xn` | None, though `*W` operations use 32 bits |

**Partial write rules**

- **x86-64.** A 32-bit register write **clears** the high 32 bits. An 8-bit
  or 16-bit write **preserves** the remaining bits. `AH`/`BH`/`CH`/`DH`
  access bits 8 through 15.
- **AArch64.** A write to `Wn` **clears** the high 32 bits.
- **RV64.** `*W` instructions (`ADDW`, `SLLW`…) compute a 32-bit result and
  **sign-extend** it to 64 bits.

Register access in the IR needs a **width and an offset**
(`read_reg(RAX, bits=8, offset=8)` for `AH`) and an explicit write policy
(`zext`, `sext` or `merge`). The lifter resolves the zero register by
substituting the constant 0 for reads and discarding writes.

### 2.2 Program counter — P0

- x86-64 uses `RIP` for relative addressing (`[rip+disp]`) and keeps it
  outside the GPR set.
- AArch64 uses `PC` in `ADR`/`ADRP` and literal loads and keeps it outside
  the GPR set.
- ARM32 (P3) exposes `R15` as a GPR. Reading the PC returns `address + 8`
  (ARM) or `+ 4` (Thumb).
- RV64 uses `pc` in `AUIPC` and keeps it outside the GPR set.

Each IR instruction must carry its **guest address**. The current PC is a
translation-time constant and is written to CPU state only at block exits
and exception points.

### 2.3 Stack pointer — P0

- x86 has an ordinary GPR, `RSP`, that `PUSH`/`POP`/`CALL`/`RET` use
  implicitly.
- AArch64 has a separate `SP` with a 16-byte alignment requirement that
  can cause a fault.
- RISC-V uses `x2` by convention, with ordinary GPR behavior in hardware.

### 2.4 Floating-point and vector registers — P1

| | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| Scalar FP | XMM (SSE) + x87 stack (`ST0`…`ST7`, 80 bits) | `V0`…`V31` (viewed as `Bn/Hn/Sn/Dn/Qn`) | `f0`…`f31` (F/D) |
| Vector | `XMM` 128, `YMM` 256, `ZMM` 512 + `K0`…`K7` (AVX-512 masks) | `V0`…`V31` 128 bits (NEON), `Z`/`P` (SVE, variable width) | `v0`…`v31` (RVV, variable `VLEN`) |
| Control and status | `MXCSR`, x87 control and status words | `FPCR`, `FPSR` | `fcsr` (`frm` + `fflags`) |

Scalar writes to vector registers follow architecture-specific rules.

- Legacy SSE preserves the high bits of XMM. VEX (AVX) clears the upper
  bits up to the maximum width.
- AArch64 scalar operations clear the remaining bits of `Vn`.
- RISC-V stores `f32` values in 64-bit registers using **NaN-boxing** (all
  high bits set to 1). Reading an improperly boxed `f32` yields the
  canonical NaN.

### 2.5 System and special registers — P2

- x86 has segment registers (`FS`/`GS` bases are essential for TLS even
  in user mode), `CR0`–`CR4`, MSRs and `DR0`–`DR7`.
- AArch64 has `TPIDR_EL0` (TLS, P1), `NZCV`, `DAIF`, `SCTLR_ELx`,
  `TTBRx`, `CNTVCT_EL0` and others.
- RISC-V uses CSRs, including `cycle`, `time` and `instret` in user mode,
  and `mstatus` and `satp` in system mode.

The IR needs **system register** reads and writes by ID, with a helper for
side effects such as invalidating the TLB when writing `satp`.

### 2.6 Banked registers by mode — P3

ARM32 has banked registers by mode (FIQ, IRQ…). AArch64 has `SP_ELx` and
`ELR_ELx` per exception level. These matter only in system mode.

---

## 3. Data types

| Type | Use | CLIF support |
|---|---|---|
| `i1`/bool | Comparison results, flags | Use `i8` because CLIF has no `i1` |
| `i8`, `i16`, `i32`, `i64` | Integers | Yes |
| `i128` | `MUL` with a 128-bit result, `CMPXCHG16B`, register pairs | Yes (partial in some backends) |
| `f16`, `bf16` | ARMv8.2 FP16, AVX-512 FP16, Zfh | Limited support, may require a helper |
| `f32`, `f64` | Standard FP | Yes |
| `f80` | x87 extended precision | Requires soft-float (P2) |
| `v128` (`i8x16`, `i32x4`, `f64x2`…) | SSE, NEON | Yes |
| `v256`, `v512` | AVX, AVX-512 | Split into 2× or 4× `v128` |
| Variable-width vectors | SVE, RVV | Fix `VLEN` at translation time |

The IR needs its own type system, including `f80` and wide vectors. The
backend chooses how to lower them using native instructions, decomposition
or helpers.

---

## 4. Integer operations

### 4.1 Basic arithmetic and logic — P0

`add`, `sub`, `neg`, `and`, `or`, `xor`, `not`, `andn`, signed and
unsigned comparisons, `select`/`cmov`, `zext`, `sext` and `trunc`.

Carry and borrow variants include `ADC`/`SBB` (x86) and `ADC`/`SBC` (ARM).
RISC-V has no corresponding variants. CLIF has `iadd_carry`,
`isub_borrow`, `uadd_overflow` and `sadd_overflow`.

### 4.2 Shifts and rotations — P0

Architectures apply different **shift count masks**.

| | Count used | Zero count |
|---|---|---|
| x86 | `& 31` for 32 bits and `& 63` for 64 bits. 8-bit and 16-bit operations also use `& 31` | **Flags are unchanged** |
| AArch64 | Count modulo width | — |
| RV64 | Low 6 bits (`SLL`) or low 5 bits (`SLLW`) | — |
| CLIF `ishl`/`ushr`/`sshr` | Count modulo type width | — |

x86 `SHL r8, 9` shifts by 9 and yields 0. CLIF would shift by 1. The lifter
must emit the count masking explicitly where the guest rules differ from
CLIF's.

Rotate through carry (`RCL`/`RCR`), double shifts (`SHLD`/`SHRD`), ARM
`EXTR` and bit-field operations (`BFI`, `UBFX`, `SBFX`, `BFXIL`) are
P1/P2.

### 4.3 Multiplication and division — P0/P1

| Case | x86-64 | AArch64 | RV64 |
|---|---|---|---|
| High half of product | One-operand `MUL`/`IMUL` → `RDX:RAX` | `UMULH`/`SMULH` | `MULH`/`MULHU`/`MULHSU` |
| Division by zero | **`#DE` exception** | Result **0** | Quotient **all ones**, remainder = dividend |
| `INT_MIN / -1` | **`#DE` exception** | `INT_MIN` | Quotient `INT_MIN`, remainder 0 |
| 128/64 division | `DIV` uses `RDX:RAX` | No | No |

**CLIF division traps** on division by zero (`sdiv`/`udiv`) and signed
overflow (`INT_MIN / -1` in `sdiv`). For ARM and RISC-V, the lifter must
emit the check and a `select` for the architecturally defined result. For
x86, the IR must raise a precise guest exception before a host trap can occur.

### 4.4 Bit manipulation — P1

`clz`, `ctz`, `popcnt`, `bswap`, `bitrev` (ARM `RBIT`), `BSF`/`BSR`
(x86 leaves the result **undefined** on input 0 and sets ZF=1),
`LZCNT`/`TZCNT`, BMI1/BMI2 (`PDEP`/`PEXT` need a helper), and Zba/Zbb/Zbs
(RISC-V). CRC32 and AES/SHA variants use helpers.

### 4.5 Undefined guest behavior — P1

Some instructions have results that the specification leaves undefined,
such as x86 `MUL` flags and `BSF` with input 0. Choose and document **one**
fixed behavior to make execution deterministic, preferably matching the
most common hardware (Intel or AMD).

---

## 5. Flags and condition codes

### 5.1 Architecture models — P0 (ARM/x86), N/A (RISC-V)

| | Flags | What sets them |
|---|---|---|
| x86 | `CF`, `PF`, `AF`, `ZF`, `SF`, `OF`, `DF` (+ `IF`, `TF`…) | Almost every arithmetic and logical instruction, with rules that vary by instruction |
| AArch64 | `N`, `Z`, `C`, `V` | Flag-setting variants (`ADDS`, `SUBS`, `ANDS`, `CMP`…) |
| RISC-V | None | Comparisons produce values (`SLT`) or are part of the branch (`BEQ`) |
| PowerPC (P3) | `CR0`–`CR7`, `XER` (`SO`, `OV`, `CA`) | Instructions with `.` and `o` |

The carry flags have opposite meanings for subtraction. ARM sets `C` when
there is **no borrow**, and x86 sets `CF` when there **is a borrow**.

On x86, `INC`/`DEC` preserve `CF`, zero-count shifts preserve every flag,
and logical operations clear `CF`/`OF`. Programs rarely read `AF` (carry
from bit 3) or `PF` (parity of the low byte), but both must be correct
when read.

### 5.2 Lazy flags — P1

Computing every flag for every instruction is expensive. QEMU, Rosetta and
Box64 use a standard approach.

1. Save `(op, operand_a, operand_b, result, width)` from the last instruction
   that defines flags.
2. Compute each flag only when it is read. For example, `JZ` needs only `ZF`.
3. Run **liveness analysis** within the block and omit computation for flags
   overwritten before a read.
4. Fuse `CMP + Jcc` into an `icmp` and `brif` in CLIF.

The IR needs high-level flag operations, such as
`set_flags(kind=Sub, a, b, res, width)` and `cond(Cond::SignedLess)`. An IR
optimization pass determines which flags must be materialized.

### 5.3 Conditions — P0

x86 has 16 conditions (`O`, `NO`, `B`, `AE`, `E`, `NE`, `BE`, `A`,
`S`, `NS`, `P`, `NP`, `L`, `GE`, `LE`, `G`). ARM has 16 (`EQ`…`AL`,
`NV`). A shared IR `Cond` enum defined in terms of flags covers both.

---

## 6. Memory

### 6.1 Basic accesses — P0

- Sizes are 1, 2, 4, 8 and 16 bytes (32 or 64 for AVX).
- Loads can zero-extend or sign-extend (`LB` vs. `LBU`, `LDRSB` vs. `LDRB`).
- The **lifter resolves** addressing modes into explicit arithmetic
  (base + index × scale + displacement, and ARM pre- or post-increment).
- x86 memory operands in arithmetic instructions (`ADD [mem], reg`)
  become load, operation and store in the IR.

### 6.2 Endianness — P0 (LE), P3 (BE)

x86, ARM64 in typical configurations, and RISC-V are little-endian.
PowerPC, MIPS BE, s390x and SPARC are big-endian. CLIF has an endianness
flag in `MemFlags`. The IR must mark the byte order of each access to
support both.

### 6.3 Alignment — P1

x86 allows unaligned accesses with exceptions such as `MOVAPS` and
`CMPXCHG16B`. AArch64 allows them in most cases, but atomics require
alignment. RISC-V can trap or emulate unaligned accesses. The IR must
carry the **alignment guarantee** of the access so that the backend can
choose the right instruction and fault when the guest requires it.

### 6.4 Guest-to-host address translation — P0/P2

| Strategy | Phase | Cost |
|---|---|---|
| Identity / base + offset (one large `mmap`) | P0 | One addition per access |
| Base + offset with guards (reserved region, faults via SIGSEGV) | P1 | ~0 |
| Guest page table (soft-MMU with a TLB) | P2 (system mode) | One lookup per access |

The IR uses **guest addresses**. The backend or runtime translates them
so that the address translation strategy can change independently of the
lifters.

### 6.5 String and repeat instructions — P2

x86 `REP MOVSB/STOSB/CMPSB/SCASB` use implicit loops that depend on `RCX` and
`DF`. Exceptions can interrupt them midway, and the state must reflect
partial progress. Use a helper or an explicit loop in the IR.

### 6.6 MMIO — P2

In system mode, the soft-MMU routes accesses to device addresses to the
hardware emulation code.

---

## 7. Control flow

### 7.1 Branch types — P0

| Type | Example | Handling |
|---|---|---|
| Direct unconditional | `JMP rel`, `B`, `JAL` | Known target allows block chaining |
| Direct conditional | `Jcc`, `B.cond`, `BEQ` | Two known targets |
| Indirect | `JMP reg`, `BR`, `JALR` | Look up the translation cache at runtime |
| Call | `CALL`, `BL`, `JAL ra` | Branch and write the return address |
| Return | `RET` | Indirect, with an optional return stack for prediction |
| Compare and branch | `CBZ`, `TBZ`, `BEQ` | The condition is part of the instruction and uses no flags |

The IR distinguishes `Jump(const)`, `Branch(cond, t, f)`,
`JumpIndirect(value)` and `Exit(reason)`. `Call` and `Return` **hints**
enable optimizations such as a shadow return stack.

### 7.2 Translation blocks — P0

- A block starts at a guest address and ends at the first control-flow
  instruction, a page boundary or a size limit.
- Direct block chaining between blocks with fixed targets is P1.
- Superblocks or traces that follow branches to form larger regions are P2.

### 7.3 Special cases — P3

- **Delay slots** (MIPS, SPARC). The instruction after a branch executes
  before the branch takes effect.
- **Conditional execution.** In ARM32, almost every instruction has a
  condition. Thumb uses `IT` blocks.
- **ARM/Thumb interworking.** Bit 0 of the target selects the instruction set.
- **x86 `LOOP`/`JECXZ`.** The branch condition depends on a register.

---

## 8. Exceptions, traps and interrupts

### 8.1 Sources of synchronous exceptions — P0/P1

| Source | Examples |
|---|---|
| Invalid or unimplemented instruction | `UD2`, unknown opcode |
| Memory fault | Unmapped page, protection, misalignment |
| Arithmetic | x86 `#DE`, FP with unmasked exceptions |
| System call | `SYSCALL`, `SVC`, `ECALL` |
| Breakpoint / debugging | `INT3`, `BRK`, `EBREAK` |
| Privileged instruction in user mode | `HLT`, `MSR`, `CSRW` |

### 8.2 Precise exceptions — P1

When an instruction faults midway through a block, the guest state must
reflect **exactly** the preceding instructions, and the PC must point to
the faulting instruction. There are two approaches.

1. **Write back registers before each operation that can fault.** This is
   simpler and slower.
2. **Recovery table**, as in QEMU. Map host code offsets to guest PCs and
   reconstruct the state in the signal handler. This is faster and more
   complex.

The IR must mark **which operations can fault** and which guest instruction
they belong to so the backend can generate synchronization points.

### 8.3 Asynchronous interrupts — P2

In system mode, timers and devices generate interrupts. The usual approach
is to check a pending-interrupt flag **at the start of each block** (or on
backward branches for long loops) and exit to the dispatcher.

In user mode, the equivalent is delivering **POSIX signals** to the guest.

---

## 9. Floating point

### 9.1 Operations — P1

`fadd`, `fsub`, `fmul`, `fdiv`, `fsqrt`, `fma`, `fmin`/`fmax`, `fabs`,
`fneg`, `fcopysign`, ordered and unordered comparisons, int↔float and
float↔float conversions, and rounding to integers (`floor`, `ceil`,
`trunc`, `nearest`).

### 9.2 Behavioral differences

| Behavior | x86 SSE | AArch64 | RISC-V | CLIF |
|---|---|---|---|---|
| Generated NaN | `0xFFC00000` (negative, "QNaN indefinite") | Propagates input NaN, or returns `0x7FC00000` if `FPCR.DN` is set | Always canonical `0x7FC00000` | Unspecified |
| Out-of-range float-to-int conversion | `0x80000000` ("integer indefinite") | Saturates | Saturates (NaN → maximum) | `fcvt_to_sint` (trap) or `_sat` |
| `min`/`max` with NaN or ±0 | `MINSS` returns the second operand | IEEE / `FMINNM` | IEEE 754-2019 `minimumNumber` | CLIF's own `fmin`/`fmax` |
| Subnormals | `FTZ`/`DAZ` in `MXCSR` | `FPCR.FZ` | Always IEEE | Depends on the host |

The lifter must correct guest-specific results explicitly, for example by
emitting a `select` for x86's integer indefinite result.

### 9.3 Rounding mode — P1/P2

- x86 sets it dynamically in `MXCSR`, and AArch64 in `FPCR`. RISC-V sets
  it dynamically in `frm` **or statically per instruction**.
- **CLIF arithmetic operations provide no rounding-mode control.**

Options are to assume round-to-nearest and fail or warn for other modes
(MVP), change the host mode through a helper on entry to and exit from
translated code, or use soft-float.

### 9.4 FP exception flags — P2

`MXCSR`, `FPSR` and `fflags` accumulate `inexact`, `underflow`, `overflow`,
`div-by-zero` and `invalid`. CLIF does not expose these flags. We need a
helper, access to the host FP state, or soft-float for the rare cases where
the guest reads them.

### 9.5 x87 — P2

x87 has a stack of eight 80-bit registers, with a tag word and a top-of-stack
pointer. Preserving extended precision requires **soft-float**, for example
the `softfloat` or `rustc_apfloat` crate. Many emulators default to `f64`
and accept the loss of precision.

---

## 10. SIMD / vectors

### 10.1 Scope — P2

- **SSE through SSE4.2 and NEON.** The 128-bit vectors map well to CLIF
  vector types.
- **AVX/AVX2.** Split 256-bit vectors into two 128-bit vectors.
- **AVX-512.** Split 512-bit vectors and handle mask registers. Consider
  deferring support initially.
- **SVE/RVV.** Fix the variable `VLEN` at translation time (for example, 128).

### 10.2 Difficult operations

Arbitrary shuffles (`PSHUFB`, `TBL`), horizontal operations, saturating
operations (`PADDUSB`, `UQADD`), `PMOVMSKB`, string operations
(`PCMPISTRI`) and cryptography (`AESENC`, `SHA256`) often require sequences
of instructions or helpers because they have no direct CLIF equivalent.

The IR needs relatively high-level vector operations for per-lane
computation, shuffling, reduction and saturation. Those primitives can
express the instructions of each ISA.

---

## 11. Atomics and memory model

### 11.1 Primitives — P1

| | x86-64 | AArch64 | RISC-V |
|---|---|---|---|
| CAS | `LOCK CMPXCHG`, `CMPXCHG16B` | `CAS` (LSE) or `LDXR`/`STXR` | `LR`/`SC` (A), `AMOCAS` (Zacas) |
| RMW | `LOCK ADD/XADD/AND/…`, `XCHG` | `LDADD`, `SWP`… (LSE) | `AMOADD`, `AMOSWAP`… |
| Barriers | `MFENCE`, `LFENCE`, `SFENCE` | `DMB`, `DSB`, `ISB`, `LDAR`/`STLR` | `FENCE`, `.aq`/`.rl` |

CLIF has `atomic_load`, `atomic_store`, `atomic_rmw`, `atomic_cas` and
`fence`.

### 11.2 LL/SC → CAS — P1

CLIF lacks `LDXR`/`STXR` and `LR`/`SC`. The usual translation uses CAS,
so `SC` succeeds if the value still matches the one read by `LR`. This
has the **ABA problem**, which most emulators accept. The IR should have
dedicated `load_reserved` and `store_conditional` operations so the backend
can choose how to implement them.

### 11.3 Memory model — P1/P2

- x86 uses **TSO** (strong). ARM and RISC-V use **weak** models (RVWMO on
  RISC-V).
- **Weak guest → strong host** (ARM → x86) is safe. Barriers become no-ops
  or `mfence`.
- **Strong guest → weak host** (x86 → ARM) requires acquire/release
  semantics or barriers on every load and store. This is expensive.
  Alternatives include hardware TSO mode (Apple Silicon) and heuristics
  that enforce ordering only for shared memory.

The IR must declare the **ordering** of each access (`relaxed`, `acquire`,
`release`, `seq_cst`) and the guest memory model so the backend can insert
the right barriers for the host.

### 11.4 Guest multithreading — P1

Multithreaded guests require per-thread CPU state, a shared thread-safe
translation cache and correct atomics. These are runtime architecture
decisions to make early.

---

## 12. Execution and privilege modes

| Architecture | Modes | Relevance |
|---|---|---|
| x86 | Real (16), protected (32), long (64), compatibility, SMM, rings 0–3 | User mode needs 64-bit and possibly 32-bit support. System mode needs all modes |
| ARM | AArch64 / AArch32 (ARM + Thumb), EL0–EL3 | User mode uses AArch64 EL0 |
| RISC-V | M, S, U (+ H) | User mode uses U |

The current mode affects **decoding** (x86 16/32/64, ARM/Thumb) and
**semantics** (default operand and address widths). The translation cache
needs to be keyed by `(pc, mode)`.

---

## 13. System and miscellaneous instructions

| Category | Examples | Suggested handling | Priority |
|---|---|---|---|
| Identification | `CPUID`, `MRS MIDR_EL1`, `misa` | Helper that reports **emulated** features | P1 |
| Time and counters | `RDTSC`, `CNTVCT_EL0`, `rdcycle`, `rdtime`, `rdinstret` | Helper using the host clock | P1 |
| Hints | `NOP`, `PAUSE`, `YIELD`, `PREFETCH` | No-op | P0 |
| Wait | `HLT`, `WFI`, `WFE` | Exit to the runtime | P2 |
| Cache | `CLFLUSH`, `DC CIVAC`, `IC IVAU`, `FENCE.I` | No-op or invalidate the translation cache | P1 |
| TLB / MMU | `INVLPG`, `TLBI`, `SFENCE.VMA` | Invalidate the software TLB | P2 |
| Random numbers | `RDRAND`, `RNDR`, Zkr | Helper | P2 |
| TLS | `FS`/`GS` base, `TPIDR_EL0`, `tp` | Field in CPU state | P1 |

The IR needs a generic `call_helper(id, args) -> ret` operation that
describes whether it reads state, writes state or can raise an exception.

---

## 14. Self-modifying code and translation cache

- x86 guarantees coherence between writes to code and execution without
  an explicit instruction. Detect writes to pages that have already been
  translated.
- ARM and RISC-V require explicit maintenance (`IC IVAU` + `ISB`,
  `FENCE.I`). Use that signal to invalidate translations.
- A common technique is to mark guest pages containing translated code
  read-only and invalidate the page's blocks on a write fault.
- Guest JITs (JavaScript, Java) exercise this path heavily.
- **Instructions that cross a page boundary** make the block depend on
  both pages.

---

## 15. User mode, syscalls and ABI

A **user-mode** target like `qemu-user`, Box64 or Rosetta needs the
following components.

- **ELF loader** (P0) to map segments and build the initial stack (`argc`,
  `argv`, `envp`, `auxv`).
- **Syscall translation** (P0/P1) for architecture-specific numbers, struct
  layouts (`stat`, `sigaction`) and guest-to-host pointers.
- **Signals** (P1) to deliver host signals to the guest and build the guest
  signal frame.
- **Threads** (`clone`, P1), **`mmap`/`brk`** (P0) and **`vDSO`** (P2).
- **Libraries.** Run the guest libc for simplicity, or *thunk* to the host
  libc for better performance at much higher complexity (P3).

In **system mode**, emulated devices, an MMU, interrupts and firmware let
the guest kernel handle these responsibilities.

---

## 16. Decoder requirements

| Requirement | Detail | Priority |
|---|---|---|
| Pure interface | `decode(bytes, addr, mode) -> Result<(Inst, len), DecodeError>` | P0 |
| Variable length | x86 uses 1–15 bytes, RISC-V uses 2 (C) or 4, ARM64 always uses 4, and Thumb uses 2 or 4 | P0 |
| Distinct errors | Invalid opcode and insufficient bytes (end of page or buffer) | P0 |
| Mode-dependent decoding | x86 16/32/64, ARM/Thumb, enabled RISC-V extensions | P1 |
| Configurable extensions | Reject instructions from extensions that are disabled (for example, `V`) | P1 |
| Disassembler | `Display` for `Inst`, with output comparable to `objdump` | P0 |
| Tests | Large-scale comparisons with `objdump`/`llvm-mc` and fuzzing | P0 |
| Performance | Low priority because each block is decoded once and then cached | — |

---

## 17. Initial IR design proposal

This is a draft for discussion. Names are provisional.

> The first implementation in `crates/opencpu-ir` covered integers and
> differed from the proposal below as follows.
>
> - **SSA per block** lets subsequent guest instructions in the same
>   block reuse values.
> - **Blocks have no internal control flow.** Conditional results use
>   `select`, and conditional exceptions use `trap_if`.
> - **`WriteReg` writes only the bytes of the value at the given offset.**
>   The lifter performs conversions before a full-width write to clear
>   or extend the rest of the register, without a separate
>   `zext`/`sext`/`merge` policy on the write.
> - **The `bool` type** represents comparisons and conditions explicitly.
> - **Division has a precondition.** The lifter must rule out a zero
>   divisor and `MIN / -1` because guests define those cases differently.
> - **Shifts and rotations** use the count modulo the width, as in Wasm
>   and Cranelift.
> - **`Exit`** covers `Syscall` and `Halt` with a reason (`syscall`,
>   `breakpoint`, `sync_icache`) and the addresses `pc` and `next_pc`.
> - **Floating point, vectors, flags, atomics, LR/SC and `CallHelper`**
>   were deferred until a guest needed them.

### 17.1 Structure

```
Block {
    guest_start: u64,
    mode: ExecMode,
    insts: Vec<GuestInst>,       // one entry per guest instruction
    exit: Terminator,
}

GuestInst {
    addr: u64,
    len: u8,
    ops: Vec<Op>,                // IR operations for this instruction
}
```

Grouping by guest instruction provides the mapping needed for precise
exceptions and debugging.

### 17.2 Values and types

- Numbered temporaries (`t0`, `t1`…) are assigned once **within a guest
  instruction**.
- The types are `I8`, `I16`, `I32`, `I64`, `I128`, `F32`, `F64`, `F80`,
  `V128`, `V256` and `V512`.

### 17.3 Operation categories

| Category | Operations |
|---|---|
| State | `ReadReg{reg, ty, offset}`, `WriteReg{reg, value, policy: Zext\|Sext\|Merge}`, `ReadSysReg`, `WriteSysReg` |
| Constants | `Const{ty, value}`, `GuestPc` |
| Integer | `Add`, `Sub`, `Mul`, `MulHi{signed}`, `Div{signed}`, `Rem{signed}`, `And`, `Or`, `Xor`, `Not`, `Shl`, `Shr{signed}`, `Rotl`, `Rotr`, `Clz`, `Ctz`, `Popcnt`, `Bswap`, `Zext`, `Sext`, `Trunc`, `Cmp{cond}`, `Select` |
| Flags | `SetFlags{kind, a, b, result, width}`, `GetFlag{flag}`, `EvalCond{cond}` |
| Memory | `Load{ty, addr, ext, endian, align, order}`, `Store{…}`, `LoadReserved`, `StoreConditional`, `AtomicRmw{op}`, `AtomicCas`, `Fence{kind}` |
| FP | `FAdd`, `FSub`, `FMul`, `FDiv`, `FSqrt`, `FMa`, `FMin`/`FMax{semantics}`, `FCmp`, `FCvt{from, to, rounding, saturate}`, `FRound{mode}` |
| Vector | Generic per-lane operations, `Shuffle`, `Splat`, `ExtractLane`, `InsertLane`, `Reduce`, `SatAdd`/`SatSub` |
| Exceptions | `TrapIf{cond, kind}`, `Raise{kind}` |
| Helpers | `CallHelper{id, args, effects}` |

### 17.4 Terminators

```
Terminator =
    Jump(u64)
  | Branch { cond, taken: u64, not_taken: u64 }
  | JumpIndirect { target, hint: None | Call | Return }
  | Syscall { next_pc }
  | Exception { kind }
  | Halt
```

### 17.5 Principles

1. **The backend constructs global SSA.** Cranelift's `FunctionBuilder`
   handles it.
2. **Semantics are complete and explicit.** The lifter emits shift masks,
   division checks and FP corrections so the backend can execute the IR
   without inferring guest rules.
3. **The IR is host-independent.** It uses guest addresses and leaves
   address translation and barriers to the backend or runtime.
4. **Optimize before lowering to CLIF.** Eliminate dead flags, propagate
   constants and remove redundant register reads and writes in the IR.

---

## 18. MVP scope

Run a static **RV64I Linux user-mode binary** natively on the host through
Cranelift.

- [ ] RV64I decoder (+ disassembler + tests against `objdump`)
- [ ] IR with registers, constants, integers, loads and stores, and terminators
- [ ] RV64I → IR lifter
- [ ] Cranelift backend (JIT) with `CpuState` and `x0` resolved in the lifter
- [ ] Runtime with dispatcher and block cache (`pc → fn`)
- [ ] Guest memory using base + offset in one `mmap`
- [ ] Static ELF loader
- [ ] Minimal syscalls (`write`, `exit`, `exit_group`, `brk`, `mmap`)
- [ ] End-to-end test with "hello world" compiled using `riscv64-linux-gnu-gcc -static`

The next steps are M (multiply and divide), A (atomics), C (compressed
instructions) and F/D (floating point), leading to full RV64GC, then
AArch64 and x86-64.

---

## 19. Open questions

1. **User mode, system mode or both?** The choice changes the runtime
   substantially (syscalls or devices and an MMU).
2. **Which hosts?** Only x86-64 and AArch64 (Cranelift backends), or also
   Wasm (a separate backend)?
3. **What FP fidelity?** Exact (soft-float where needed) or fast (host FP
   with the main corrections)?
4. **Are big-endian guests** in scope?
5. **Guest multithreading** from the start or later?
6. **How granular should the SIMD IR be?** Generic operations or
   operations that mirror individual instructions?
7. **How should precise exceptions work?** Early register writeback
   (simple) or a recovery table (fast)?
8. **Should the IR interpreter** serve as a second backend for tests and
   Cranelift validation?
