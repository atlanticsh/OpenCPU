//! A guest process: its memory, registers and execution loop.

use std::collections::HashMap;
use std::fmt;

use opencpu_decode_riscv::Reg;
use opencpu_interp::{BlockExit, InterpError, Interpreter, Memory, RegFile};
use opencpu_ir::{Block, ExitReason, TrapKind};
use opencpu_lift_riscv::{CYCLE, DEFAULT_MAX_INSTS, REGS, TIME, lift_block, reg_id};

use crate::elf::{self, LoadError, LoadedElf};
use crate::fd::FdTable;
use crate::fs::{Fs, Ino, ROOT};
use crate::host::Host;
use crate::memory::{GuestMemory, PAGE_SIZE};
use crate::syscall::{self, SyscallResult};
use crate::tty::Tty;

/// Top of the initial stack.
pub(crate) const STACK_TOP: u64 = 0x40_0000_0000;
/// Size of the initial stack mapping.
pub(crate) const STACK_SIZE: u64 = 8 << 20;
/// Anonymous `mmap` regions are placed downward from here.
pub(crate) const MMAP_TOP: u64 = 0x20_0000_0000;
/// Process and thread id reported to the guest.
pub(crate) const PID: u64 = 1000;

/// A Linux signal that ended the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// `SIGILL`: illegal or unsupported instruction.
    Ill,
    /// `SIGTRAP`: breakpoint.
    Trap,
    /// `SIGBUS`: misaligned atomic access.
    Bus,
    /// `SIGFPE`: arithmetic exception.
    Fpe,
    /// `SIGSEGV`: access to unmapped memory.
    Segv,
    /// `SIGINT`: Ctrl-C on the terminal.
    Int,
    /// `SIGQUIT`: Ctrl-\ on the terminal.
    Quit,
}

impl Signal {
    /// The Linux signal number.
    pub const fn number(self) -> i32 {
        match self {
            Signal::Ill => 4,
            Signal::Trap => 5,
            Signal::Bus => 7,
            Signal::Fpe => 8,
            Signal::Segv => 11,
            Signal::Int => 2,
            Signal::Quit => 3,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Signal::Ill => "SIGILL",
            Signal::Trap => "SIGTRAP",
            Signal::Bus => "SIGBUS",
            Signal::Fpe => "SIGFPE",
            Signal::Segv => "SIGSEGV",
            Signal::Int => "SIGINT",
            Signal::Quit => "SIGQUIT",
        }
    }
}

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It called `exit`/`exit_group` with this status.
    Code(i32),
    /// It was killed by a signal, raised by the instruction at `pc`.
    Signal { signal: Signal, pc: u64 },
}

impl Exit {
    /// The status a shell would report: the exit code, or 128 + the signal
    /// number.
    pub fn status(self) -> i32 {
        match self {
            Exit::Code(code) => code & 0xff,
            Exit::Signal { signal, .. } => 128 + signal.number(),
        }
    }
}

impl fmt::Display for Exit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exit::Code(code) => write!(f, "exited with status {code}"),
            Exit::Signal { signal, pc } => {
                write!(f, "killed by {} at pc {pc:#x}", signal.name())
            }
        }
    }
}

/// What [`Process::step`] stopped on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepStatus {
    /// Ran its whole budget of blocks; call `step` again to continue.
    Running,
    /// Waiting for input: a `read` found none and the host returned
    /// [`WOULD_BLOCK`](crate::WOULD_BLOCK). Call `step` again when there is
    /// input; the `read` then starts over.
    Blocked,
    /// The process has exited.
    Exited(Exit),
}

/// A guest process loaded from a static Linux RV64 executable.
pub struct Process {
    pub(crate) mem: GuestMemory,
    pub(crate) regs: RegFile,
    pub(crate) pc: u64,
    pub(crate) brk_start: u64,
    pub(crate) brk: u64,
    pub(crate) mmap_next: u64,
    pub(crate) tty: Tty,
    pub(crate) fs: Fs,
    pub(crate) fds: FdTable,
    pub(crate) cwd: Ino,
    pub(crate) umask: u32,
    cache: HashMap<u64, Block>,
    interp: Interpreter,
    exit: Option<Exit>,
    blocked: bool,
    blocks_executed: u64,
    instructions_executed: u64,
}

impl Process {
    /// Loads `elf` and builds the initial stack as Linux does: `argv`, `envp`
    /// and the auxiliary vector. `random` fills `AT_RANDOM` (16 bytes the C
    /// library uses as a seed). The process gets a minimal file system
    /// ([`Fs::new`]) and starts in `/`.
    pub fn load(
        elf: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        random: [u8; 16],
    ) -> Result<Process, LoadError> {
        Process::load_with_fs(Fs::new(), ROOT, elf, argv, envp, random)
    }

    /// Like [`load`](Self::load), with the file system `fs` and the working
    /// directory `cwd` (an inode of `fs`).
    pub fn load_with_fs(
        fs: Fs,
        cwd: Ino,
        elf: &[u8],
        argv: &[&[u8]],
        envp: &[&[u8]],
        random: [u8; 16],
    ) -> Result<Process, LoadError> {
        let mut mem = GuestMemory::new();
        let loaded = elf::load(elf, &mut mem)?;
        mem.map(STACK_TOP - STACK_SIZE, STACK_SIZE);
        let sp = build_stack(&mut mem, &loaded, argv, envp, random);

        let mut regs = RegFile::new(&REGS);
        regs.set(reg_id(Reg::SP), u128::from(sp));
        Ok(Process {
            mem,
            regs,
            pc: loaded.entry,
            brk_start: loaded.end,
            brk: loaded.end,
            mmap_next: MMAP_TOP,
            tty: Tty::default(),
            fs,
            fds: FdTable::standard(),
            cwd,
            umask: 0o022,
            cache: HashMap::new(),
            interp: Interpreter::new(),
            exit: None,
            blocked: false,
            blocks_executed: 0,
            instructions_executed: 0,
        })
    }

    /// Runs until the process exits. Meant for hosts whose `read` waits for
    /// input; with a host that returns [`WOULD_BLOCK`](crate::WOULD_BLOCK),
    /// use [`step`](Self::step).
    pub fn run(&mut self, host: &mut dyn Host) -> Result<Exit, InterpError> {
        loop {
            if let StepStatus::Exited(exit) = self.step(host, 100_000)? {
                return Ok(exit);
            }
        }
    }

    /// Runs at most `max_blocks` blocks, stopping early if the process
    /// exits or waits for input. Lets a caller (a browser event loop)
    /// interleave other work.
    pub fn step(
        &mut self,
        host: &mut dyn Host,
        max_blocks: u64,
    ) -> Result<StepStatus, InterpError> {
        self.blocked = false;
        for i in 0..max_blocks {
            if let Some(exit) = self.exit {
                return Ok(StepStatus::Exited(exit));
            }
            if i % 4096 == 0 {
                self.update_counters(host);
            }
            self.run_block(host)?;
            if self.blocked {
                return Ok(StepStatus::Blocked);
            }
        }
        Ok(match self.exit {
            Some(exit) => StepStatus::Exited(exit),
            None => StepStatus::Running,
        })
    }

    /// The guest's address space.
    pub fn memory(&self) -> &GuestMemory {
        &self.mem
    }

    /// The guest's file system.
    pub fn fs(&self) -> &Fs {
        &self.fs
    }

    /// The guest's file system, to add or inspect files between steps.
    pub fn fs_mut(&mut self) -> &mut Fs {
        &mut self.fs
    }

    /// The next guest instruction to run.
    pub fn pc(&self) -> u64 {
        self.pc
    }

    /// Value of a guest integer register.
    pub fn reg(&self, reg: Reg) -> u64 {
        self.regs.get(reg_id(reg)) as u64
    }

    /// Blocks run so far.
    pub fn blocks_executed(&self) -> u64 {
        self.blocks_executed
    }

    /// Guest instructions run so far (counting whole blocks; a block cut
    /// short by a fault counts in full).
    pub fn instructions_executed(&self) -> u64 {
        self.instructions_executed
    }

    /// Distinct blocks translated so far (since the last flush).
    pub fn blocks_translated(&self) -> usize {
        self.cache.len()
    }

    /// Refreshes the `time` (10 MHz, from the host's monotonic clock) and
    /// `cycle`/`instret` (blocks run) counters the guest reads with `rdtime`
    /// and `rdcycle`.
    fn update_counters(&mut self, host: &mut dyn Host) {
        if let Some((sec, nsec)) = host.clock(1) {
            let ticks = (sec as u64).wrapping_mul(10_000_000) + (nsec as u64) / 100;
            self.regs.set(TIME, u128::from(ticks));
        }
        self.regs.set(CYCLE, u128::from(self.blocks_executed));
    }

    /// Drops every translated block, after code may have changed.
    pub(crate) fn flush_translations(&mut self) {
        self.cache.clear();
    }

    fn run_block(&mut self, host: &mut dyn Host) -> Result<(), InterpError> {
        let pc = self.pc;
        let mem = &self.mem;
        let block = self
            .cache
            .entry(pc)
            .or_insert_with(|| lift_block(pc, DEFAULT_MAX_INSTS, |a| mem.fetch_u16(a)));
        let outcome = self.interp.run(block, &mut self.regs, &mut self.mem)?;
        self.blocks_executed += 1;
        self.instructions_executed += block.insts.len() as u64;

        let kill = |signal, pc| Some(Exit::Signal { signal, pc });
        self.exit = match outcome {
            BlockExit::Jump(target) => {
                self.pc = target;
                None
            }
            BlockExit::Exit {
                reason,
                pc,
                next_pc,
                ..
            } => match reason {
                ExitReason::Syscall => {
                    self.pc = next_pc;
                    let exit = self.syscall(host, pc);
                    if self.blocked {
                        // Run the ecall again once there is input.
                        self.pc = pc;
                    }
                    exit
                }
                ExitReason::SyncInstructionCache => {
                    self.flush_translations();
                    self.pc = next_pc;
                    None
                }
                ExitReason::Breakpoint => kill(Signal::Trap, pc),
                _ => kill(Signal::Ill, pc),
            },
            BlockExit::Trap { kind, pc } => {
                let signal = match kind {
                    TrapKind::FetchFault => Signal::Segv,
                    TrapKind::MisalignedAccess => Signal::Bus,
                    TrapKind::DivideError => Signal::Fpe,
                    _ => Signal::Ill,
                };
                kill(signal, pc)
            }
            BlockExit::MemoryFault { pc, .. } => kill(Signal::Segv, pc),
        };
        Ok(())
    }

    fn syscall(&mut self, host: &mut dyn Host, pc: u64) -> Option<Exit> {
        let nr = self.reg(Reg::A7);
        let args = [Reg::A0, Reg::A1, Reg::A2, Reg::A3, Reg::A4, Reg::A5].map(|r| self.reg(r));
        let result = syscall::dispatch(self, host, nr, args);
        match result {
            SyscallResult::Return(value) => {
                host.trace_syscall(nr, args, value);
                self.regs.set(reg_id(Reg::A0), u128::from(value as u64));
                None
            }
            SyscallResult::Exit(code) => {
                host.trace_syscall(nr, args, 0);
                Some(Exit::Code(code))
            }
            SyscallResult::Block => {
                self.blocked = true;
                None
            }
            // No signal handlers yet: the default action ends the process.
            SyscallResult::Signal(signal) => {
                host.trace_syscall(nr, args, -4); // EINTR
                Some(Exit::Signal { signal, pc })
            }
        }
    }
}

// Auxiliary vector keys.
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_HWCAP: u64 = 16;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;

/// `AT_HWCAP`: one bit per single-letter extension, `a` = bit 0. We
/// implement I, M, A, F, D and C.
const HWCAP: u64 = hwcap_bit(b'i')
    | hwcap_bit(b'm')
    | hwcap_bit(b'a')
    | hwcap_bit(b'f')
    | hwcap_bit(b'd')
    | hwcap_bit(b'c');

const fn hwcap_bit(letter: u8) -> u64 {
    1 << (letter - b'a')
}

/// Writes the initial stack below [`STACK_TOP`] and returns the stack pointer:
///
/// ```text
/// sp → argc | argv[0..n] | 0 | envp[0..m] | 0 | auxv pairs | AT_NULL 0
///      … strings and AT_RANDOM bytes up to STACK_TOP
/// ```
fn build_stack(
    mem: &mut GuestMemory,
    elf: &LoadedElf,
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> u64 {
    let mut top = STACK_TOP;
    let mut push_bytes = |mem: &mut GuestMemory, data: &[u8], nul: bool| {
        top -= data.len() as u64 + u64::from(nul);
        mem.write(top, data).expect("stack is mapped");
        if nul {
            mem.write(top + data.len() as u64, &[0])
                .expect("stack is mapped");
        }
        top
    };
    let random_addr = push_bytes(mem, &random, false);
    let arg_ptrs: Vec<u64> = argv.iter().map(|a| push_bytes(mem, a, true)).collect();
    let env_ptrs: Vec<u64> = envp.iter().map(|e| push_bytes(mem, e, true)).collect();
    let execfn = arg_ptrs.first().copied().unwrap_or(0);

    let auxv = [
        (AT_PHDR, elf.phdr),
        (AT_PHENT, elf.phent),
        (AT_PHNUM, elf.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_BASE, 0),
        (AT_FLAGS, 0),
        (AT_ENTRY, elf.entry),
        (AT_UID, PID),
        (AT_EUID, PID),
        (AT_GID, PID),
        (AT_EGID, PID),
        (AT_HWCAP, HWCAP),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
        (AT_RANDOM, random_addr),
        (AT_EXECFN, execfn),
        (AT_NULL, 0),
    ];
    let mut words = vec![argv.len() as u64];
    words.extend(&arg_ptrs);
    words.push(0);
    words.extend(&env_ptrs);
    words.push(0);
    for (k, v) in auxv {
        words.extend([k, v]);
    }

    let sp = (top - words.len() as u64 * 8) & !15;
    for (i, w) in words.iter().enumerate() {
        mem.write(sp + i as u64 * 8, &w.to_le_bytes())
            .expect("stack is mapped");
    }
    sp
}
