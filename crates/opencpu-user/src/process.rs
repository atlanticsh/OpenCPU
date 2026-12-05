//! Guest processes and threads: their memory, registers, scheduling and
//! lifecycle.
//!
//! A [`Process`] holds the first program loaded and every process and
//! thread it starts (`fork`, `clone`, `execve`). Everything shares the file
//! system and the terminal. A process has its own memory, file descriptors,
//! working directory and signal handlers, which its threads share; a thread
//! has its own registers, signal mask and pending signals.
//!
//! The running thread keeps its state, and its process's, in [`Process`]'s
//! fields, where the system calls find it; the other threads and processes
//! wait in tables, and the scheduler swaps them in turn (round robin by
//! thread, a slice of blocks each). Threads interleave only between blocks,
//! one at a time, so guest atomics need no host atomics.
//!
//! The whole system ends when the first process exits; its exit is what
//! [`Process::run`] and [`Process::step`] report.

use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use opencpu_decode_riscv::Reg;
use opencpu_interp::{BlockExit, InterpError, Interpreter, Memory, RegFile};
use opencpu_ir::{ExitReason, TrapKind};
use opencpu_lift_riscv::{CYCLE, DEFAULT_MAX_INSTS, REGS, TIME, lift_block, reg_id};

use crate::cache::{self, Link, Translations};
use crate::elf::{self, LoadError, LoadedElf};
use crate::errno::*;
use crate::fd::FdTable;
use crate::fs::{Fs, Ino, NodeKind, ROOT};
use crate::host::Host;
use crate::jit::{self, Jit, JitEngine};
use crate::memory::{Backing, GuestMemory, PAGE_SIZE, Prot};
use crate::signal::{self, Delivery, SigInfo, Sigaction, Signals, UNBLOCKABLE};
use crate::syscall::{self, BlockReason, SyscallResult};
use crate::timers::Timers;
use crate::tty::Tty;

/// Top of the initial stack.
pub(crate) const STACK_TOP: u64 = 0x40_0000_0000;
/// Size of the initial stack mapping.
pub(crate) const STACK_SIZE: u64 = 8 << 20;
/// Anonymous `mmap` regions are placed downward from here.
pub(crate) const MMAP_TOP: u64 = 0x20_0000_0000;
/// The page with the code signal handlers return through
/// (`li a7, 139; ecall`: `rt_sigreturn`), mapped in every process.
pub(crate) const SIGRETURN_TRAMPOLINE: u64 = 0x3f_0000_0000;
/// User and group id of every process.
pub(crate) const UID: u64 = 1000;
/// Process id of the first process.
const FIRST_PID: Pid = 100;
/// Blocks a process runs before the scheduler moves to the next one.
const SLICE: u64 = 2000;

/// A process id.
pub type Pid = u32;

/// `flock` locks by file: the open file descriptions holding one, and
/// whether exclusively.
pub(crate) type Flocks = std::collections::HashMap<
    Ino,
    Vec<(
        std::rc::Weak<std::cell::RefCell<crate::fd::Description>>,
        bool,
    )>,
>;

/// A Linux signal that ended a process.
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
    /// Any other signal, by number (`SIGTERM` = 15, `SIGKILL` = 9…).
    Other(u8),
}

impl Signal {
    /// The signal with Linux number `n`.
    pub fn from_number(n: u8) -> Signal {
        match n {
            2 => Signal::Int,
            3 => Signal::Quit,
            4 => Signal::Ill,
            5 => Signal::Trap,
            7 => Signal::Bus,
            8 => Signal::Fpe,
            11 => Signal::Segv,
            n => Signal::Other(n),
        }
    }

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
            Signal::Other(n) => n as i32,
        }
    }

    pub fn name(self) -> &'static str {
        signal::name(self.number() as u8).unwrap_or("signal")
    }
}

/// How a process ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It called `exit`/`exit_group` with this status.
    Code(i32),
    /// It was killed by a signal, raised by the instruction at `pc` (or the
    /// one it was about to run, for signals sent by other processes).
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

    /// The status `wait4` reports.
    fn wait_status(self) -> u32 {
        match self {
            Exit::Code(code) => ((code & 0xff) as u32) << 8,
            Exit::Signal { signal, .. } => signal.number() as u32 & 0x7f,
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
    /// Every process is waiting: for input the host returned
    /// [`WOULD_BLOCK`](crate::WOULD_BLOCK) for, for a timer
    /// ([`timer_deadline`](Process::timer_deadline)), or for each other.
    /// Call `step` again when there is input or the deadline has passed.
    Blocked,
    /// The first process has exited.
    Exited(Exit),
}

/// Where a thread is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Running,
    /// In a system call that must be run again (`pc` is at its `ecall`).
    Blocked(BlockReason),
    /// Suspended until its `vfork` child calls `execve` or exits.
    Vfork(Pid),
    /// Finished (`exit`, or its process ended); dropped once switched out.
    Exited,
}

/// A `futex` wait in progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FutexWait {
    pub addr: u64,
    pub bitset: u32,
    /// Set by a `FUTEX_WAKE`: the wait returns 0 when the thread runs.
    pub woken: bool,
    /// Order of arrival: wakes go to the oldest waiters first.
    pub seq: u64,
}

/// A thread that is not running at the moment.
struct Thread {
    regs: RegFile,
    pc: u64,
    tid: Pid,
    /// Its process.
    pid: Pid,
    sig: Signals,
    state: State,
    sleep_until: Option<i128>,
    suspend_mask: Option<u64>,
    write_progress: usize,
    clear_tid: u64,
    futex: Option<FutexWait>,
    wake_hint: Option<i128>,
}

/// What the threads of a process share, for a process none of whose
/// threads is running.
struct Shared {
    mem: GuestMemory,
    brk_start: u64,
    brk: u64,
    fds: FdTable,
    cwd: Ino,
    umask: u32,
    cache: Translations,
    pid: Pid,
    exe: Vec<u8>,
    ppid: Pid,
    pgid: Pid,
    sid: Pid,
    zombie: Option<Exit>,
    timers: Timers,
}

/// A guest process loaded from a Linux RV64 executable, with every
/// process and thread it starts.
pub struct Process {
    // The running thread.
    pub(crate) regs: RegFile,
    pub(crate) pc: u64,
    pub(crate) tid: Pid,
    /// Signal handlers (the same in every thread of a process), this
    /// thread's mask and pending signals.
    pub(crate) sig: Signals,
    state: State,
    /// Deadline (monotonic nanoseconds) of a `nanosleep`, `poll` or `futex`
    /// timeout in progress.
    pub(crate) sleep_until: Option<i128>,
    /// The mask `rt_sigsuspend` (or a `ppoll`-like call with a mask)
    /// replaced, restored when the handler returns.
    pub(crate) suspend_mask: Option<u64>,
    /// Bytes of a blocked pipe `write` already written.
    pub(crate) write_progress: usize,
    /// `set_tid_address`/`CLONE_CHILD_CLEARTID`: zeroed and woken (as a
    /// futex) when the thread exits.
    pub(crate) clear_tid: u64,
    pub(crate) futex: Option<FutexWait>,
    /// When a timer a blocked wait depends on expires (a `timerfd` in a
    /// `poll`), for [`timer_deadline`](Self::timer_deadline).
    pub(crate) wake_hint: Option<i128>,

    // Its process, shared by the process's threads.
    pub(crate) mem: GuestMemory,
    pub(crate) brk_start: u64,
    pub(crate) brk: u64,
    pub(crate) fds: FdTable,
    pub(crate) cwd: Ino,
    pub(crate) umask: u32,
    cache: Translations,
    pub(crate) pid: Pid,
    /// The running program's path (`/proc/self/exe`).
    pub(crate) exe: Vec<u8>,
    pub(crate) ppid: Pid,
    pub(crate) pgid: Pid,
    pub(crate) sid: Pid,
    zombie: Option<Exit>,
    pub(crate) timers: Timers,

    // Shared by everything.
    pub(crate) tty: Tty,
    /// The terminal's foreground process group: it gets Ctrl-C.
    pub(crate) tty_pgrp: Pid,
    pub(crate) fs: Fs,
    /// `flock` locks, by file: the open file descriptions holding them and
    /// whether exclusively.
    pub(crate) flocks: Flocks,
    /// The names sockets are bound to (paths, abstract names, ports).
    pub(crate) names: crate::socket::Names,
    /// The other threads, by thread id.
    threads: BTreeMap<Pid, Thread>,
    /// The other processes (zombies included), by process id.
    procs: BTreeMap<Pid, Shared>,
    next_pid: Pid,
    init: Pid,
    system_exit: Option<Exit>,
    interp: Interpreter,
    blocks_executed: u64,
    instructions_executed: u64,
    syscalls_executed: u64,
    /// Next [`FutexWait::seq`].
    pub(crate) futex_seq: u64,
    /// The block the running thread ran last, to chain the next one to.
    last_block: Link,
    /// The JIT, if the host gave the process an engine.
    jit: Option<Jit>,
    /// `sched_yield`: end the running thread's slice.
    pub(crate) yield_now: bool,
    /// Added to the host's monotonic clocks: a restored snapshot's time
    /// continues from where it was saved.
    clock_shift: i128,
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
        let exe = absolute(&fs, cwd, argv.first().copied().unwrap_or(b""));
        let image = load_image(&fs, cwd, elf, &exe, argv, envp, random)?;
        let pid = FIRST_PID;
        Ok(Process {
            regs: image.regs,
            pc: image.entry,
            tid: pid,
            sig: Signals::default(),
            state: State::Running,
            sleep_until: None,
            suspend_mask: None,
            write_progress: 0,
            clear_tid: 0,
            futex: None,
            wake_hint: None,
            mem: image.mem,
            brk_start: image.end,
            brk: image.end,
            fds: FdTable::standard(),
            cwd,
            umask: 0o022,
            cache: Translations::default(),
            pid,
            exe,
            ppid: 1,
            pgid: pid,
            sid: pid,
            zombie: None,
            timers: Timers::default(),
            tty: Tty::default(),
            tty_pgrp: pid,
            fs,
            flocks: Default::default(),
            names: Default::default(),
            threads: BTreeMap::new(),
            procs: BTreeMap::new(),
            next_pid: pid + 1,
            init: pid,
            system_exit: None,
            interp: Interpreter::new(),
            blocks_executed: 0,
            instructions_executed: 0,
            syscalls_executed: 0,
            futex_seq: 0,
            last_block: Link::NONE,
            jit: None,
            yield_now: false,
            clock_shift: 0,
        })
    }

    /// Runs until the first process exits. Meant for hosts whose `read`
    /// waits for input; with a host that returns
    /// [`WOULD_BLOCK`](crate::WOULD_BLOCK), use [`step`](Self::step).
    pub fn run(&mut self, host: &mut dyn Host) -> Result<Exit, InterpError> {
        loop {
            if let StepStatus::Exited(exit) = self.step(host, 100_000)? {
                return Ok(exit);
            }
        }
    }

    /// Runs at most `max_blocks` blocks across all threads, stopping early
    /// if the first process exits or everything waits for input. Lets a
    /// caller (a browser event loop) interleave other work.
    pub fn step(
        &mut self,
        host: &mut dyn Host,
        max_blocks: u64,
    ) -> Result<StepStatus, InterpError> {
        if self.clock_shift != 0 {
            let mut shifted = crate::snapshot::Shifted {
                host,
                shift: self.clock_shift,
            };
            return self.step_inner(&mut shifted, max_blocks);
        }
        self.step_inner(host, max_blocks)
    }

    fn step_inner(
        &mut self,
        host: &mut dyn Host,
        max_blocks: u64,
    ) -> Result<StepStatus, InterpError> {
        if host.is_tty(0) {
            crate::files::pump_tty(self, host);
        }
        self.fire_timers(host);
        // Host connections of sockets that are gone.
        let closed = std::mem::take(&mut *self.names.closed.borrow_mut());
        for handle in closed {
            host.net_close(handle);
        }
        // Input may have arrived: keyboard readers get another try.
        self.for_each_thread(|state| {
            if *state == State::Blocked(BlockReason::HostInput) {
                *state = State::Blocked(BlockReason::Retry);
            }
        });
        let mut budget = max_blocks;
        let mut idle = 0;
        loop {
            if let Some(exit) = self.system_exit {
                return Ok(StepStatus::Exited(exit));
            }
            let candidates = self.count_threads(|t| {
                matches!(t, State::Running | State::Blocked(BlockReason::Retry))
            }) + self.signalled_waiters();
            if candidates == 0 || idle > candidates {
                // Nobody can make progress until input arrives or a timer
                // expires.
                return Ok(StepStatus::Blocked);
            }
            if budget == 0 {
                return Ok(StepStatus::Running);
            }
            if self.runnable() {
                let progressed = self.run_slice(host, &mut budget)?;
                idle = if progressed { 0 } else { idle + 1 };
            } else {
                idle += 1;
            }
            self.switch_to_next();
        }
    }

    /// Whether a thread waits for input from the host (the keyboard): a
    /// program at its prompt, after [`StepStatus::Blocked`].
    pub fn waiting_for_input(&self) -> bool {
        self.count_threads(|s| *s == State::Blocked(BlockReason::HostInput)) > 0
    }

    /// The earliest time a sleeping thread wakes up (`nanosleep`, a `poll`
    /// or `futex` timeout), in nanoseconds of the host's monotonic clock
    /// ([`Host::clock`] 1). A host that got [`StepStatus::Blocked`] waits
    /// for input or until then.
    pub fn timer_deadline(&self) -> Option<i128> {
        let threads = std::iter::once((&self.state, self.sleep_until, self.wake_hint))
            .chain(
                self.threads
                    .values()
                    .map(|t| (&t.state, t.sleep_until, t.wake_hint)),
            )
            .filter(|(s, _, _)| **s != State::Exited)
            .flat_map(|(_, sleep, hint)| sleep.into_iter().chain(hint));
        let timers = std::iter::once(&self.timers)
            .chain(self.procs.values().map(|s| &s.timers))
            .filter_map(Timers::next);
        // Deadlines are in the guest's time; the host waits in its own.
        threads.chain(timers).min().map(|t| t - self.clock_shift)
    }

    /// Sends the signals of the timers that have expired, in every process.
    fn fire_timers(&mut self, host: &mut dyn Host) {
        if self.timers.is_empty() && self.procs.values().all(|s| s.timers.is_empty()) {
            return;
        }
        let now = crate::events::monotonic(host);
        let mut due = Vec::new();
        for (pid, timers) in std::iter::once((self.pid, &mut self.timers))
            .chain(self.procs.iter_mut().map(|(&pid, s)| (pid, &mut s.timers)))
        {
            for (info, tid) in timers.expire(now) {
                due.push((pid, info, tid));
            }
        }
        for (pid, info, tid) in due {
            let sent = tid.is_some_and(|tid| self.signal_thread(tid, info));
            if !sent {
                self.signal_pid(pid, info);
            }
        }
    }

    /// The running process's address space.
    pub fn memory(&self) -> &GuestMemory {
        &self.mem
    }

    /// Tells the programs that the terminal changed size (`SIGWINCH` to its
    /// foreground process group), after the host's
    /// [`window_size`](Host::window_size) changed.
    pub fn window_resized(&mut self) {
        self.signal_group(self.tty_pgrp, SigInfo::kernel(signal::SIGWINCH));
    }

    /// The guest's file system.
    pub fn fs(&self) -> &Fs {
        &self.fs
    }

    /// The guest's file system, to add or inspect files between steps.
    pub fn fs_mut(&mut self) -> &mut Fs {
        &mut self.fs
    }

    /// The running thread's next instruction.
    pub fn pc(&self) -> u64 {
        self.pc
    }

    /// Value of one of the running thread's integer registers.
    pub fn reg(&self, reg: Reg) -> u64 {
        self.regs.get(reg_id(reg)) as u64
    }

    /// The running process's id.
    pub fn pid(&self) -> Pid {
        self.pid
    }

    /// Processes alive or not yet collected, the first one included.
    pub fn process_count(&self) -> usize {
        1 + self.procs.len()
    }

    /// Threads alive, in every process.
    pub fn thread_count(&self) -> usize {
        usize::from(self.state != State::Exited) + self.threads.len()
    }

    /// Blocks run so far, by every thread.
    pub fn blocks_executed(&self) -> u64 {
        self.blocks_executed
    }

    /// Guest instructions run so far (counting whole blocks; a block cut
    /// short by a fault counts in full).
    pub fn instructions_executed(&self) -> u64 {
        self.instructions_executed
    }

    /// System calls made so far, by every thread (a call that waits counts
    /// each time it is tried).
    pub fn syscalls_executed(&self) -> u64 {
        self.syscalls_executed
    }

    /// Memory of every process: bytes of pages in use (touched at least
    /// once) and bytes of address space reserved. Pages that processes
    /// share after `fork` count once per process.
    pub fn memory_usage(&self) -> (u64, u64) {
        std::iter::once(&self.mem)
            .chain(self.procs.values().map(|s| &s.mem))
            .fold((0, 0), |(used, reserved), m| {
                (
                    used + m.mapped_pages() as u64 * PAGE_SIZE,
                    reserved + m.reserved_bytes(),
                )
            })
    }

    /// Runs hot code as WebAssembly with `engine` from now on (see
    /// [`JitEngine`]): blocks are compiled once they have run a few
    /// times, in every process.
    pub fn set_jit(&mut self, engine: Box<dyn JitEngine>) {
        self.jit = Some(Jit::new(engine));
    }

    /// Compiles blocks after `runs` runs instead of the default (1 compiles
    /// nearly everything, which tests use to exercise the JIT).
    pub fn set_jit_threshold(&mut self, runs: u32) {
        if let Some(jit) = &mut self.jit {
            jit.hot = runs.max(1);
        }
    }

    /// Starts the JIT over (freeing all compiled code) once `blocks` blocks
    /// are compiled, instead of the default 100,000. Tests use small limits
    /// to exercise it.
    pub fn set_jit_limit(&mut self, blocks: u32) {
        if let Some(jit) = &mut self.jit {
            jit.max_slots = blocks.max(1);
        }
    }

    /// Blocks compiled to WebAssembly so far, for every process (a block
    /// shared by several processes counts once).
    pub fn blocks_compiled(&self) -> u64 {
        self.jit.as_ref().map_or(0, |j| j.compiled)
    }

    /// Blocks the running process has translated so far, including those
    /// dropped since because their code changed.
    pub fn blocks_translated(&self) -> usize {
        self.cache.translated() as usize
    }

    /// Drops every translated block of the running process (it exited or
    /// called `execve`), and its JIT context.
    fn drop_translations(&mut self) {
        if let Some(ctx) = self.cache.clear()
            && let Some(jit) = &mut self.jit
        {
            jit.engine.free_context(ctx);
        }
        self.last_block = Link::NONE;
    }

    /// Drops the translated blocks of the code in `[start, end)`, which was
    /// unmapped or changed permissions.
    pub(crate) fn invalidate_code(&mut self, start: u64, end: u64) {
        self.cache.invalidate_range(start, end);
    }

    /// `fence.i`: drops the blocks of the code pages written since they
    /// were translated, so that the new code runs.
    pub(crate) fn sync_instruction_cache(&mut self) {
        for page in self.mem.take_dirty_code() {
            self.cache.invalidate_page(page);
        }
    }

    // ---- Scheduling ---------------------------------------------------

    fn for_each_thread(&mut self, mut f: impl FnMut(&mut State)) {
        f(&mut self.state);
        for t in self.threads.values_mut() {
            f(&mut t.state);
        }
    }

    fn count_threads(&self, f: impl Fn(&State) -> bool) -> usize {
        usize::from(f(&self.state)) + self.threads.values().filter(|t| f(&t.state)).count()
    }

    /// Keyboard waiters with a signal to handle: they can run.
    fn signalled_waiters(&self) -> usize {
        let has = |state: &State, sig: &Signals| {
            *state == State::Blocked(BlockReason::HostInput) && sig.next_deliverable().is_some()
        };
        usize::from(has(&self.state, &self.sig))
            + self
                .threads
                .values()
                .filter(|t| has(&t.state, &t.sig))
                .count()
    }

    /// Whether the running thread can run now.
    fn runnable(&self) -> bool {
        match self.state {
            State::Running | State::Blocked(BlockReason::Retry) => true,
            State::Blocked(BlockReason::HostInput) => self.sig.next_deliverable().is_some(),
            State::Vfork(_) | State::Exited => false,
        }
    }

    /// Runs the current thread for a slice. Returns whether it made
    /// progress (ran a block that did not just block again).
    fn run_slice(&mut self, host: &mut dyn Host, budget: &mut u64) -> Result<bool, InterpError> {
        self.fire_timers(host);
        self.update_counters(host);
        let mut progressed = false;
        self.yield_now = false;
        let mut left = SLICE.min(*budget);
        while left > 0 {
            if self.sig.next_deliverable().is_some() {
                self.deliver_signals();
                progressed = true;
            }
            match self.state {
                State::Running => {}
                State::Blocked(BlockReason::Retry) => self.state = State::Running,
                State::Blocked(BlockReason::HostInput) | State::Vfork(_) | State::Exited => {
                    break;
                }
            }
            let ran = self.run_block(host, left)?.max(1);
            left = left.saturating_sub(ran);
            *budget = budget.saturating_sub(ran);
            match self.state {
                State::Running => progressed = true,
                State::Blocked(_) => break,
                State::Vfork(_) | State::Exited => {
                    progressed = true;
                    break;
                }
            }
            if self.yield_now {
                break;
            }
        }
        self.compile_if_due();
        Ok(progressed)
    }

    /// Makes the next thread (round robin by thread id) the running one.
    fn switch_to_next(&mut self) {
        let next = self
            .threads
            .range(self.tid + 1..)
            .chain(self.threads.range(..self.tid))
            .map(|(&tid, _)| tid)
            .next();
        if let Some(tid) = next {
            self.switch_to(tid);
        }
    }

    /// Swaps thread `tid` in and the running one out (with their processes,
    /// if they differ). A thread that has exited is dropped.
    fn switch_to(&mut self, tid: Pid) {
        let Some(mut t) = self.threads.remove(&tid) else {
            return;
        };
        self.last_block = Link::NONE;
        let old_pid = self.pid;
        if t.pid != self.pid {
            let mut s = self
                .procs
                .remove(&t.pid)
                .expect("a thread's process exists");
            macro_rules! swap_shared {
                ($($field:ident),*) => { $(std::mem::swap(&mut self.$field, &mut s.$field);)* };
            }
            swap_shared!(
                mem, brk_start, brk, fds, cwd, umask, cache, pid, exe, ppid, pgid, sid, zombie,
                timers
            );
            self.procs.insert(s.pid, s);
        }
        macro_rules! swap_thread {
            ($($field:ident),*) => { $(std::mem::swap(&mut self.$field, &mut t.$field);)* };
        }
        swap_thread!(
            regs,
            pc,
            tid,
            sig,
            state,
            sleep_until,
            suspend_mask,
            write_progress,
            clear_tid,
            futex,
            wake_hint
        );
        t.pid = old_pid;
        if t.state != State::Exited {
            self.threads.insert(t.tid, t);
        }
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

    /// The cached block at `pc`, translating it if needed: through the
    /// link from the last block when it has one, else by address.
    fn block_at(&mut self, pc: u64) -> Link {
        if let Some(link) = self.cache.successor(self.last_block, pc) {
            return link;
        }
        let link = match self.cache.find(pc) {
            Some(link) => link,
            None => {
                let mem = &self.mem;
                let mut block = lift_block(pc, DEFAULT_MAX_INSTS, |a| mem.fetch_u16(a));
                opencpu_opt::optimize(&mut block);
                let [first, last] = cache::block_pages(&block);
                self.mem.mark_code(first, last);
                self.cache.insert(block)
            }
        };
        self.cache.chain(self.last_block, pc, link);
        link
    }

    /// Runs the block at `pc`, or compiled code from there for up to `left`
    /// blocks. Returns how many blocks ran.
    fn run_block(&mut self, host: &mut dyn Host, left: u64) -> Result<u64, InterpError> {
        let link = self.block_at(self.pc);
        let entry = self.cache.follow(link).expect("a block just found");
        if let Some(slot) = entry.slot
            && self.jit.is_some()
        {
            let (outcome, ran) = self.run_compiled(slot, left);
            self.last_block = Link::NONE;
            self.finish_block(host, outcome);
            return Ok(ran);
        }
        self.last_block = link;
        let block = &entry.block;
        let outcome = self.interp.run(block, &mut self.regs, &mut self.mem)?;
        self.blocks_executed += 1;
        self.instructions_executed += block.insts.len() as u64;
        if self.jit.is_some() {
            self.count_hit(link);
        }
        self.finish_block(host, outcome);
        Ok(1)
    }

    /// Counts a run of an interpreted block, in every process running the
    /// same code: a block already compiled for another process is adopted,
    /// and one that got hot is queued for compilation.
    fn count_hit(&mut self, link: Link) {
        let Some(jit) = self.jit.as_mut() else {
            return;
        };
        let Some(e) = self.cache.follow_mut(link) else {
            return;
        };
        let id = *e
            .shared
            .get_or_insert_with(|| jit.intern(e.block.start, jit::code_bytes(&self.mem, &e.block)));
        let s = &mut jit.shared[id as usize];
        if let Some(slot) = s.slot {
            e.slot = Some(slot);
            let pc = e.block.start;
            if let Some(ctx) = self.jit_context() {
                let engine = self.jit.as_mut().expect("checked above").engine.as_mut();
                jit::set_entry(engine, ctx, pc, slot);
            }
            return;
        }
        s.hits = s.hits.saturating_add(1);
        if s.hits < jit.hot || s.queued {
            return;
        }
        s.queued = true;
        if opencpu_backend_wasm::supported(&e.block) {
            s.block = Some(e.block.clone());
            if jit.queue.is_empty() {
                jit.queue_since = self.blocks_executed;
            }
            jit.queue.push(id);
            self.compile_if_due();
        }
    }

    /// Compiles the queued blocks if the batch is full or the oldest has
    /// waited long enough.
    fn compile_if_due(&mut self) {
        let Some(jit) = &self.jit else {
            return;
        };
        let due = jit.queue.len() >= jit::BATCH
            || (!jit.queue.is_empty() && self.blocks_executed - jit.queue_since >= jit::BATCH_WAIT);
        if due {
            self.compile_queue();
        }
    }

    /// The running process's JIT context, created on first use, with the
    /// lookup entries of dropped blocks cleared.
    fn jit_context(&mut self) -> Option<u32> {
        let jit = self.jit.as_mut()?;
        let ctx = *self
            .cache
            .ctx
            .get_or_insert_with(|| jit.engine.new_context());
        for pc in self.cache.dead.drain(..) {
            jit::clear_entry(jit.engine.as_mut(), ctx, pc);
        }
        Some(ctx)
    }

    /// Compiles the queued blocks into one module. Processes adopt them as
    /// they run them. Past the limit of compiled code, starts the JIT over
    /// instead.
    fn compile_queue(&mut self) {
        let Some(jit) = self.jit.as_mut() else {
            return;
        };
        if jit.next_slot as usize + jit.queue.len() > jit.max_slots as usize {
            self.reset_jit();
            return;
        }
        let ids = std::mem::take(&mut jit.queue);
        let blocks: Vec<(u32, opencpu_ir::Block)> = ids
            .into_iter()
            .filter_map(|id| Some((id, jit.shared[id as usize].block.take()?)))
            .collect();
        if blocks.is_empty() {
            return;
        }
        let refs: Vec<&opencpu_ir::Block> = blocks.iter().map(|(_, b)| b).collect();
        let first = jit.next_slot;
        let count = refs.len() as u32;
        let wasm = opencpu_backend_wasm::compile(&refs, first);
        // A module the engine rejects leaves its blocks interpreted.
        if jit.engine.load(&wasm, first, count).is_err() {
            return;
        }
        jit.next_slot += count;
        jit.compiled += u64::from(count);
        for (i, (id, _)) in blocks.iter().enumerate() {
            jit.shared[*id as usize].slot = Some(first + i as u32);
        }
    }

    /// Starts the JIT over, freeing all compiled code: every process
    /// forgets its compiled blocks, and hot code is compiled again.
    fn reset_jit(&mut self) {
        let Some(jit) = self.jit.as_mut() else {
            return;
        };
        jit.reset();
        self.cache.forget_jit();
        for s in self.procs.values_mut() {
            s.cache.forget_jit();
        }
    }

    /// Runs compiled code from the block in `slot` (at `self.pc`) for up to
    /// `left` blocks. Returns how it stopped and how many blocks ran.
    fn run_compiled(&mut self, slot: u32, left: u64) -> (BlockExit, u64) {
        use opencpu_backend_wasm::{self as backend, ExitCode};
        let ctx = self.jit_context().expect("a JIT");
        let engine = self.jit.as_mut().expect("a JIT").engine.as_mut();
        jit::set_entry(engine, ctx, self.pc, slot);
        engine.write_state(backend::REGS, self.regs.bytes());
        let mut counters = [0u8; 16];
        counters[..8].copy_from_slice(&(left as i64).to_le_bytes());
        engine.write_state(backend::BUDGET, &counters);

        let code = engine.call(slot, ctx, &mut self.mem);

        let mut state = [0u8; backend::INSTS as usize + 8];
        engine.read_state(0, &mut state);
        let regs = self.regs.bytes().len();
        self.regs.set_bytes(&state[..regs]);
        let word =
            |at: u32| u64::from_le_bytes(state[at as usize..at as usize + 8].try_into().unwrap());
        let info = u32::from_le_bytes(
            state[backend::EXIT_INFO as usize..backend::EXIT_INFO as usize + 4]
                .try_into()
                .unwrap(),
        );
        let ran = left - word(backend::BUDGET) as i64 as u64;
        self.blocks_executed += ran;
        self.instructions_executed += word(backend::INSTS);
        let outcome = match ExitCode::from_u32(code).expect("an exit code") {
            ExitCode::Lookup => BlockExit::Jump(word(backend::EXIT_PC)),
            ExitCode::Exit => BlockExit::Exit {
                reason: backend::exit_reason(info).expect("an exit reason"),
                pc: word(backend::EXIT_PC),
                next_pc: word(backend::EXIT_NEXT),
            },
            ExitCode::Trap => BlockExit::Trap {
                kind: backend::trap_kind(info).expect("a trap kind"),
                pc: word(backend::EXIT_PC),
            },
            ExitCode::Fault => BlockExit::MemoryFault {
                pc: word(backend::EXIT_PC),
                addr: word(backend::EXIT_ADDR),
                write: info != 0,
            },
        };
        (outcome, ran)
    }

    /// Acts on how a block (interpreted or compiled) ended.
    fn finish_block(&mut self, host: &mut dyn Host, outcome: BlockExit) {
        match outcome {
            BlockExit::Jump(target) => self.pc = target,
            BlockExit::Exit {
                reason,
                pc,
                next_pc,
                ..
            } => match reason {
                ExitReason::Syscall => {
                    self.pc = next_pc;
                    self.syscall(host, pc);
                }
                ExitReason::SyncInstructionCache => {
                    self.sync_instruction_cache();
                    self.pc = next_pc;
                }
                ExitReason::Breakpoint => {
                    self.fault(SigInfo::fault(signal::SIGTRAP, signal::TRAP_BRKPT, pc), pc);
                }
                _ => self.fault(SigInfo::fault(signal::SIGILL, signal::ILL_ILLOPC, pc), pc),
            },
            BlockExit::Trap { kind, pc } => {
                let info = match kind {
                    TrapKind::FetchFault => self.segv(pc),
                    TrapKind::MisalignedAccess => {
                        SigInfo::fault(signal::SIGBUS, signal::BUS_ADRALN, pc)
                    }
                    TrapKind::DivideError => SigInfo::fault(signal::SIGFPE, signal::FPE_INTDIV, pc),
                    _ => SigInfo::fault(signal::SIGILL, signal::ILL_ILLOPC, pc),
                };
                self.fault(info, pc);
            }
            BlockExit::MemoryFault { pc, addr, .. } => {
                let info = self.segv(addr);
                self.fault(info, pc);
            }
        }
    }

    /// The `SIGSEGV` for an access to `addr`: `SEGV_MAPERR` where nothing
    /// is mapped, `SEGV_ACCERR` where the permissions forbid it.
    fn segv(&self, addr: u64) -> SigInfo {
        let code = if self.mem.is_covered(addr, addr.saturating_add(1)) {
            signal::SEGV_ACCERR
        } else {
            signal::SEGV_MAPERR
        };
        SigInfo::fault(signal::SIGSEGV, code, addr)
    }

    /// A fault raised by the instruction at `pc`, delivered at once, with
    /// `pc` as where the handler returns to (it runs the instruction again
    /// unless the handler moves on). As Linux's `force_sig_fault` does, a
    /// fault signal that is blocked or ignored is unblocked and reset to
    /// its default action, which kills the process: the instruction could
    /// never complete.
    fn fault(&mut self, info: SigInfo, pc: u64) {
        self.pc = pc;
        let sig = info.signo();
        let idx = usize::from(sig - 1);
        let blocked = self.sig.mask & signal::bit(sig) != 0;
        if blocked || self.sig.actions[idx].handler == signal::SIG_IGN {
            self.sig.actions[idx] = Sigaction::default();
            self.sync_sigactions();
            self.sig.mask &= !signal::bit(sig);
        }
        self.sig.send(info);
        self.deliver_signals();
    }

    /// A signal frame could not be written or read back: `SIGSEGV`, with
    /// its handler reset first if it was the one being entered (Linux's
    /// `force_sigsegv`), so this cannot repeat forever.
    fn force_sigsegv(&mut self, sig: u8) {
        if sig == signal::SIGSEGV {
            self.sig.actions[usize::from(sig - 1)] = Sigaction::default();
            self.sync_sigactions();
        }
        self.fault(SigInfo::kernel(signal::SIGSEGV), self.pc);
    }

    fn syscall(&mut self, host: &mut dyn Host, ecall_pc: u64) {
        self.syscalls_executed += 1;
        let nr = self.reg(Reg::A7);
        let args = [Reg::A0, Reg::A1, Reg::A2, Reg::A3, Reg::A4, Reg::A5].map(|r| self.reg(r));
        match syscall::dispatch(self, host, nr, args) {
            SyscallResult::Return(value) => {
                host.trace_syscall(nr, args, value);
                self.regs.set(reg_id(Reg::A0), u128::from(value as u64));
            }
            SyscallResult::Done => host.trace_syscall(nr, args, 0),
            SyscallResult::Exit(code) => {
                host.trace_syscall(nr, args, 0);
                self.exit_task(Exit::Code(code));
            }
            SyscallResult::ExitThread(code) => {
                host.trace_syscall(nr, args, 0);
                self.exit_thread(code);
            }
            SyscallResult::Block(reason) => {
                // Run the ecall again later.
                self.pc = ecall_pc;
                self.state = State::Blocked(reason);
            }
        }
    }

    // ---- Signals ------------------------------------------------------

    /// Sends a signal to process `pid`: to one of its threads that does not
    /// block it, or to its first thread. Returns false if there is no such
    /// process (a zombie counts, and gets nothing). Signal 0 only checks.
    pub(crate) fn signal_pid(&mut self, pid: Pid, info: SigInfo) -> bool {
        let sig = info.signo();
        let zombie = if pid == self.pid {
            self.zombie.is_some()
        } else {
            match self.procs.get(&pid) {
                Some(s) => s.zombie.is_some(),
                None => return false,
            }
        };
        if zombie || sig == 0 {
            return true;
        }
        let blocked = |mask: u64| mask & signal::bit(sig) & !UNBLOCKABLE != 0;
        let mut first = None;
        let mut chosen = None;
        let running =
            (pid == self.pid && self.state != State::Exited).then_some((self.tid, self.sig.mask));
        let others = self
            .threads
            .values()
            .filter(|t| t.pid == pid)
            .map(|t| (t.tid, t.sig.mask));
        for (tid, mask) in running.into_iter().chain(others) {
            first.get_or_insert(tid);
            if !blocked(mask) {
                chosen = Some(tid);
                break;
            }
        }
        if let Some(tid) = chosen.or(first) {
            self.signal_thread(tid, info);
        }
        true
    }

    /// Sends a signal to thread `tid`. Returns false if there is no such
    /// thread.
    pub(crate) fn signal_thread(&mut self, tid: Pid, info: SigInfo) -> bool {
        if info.signo() == 0 {
            return tid == self.tid || self.threads.contains_key(&tid);
        }
        if tid == self.tid && self.state != State::Exited {
            self.sig.send(info);
            return true;
        }
        match self.threads.get_mut(&tid) {
            Some(t) => {
                t.sig.send(info);
                true
            }
            None => false,
        }
    }

    /// Sends a signal to the running thread.
    pub(crate) fn signal_self(&mut self, info: SigInfo) {
        self.sig.send(info);
    }

    /// Sends a signal to every process of group `pgid`. Returns whether
    /// there was one.
    pub(crate) fn signal_group(&mut self, pgid: Pid, info: SigInfo) -> bool {
        let pids: Vec<Pid> = std::iter::once((self.pid, self.pgid, self.zombie))
            .chain(self.procs.values().map(|s| (s.pid, s.pgid, s.zombie)))
            .filter(|&(_, g, zombie)| g == pgid && zombie.is_none())
            .map(|(pid, _, _)| pid)
            .collect();
        for &pid in &pids {
            self.signal_pid(pid, info);
        }
        !pids.is_empty()
    }

    /// Sends a signal to every process but the first (`kill(-1, sig)`).
    fn signal_all(&mut self, info: SigInfo) -> bool {
        let pids: Vec<Pid> = std::iter::once(self.pid)
            .chain(self.procs.keys().copied())
            .filter(|&p| p != self.init)
            .collect();
        for &pid in &pids {
            self.signal_pid(pid, info);
        }
        !pids.is_empty()
    }

    /// Gives every thread of the running process the running thread's
    /// signal handlers (they share them, as `CLONE_SIGHAND` threads do).
    pub(crate) fn sync_sigactions(&mut self) {
        let pid = self.pid;
        let actions = self.sig.actions;
        for t in self.threads.values_mut().filter(|t| t.pid == pid) {
            t.sig.actions = actions;
        }
    }

    /// Delivers the running thread's pending signals: ignores, kills, or
    /// sets up one handler.
    fn deliver_signals(&mut self) {
        while let Some(sig) = self.sig.next_deliverable() {
            let (delivery, info) = self.sig.take(sig);
            match delivery {
                Delivery::Ignore => {}
                Delivery::Terminate => {
                    self.exit_task(Exit::Signal {
                        signal: Signal::from_number(sig),
                        pc: self.pc,
                    });
                    return;
                }
                Delivery::Handle(action) => {
                    if action.flags & signal::SA_RESETHAND != 0 {
                        self.sync_sigactions();
                    }
                    self.enter_handler(&info, action);
                    return;
                }
            }
        }
    }

    fn enter_handler(&mut self, info: &SigInfo, action: Sigaction) {
        let sig = info.signo();
        if let State::Blocked(_) = self.state {
            // Interrupted in a system call: restart it after the handler,
            // or fail it with EINTR.
            let written = std::mem::take(&mut self.write_progress);
            if written > 0 {
                // A write cut short returns what it wrote.
                self.regs.set(reg_id(Reg::A0), written as u128);
                self.pc += 4;
            } else if action.flags & signal::SA_RESTART == 0
                || syscall::never_restarted(self.reg(Reg::A7))
            {
                self.regs.set(reg_id(Reg::A0), u128::from(EINTR as u64));
                self.pc += 4;
            }
            self.state = State::Running;
            self.sleep_until = None;
            self.futex = None;
            self.wake_hint = None;
        }
        let old_mask = self.suspend_mask.take().unwrap_or(self.sig.mask);
        if !signal::push_frame(
            &mut self.mem,
            &mut self.regs,
            &mut self.pc,
            info,
            action,
            old_mask,
            &mut self.sig.altstack,
            SIGRETURN_TRAMPOLINE,
        ) {
            self.force_sigsegv(sig);
            return;
        }
        let own = if action.flags & signal::SA_NODEFER != 0 {
            0
        } else {
            signal::bit(sig)
        };
        self.sig.mask = (self.sig.mask | action.mask | own) & !UNBLOCKABLE;
    }

    // ---- Process lifecycle --------------------------------------------

    /// Ends the running process (`exit_group`, a fatal signal) and all its
    /// threads.
    fn exit_task(&mut self, exit: Exit) {
        if self.zombie.is_some() {
            return;
        }
        let pid = self.pid;
        self.threads.retain(|_, t| t.pid != pid);
        self.state = State::Exited;
        self.zombie = Some(exit);
        self.timers = Timers::default();
        // Closing the descriptors gives pipe readers their end of file.
        self.fds = FdTable::default();
        self.sync_shared_mappings();
        self.mem = GuestMemory::new();
        self.drop_translations();
        let init = self.init;
        for s in self.procs.values_mut() {
            if s.ppid == pid {
                s.ppid = init;
            }
        }
        if pid == self.init {
            self.system_exit = Some(exit);
            return;
        }
        let info = match exit {
            Exit::Code(code) => SigInfo::child(signal::CLD_EXITED, pid, code & 0xff),
            Exit::Signal { signal, .. } => SigInfo::child(signal::CLD_KILLED, pid, signal.number()),
        };
        self.signal_pid(self.ppid, info);
        self.wake_vfork_parent(pid);
    }

    /// Ends the running thread (`exit`). The last thread to go ends the
    /// process with its status.
    fn exit_thread(&mut self, code: i32) {
        let pid = self.pid;
        if !self.threads.values().any(|t| t.pid == pid) {
            self.exit_task(Exit::Code(code));
            return;
        }
        // pthread_join waits on this word.
        if self.clear_tid != 0 && self.mem.write(self.clear_tid, &0u32.to_le_bytes()).is_ok() {
            self.futex_wake(self.clear_tid, 1, u32::MAX);
        }
        self.state = State::Exited;
    }

    /// Lets the thread that `vfork`ed `child` continue.
    fn wake_vfork_parent(&mut self, child: Pid) {
        for t in self.threads.values_mut() {
            if t.state == State::Vfork(child) {
                t.state = State::Running;
            }
        }
    }

    /// Wakes up to `count` threads of the running process waiting on the
    /// futex at `addr` whose bitset meets `bitset`, oldest first. Returns
    /// how many it woke.
    pub(crate) fn futex_wake(&mut self, addr: u64, count: u32, bitset: u32) -> u32 {
        let pid = self.pid;
        let mut waiters: Vec<(u64, Pid)> = self
            .threads
            .values()
            .filter(|t| t.pid == pid)
            .filter_map(|t| {
                let w = t.futex?;
                (w.addr == addr && !w.woken && w.bitset & bitset != 0).then_some((w.seq, t.tid))
            })
            .collect();
        waiters.sort_unstable();
        let mut woken = 0;
        for (_, tid) in waiters.into_iter().take(count as usize) {
            if let Some(w) = self.threads.get_mut(&tid).and_then(|t| t.futex.as_mut()) {
                w.woken = true;
                woken += 1;
            }
        }
        woken
    }

    /// Moves up to `count` threads waiting on `from` (after a wake) to wait
    /// on `to` instead. Returns how many moved.
    pub(crate) fn futex_requeue(&mut self, from: u64, to: u64, count: u32) -> u32 {
        let pid = self.pid;
        let mut waiters: Vec<(u64, Pid)> = self
            .threads
            .values()
            .filter(|t| t.pid == pid)
            .filter_map(|t| {
                let w = t.futex?;
                (w.addr == from && !w.woken).then_some((w.seq, t.tid))
            })
            .collect();
        waiters.sort_unstable();
        let mut moved = 0;
        for (_, tid) in waiters.into_iter().take(count as usize) {
            if let Some(w) = self.threads.get_mut(&tid).and_then(|t| t.futex.as_mut()) {
                w.addr = to;
                moved += 1;
            }
        }
        moved
    }

    /// Writes the running process's shared file mappings back to their
    /// files (before its address space goes away).
    fn sync_shared_mappings(&mut self) {
        let writebacks = self.mem.dirty_shared(None);
        crate::mm::write_back(self, writebacks);
    }

    /// `clone(flags, stack, parent_tid, tls, child_tid)`: a thread
    /// (`CLONE_THREAD`, which shares the process's memory, descriptors and
    /// handlers), or a new process (`fork`, `vfork`). A new process gets a
    /// copy of the memory, even with `CLONE_VM`: a `vfork` parent waits
    /// until the child calls `execve` or exits, so it never sees the
    /// difference unless the child writes to memory first, which programs
    /// avoid.
    pub(crate) fn sys_clone(
        &mut self,
        flags: u64,
        stack: u64,
        ptid: u64,
        tls: u64,
        ctid: u64,
    ) -> i64 {
        const CLONE_VM: u64 = 0x100;
        const CLONE_SIGHAND: u64 = 0x800;
        const CLONE_VFORK: u64 = 0x4000;
        const CLONE_THREAD: u64 = 0x1_0000;
        const CLONE_SETTLS: u64 = 0x8_0000;
        const CLONE_PARENT_SETTID: u64 = 0x10_0000;
        const CLONE_CHILD_CLEARTID: u64 = 0x20_0000;
        const CLONE_CHILD_SETTID: u64 = 0x100_0000;
        let thread = flags & CLONE_THREAD != 0;
        if (thread && flags & CLONE_SIGHAND == 0)
            || (flags & CLONE_SIGHAND != 0 && flags & CLONE_VM == 0)
        {
            return EINVAL;
        }
        let tid = self.next_pid;
        self.next_pid += 1;
        let mut regs = self.regs.clone();
        regs.set(reg_id(Reg::A0), 0);
        if stack != 0 {
            regs.set(reg_id(Reg::SP), u128::from(stack));
        }
        if flags & CLONE_SETTLS != 0 {
            regs.set(reg_id(Reg::TP), u128::from(tls));
        }
        let child = Thread {
            regs,
            pc: self.pc,
            tid,
            pid: if thread { self.pid } else { tid },
            sig: {
                let mut sig = self.sig.inherit();
                // A thread (or another task sharing the memory) starts without
                // the alternate stack, which belongs to its creator.
                if flags & (CLONE_VM | CLONE_VFORK) == CLONE_VM {
                    sig.altstack = signal::AltStack::default();
                }
                sig
            },
            state: State::Running,
            sleep_until: None,
            suspend_mask: None,
            write_progress: 0,
            clear_tid: if flags & CLONE_CHILD_CLEARTID != 0 {
                ctid
            } else {
                0
            },
            futex: None,
            wake_hint: None,
        };
        let id = tid.to_le_bytes();
        if flags & CLONE_PARENT_SETTID != 0 {
            let _ = self.mem.write(ptid, &id);
        }
        if thread {
            if flags & CLONE_CHILD_SETTID != 0 {
                let _ = self.mem.write(ctid, &id);
            }
        } else {
            let mut mem = self.mem.clone();
            if flags & CLONE_CHILD_SETTID != 0 {
                let _ = mem.write(ctid, &id);
            }
            self.procs.insert(
                tid,
                Shared {
                    mem,
                    brk_start: self.brk_start,
                    brk: self.brk,
                    fds: self.fds.clone(),
                    cwd: self.cwd,
                    umask: self.umask,
                    cache: self.cache.for_child(),
                    pid: tid,
                    exe: self.exe.clone(),
                    ppid: self.pid,
                    pgid: self.pgid,
                    sid: self.sid,
                    zombie: None,
                    // Timers are not inherited.
                    timers: Timers::default(),
                },
            );
            if flags & CLONE_VFORK != 0 {
                self.state = State::Vfork(tid);
            }
        }
        self.threads.insert(tid, child);
        i64::from(tid)
    }

    /// `wait4(pid, status, options, rusage)`.
    pub(crate) fn sys_wait4(
        &mut self,
        pid: i64,
        status: u64,
        options: u64,
        rusage: u64,
    ) -> SyscallResult {
        const WNOHANG: u64 = 1;
        let me = self.pid;
        let pgid = self.pgid;
        let matches = |s: &Shared| {
            s.ppid == me
                && match pid {
                    -1 => true,
                    0 => s.pgid == pgid,
                    p if p < -1 => i64::from(s.pgid) == -p,
                    p => i64::from(s.pid) == p,
                }
        };
        let children: Vec<(Pid, Option<Exit>)> = self
            .procs
            .values()
            .filter(|s| matches(s))
            .map(|s| (s.pid, s.zombie))
            .collect();
        if children.is_empty() {
            return SyscallResult::Return(ECHILD);
        }
        if let Some(&(child, Some(exit))) = children.iter().find(|(_, z)| z.is_some()) {
            self.procs.remove(&child);
            if status != 0
                && self
                    .mem
                    .write(status, &exit.wait_status().to_le_bytes())
                    .is_err()
            {
                return SyscallResult::Return(EFAULT);
            }
            if rusage != 0 {
                let _ = self.mem.write(rusage, &[0u8; 144]);
            }
            return SyscallResult::Return(i64::from(child));
        }
        if options & WNOHANG != 0 {
            return SyscallResult::Return(0);
        }
        SyscallResult::Block(BlockReason::Retry)
    }

    /// `execve(path, argv, envp)`: replaces the running program. Supports
    /// ELF executables (static or dynamic) and `#!` scripts. The process's
    /// other threads end, and the caller takes the process id as its
    /// thread id, as on Linux.
    pub(crate) fn sys_execve(
        &mut self,
        host: &mut dyn Host,
        path: u64,
        argv: u64,
        envp: u64,
    ) -> SyscallResult {
        // Files still in the image (the program, its interpreter) are read
        // first; the call waits for them.
        if let Ok(p) = self.mem.read_cstr(path, crate::fs::PATH_MAX) {
            let cwd = self.cwd;
            if !self.fs.prepare_program(cwd, &p, host) {
                return SyscallResult::Block(BlockReason::Retry);
            }
        }
        let r = (|| {
            let path = self
                .mem
                .read_cstr(path, crate::fs::PATH_MAX)
                .map_err(|_| EFAULT)?;
            let mut argv = self.read_string_array(argv)?;
            let envp = self.read_string_array(envp)?;
            let mut path = path;
            let mut program = self.executable(&path)?;
            // #! scripts: run the interpreter with the script's path.
            for _ in 0..4 {
                if !program.starts_with(b"#!") {
                    break;
                }
                let line_end = program
                    .iter()
                    .position(|&c| c == b'\n')
                    .unwrap_or(program.len());
                let line = String::from_utf8_lossy(&program[2..line_end.min(256)]).into_owned();
                let mut words = line.split_ascii_whitespace();
                let interp = words.next().ok_or(ENOEXEC)?.as_bytes().to_vec();
                let rest: Vec<u8> = words.collect::<Vec<_>>().join(" ").into_bytes();
                let mut new_argv = vec![interp.clone()];
                if !rest.is_empty() {
                    new_argv.push(rest);
                }
                new_argv.push(path.clone());
                new_argv.extend(argv.into_iter().skip(1));
                argv = new_argv;
                program = self.executable(&interp)?;
                path = interp;
            }
            let mut random = [0u8; 16];
            host.random(&mut random);
            let argv_refs: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
            let envp_refs: Vec<&[u8]> = envp.iter().map(Vec::as_slice).collect();
            let exe = absolute(&self.fs, self.cwd, &path);
            let image = load_image(
                &self.fs, self.cwd, &program, &exe, &argv_refs, &envp_refs, random,
            )
            .map_err(|e| {
                if matches!(e, LoadError::Interpreter(_)) {
                    ENOENT
                } else {
                    ENOEXEC
                }
            })?;
            Ok((image, exe))
        })();
        let (image, exe) = match r {
            Ok(r) => r,
            Err(e) => return SyscallResult::Return(e),
        };
        let pid = self.pid;
        self.threads.retain(|_, t| t.pid != pid);
        self.tid = pid;
        self.clear_tid = 0;
        self.futex = None;
        self.timers.exec();
        self.exe = exe;
        self.sync_shared_mappings();
        self.mem = image.mem;
        self.regs = image.regs;
        self.pc = image.entry;
        self.brk_start = image.end;
        self.brk = image.end;
        self.drop_translations();
        for fd in self.fds.open_fds() {
            if self.fds.cloexec(fd) == Some(true) {
                self.fds.close(fd);
            }
        }
        self.sig.reset_handlers();
        self.wake_vfork_parent(pid);
        SyscallResult::Done
    }

    /// The contents of an executable file at `path`.
    fn executable(&self, path: &[u8]) -> Result<Rc<Vec<u8>>, i64> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        let ino = self.fs.lookup(self.cwd, path, true)?;
        let node = self.fs.node(ino);
        match &node.kind {
            NodeKind::File(data) if node.perm & 0o111 != 0 => Ok(data.clone()),
            _ => Err(EACCES),
        }
    }

    /// A NULL-terminated array of string pointers (`argv`, `envp`).
    fn read_string_array(&mut self, addr: u64) -> Result<Vec<Vec<u8>>, i64> {
        let mut out = Vec::new();
        if addr == 0 {
            return Ok(out);
        }
        let mut total = 0;
        for i in 0..65536u64 {
            let mut ptr = [0u8; 8];
            self.mem.read(addr + i * 8, &mut ptr).map_err(|_| EFAULT)?;
            let ptr = u64::from_le_bytes(ptr);
            if ptr == 0 {
                return Ok(out);
            }
            let s = self.mem.read_cstr(ptr, 128 * 1024).map_err(|_| EFAULT)?;
            total += s.len() + 1;
            if total > 2 << 20 {
                return Err(E2BIG);
            }
            out.push(s);
        }
        Err(E2BIG)
    }

    /// `rt_sigreturn`: back from a handler to the interrupted code.
    pub(crate) fn sys_sigreturn(&mut self) -> SyscallResult {
        match signal::pop_frame(
            &mut self.mem,
            &mut self.regs,
            &mut self.pc,
            &mut self.sig.altstack,
        ) {
            Some(mask) => {
                self.sig.mask = mask & !UNBLOCKABLE;
                SyscallResult::Done
            }
            None => {
                self.force_sigsegv(0);
                SyscallResult::Done
            }
        }
    }

    /// `rt_sigsuspend(mask)`: waits for a signal with `mask` in effect.
    pub(crate) fn sys_sigsuspend(&mut self, mask: u64) -> SyscallResult {
        let old = self.sig.mask;
        self.sig.mask = mask & !UNBLOCKABLE;
        if self.sig.next_deliverable().is_some() {
            // The handler runs with `mask`; returning from it restores `old`.
            self.suspend_mask = Some(old);
            return SyscallResult::Return(EINTR);
        }
        self.sig.mask = old;
        SyscallResult::Block(BlockReason::Retry)
    }

    /// `kill(pid, sig)`.
    pub(crate) fn sys_kill(&mut self, pid: i64, sig: u64) -> i64 {
        if sig > u64::from(signal::NSIG) {
            return EINVAL;
        }
        let info = SigInfo::sender(sig as u8, signal::SI_USER, self.pid);
        let found = match pid {
            -1 => self.signal_all(info),
            0 => self.signal_group(self.pgid, info),
            p if p < -1 => self.signal_group((-p) as Pid, info),
            p => self.signal_pid(p as Pid, info),
        };
        if found { 0 } else { ESRCH }
    }

    /// `rt_sigqueueinfo(pid, sig, info)` and, with `tid`,
    /// `rt_tgsigqueueinfo(pid, tid, sig, info)`: sends a signal with a
    /// `siginfo` of the caller's making. Only a process signalling itself
    /// may claim to be the kernel or `kill` (a code ≥ 0) or `tkill`.
    pub(crate) fn sys_sigqueueinfo(
        &mut self,
        pid: i64,
        tid: Option<i64>,
        sig: u64,
        uinfo: u64,
    ) -> i64 {
        if sig > u64::from(signal::NSIG) || pid <= 0 || tid.is_some_and(|t| t <= 0) {
            return EINVAL;
        }
        let bytes = match syscall::read_guest(self, uinfo, SigInfo::SIZE as u64) {
            Ok(b) => b,
            Err(e) => return e,
        };
        let info = SigInfo::from_guest(sig as u8, &bytes);
        if (info.code() >= 0 || info.code() == signal::SI_TKILL) && pid as Pid != self.pid {
            return EPERM;
        }
        let found = match tid {
            None => self.signal_pid(pid as Pid, info),
            Some(tid) => {
                let tid = tid as Pid;
                let owner = if tid == self.tid && self.state != State::Exited {
                    Some(self.pid)
                } else {
                    self.threads.get(&tid).map(|t| t.pid)
                };
                owner == Some(pid as Pid) && self.signal_thread(tid, info)
            }
        };
        if found { 0 } else { ESRCH }
    }

    /// `sigaltstack(ss, old)`.
    pub(crate) fn sys_sigaltstack(&mut self, ss: u64, old: u64) -> i64 {
        let sp = self.reg(Reg::SP);
        let previous = self.sig.altstack.report(sp);
        if ss != 0 {
            let b = match syscall::read_guest(self, ss, 24) {
                Ok(b) => b,
                Err(e) => return e,
            };
            let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
            let flags = u32::from_le_bytes(b[8..12].try_into().unwrap());
            if let Err(e) = self.sig.altstack.set(word(0), flags, word(16), sp) {
                return e;
            }
        }
        syscall::write_if_nonnull(self, old, &previous)
    }

    /// `tkill(tid, sig)` and `tgkill(pid, tid, sig)` (`pid` checked when
    /// given).
    pub(crate) fn sys_tkill(&mut self, pid: Option<i64>, tid: i64, sig: u64) -> i64 {
        if sig > u64::from(signal::NSIG) || tid <= 0 || pid.is_some_and(|p| p <= 0) {
            return EINVAL;
        }
        let tid = tid as Pid;
        let owner = if tid == self.tid && self.state != State::Exited {
            Some(self.pid)
        } else {
            self.threads.get(&tid).map(|t| t.pid)
        };
        match owner {
            Some(owner) if pid.is_none_or(|p| p as Pid == owner) => {
                self.signal_thread(tid, SigInfo::sender(sig as u8, signal::SI_TKILL, self.pid));
                0
            }
            _ => ESRCH,
        }
    }

    /// `setpgid(pid, pgid)`.
    pub(crate) fn sys_setpgid(&mut self, pid: u64, pgid: u64) -> i64 {
        let target = if pid == 0 { self.pid } else { pid as Pid };
        let pgid = if pgid == 0 { target } else { pgid as Pid };
        if target == self.pid {
            self.pgid = pgid;
            return 0;
        }
        match self.procs.get_mut(&target) {
            Some(s) if s.ppid == self.pid => {
                s.pgid = pgid;
                0
            }
            Some(_) => EPERM,
            None => ESRCH,
        }
    }

    /// `getpgid(pid)` and `getsid(pid)`.
    pub(crate) fn sys_get_group(&self, pid: u64, session: bool) -> i64 {
        let ids = |pgid: Pid, sid: Pid| i64::from(if session { sid } else { pgid });
        if pid == 0 || pid as Pid == self.pid {
            return ids(self.pgid, self.sid);
        }
        match self.procs.get(&(pid as Pid)) {
            Some(s) => ids(s.pgid, s.sid),
            None => ESRCH,
        }
    }

    /// `setsid()`: a new session and process group led by the caller.
    pub(crate) fn sys_setsid(&mut self) -> i64 {
        self.sid = self.pid;
        self.pgid = self.pid;
        i64::from(self.pid)
    }

    /// `nanosleep`/`clock_nanosleep`: waits until `deadline` (monotonic
    /// nanoseconds, computed by the caller on the first try).
    pub(crate) fn sys_sleep(
        &mut self,
        host: &mut dyn Host,
        duration: i128,
        absolute: bool,
    ) -> SyscallResult {
        let Some((sec, nsec)) = host.clock(1) else {
            return SyscallResult::Return(0);
        };
        let now = i128::from(sec) * 1_000_000_000 + i128::from(nsec);
        let deadline =
            *self
                .sleep_until
                .get_or_insert(if absolute { duration } else { now + duration });
        if now >= deadline {
            self.sleep_until = None;
            SyscallResult::Return(0)
        } else {
            SyscallResult::Block(BlockReason::Retry)
        }
    }
}

/// `path` made absolute against `cwd`.
fn absolute(fs: &Fs, cwd: Ino, path: &[u8]) -> Vec<u8> {
    if path.starts_with(b"/") {
        return path.to_vec();
    }
    let mut full = fs.path_of(cwd);
    if full != b"/" {
        full.push(b'/');
    }
    full.extend_from_slice(path);
    full
}

/// A loaded program: its address space, registers and layout.
struct Image {
    mem: GuestMemory,
    regs: RegFile,
    entry: u64,
    end: u64,
}

/// Loads an executable and builds its initial stack and the signal
/// trampoline.
///
/// A dynamically linked executable names its loader (`PT_INTERP`, such as
/// `/lib/ld-musl-riscv64.so.1`): it is read from `fs` and mapped at
/// [`INTERP_BASE`](elf::INTERP_BASE), and runs first; it finds the
/// program through the auxiliary vector and loads its libraries itself.
fn load_image(
    fs: &Fs,
    cwd: Ino,
    elf: &[u8],
    exe: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Image, LoadError> {
    let mut mem = GuestMemory::new();
    let loaded = elf::load_at(elf, &mut mem, elf::PIE_BASE, Rc::from(exe))?;
    let mut start = loaded.entry;
    let mut interp_base = 0;
    if let Some(path) = &loaded.interp {
        let missing = || LoadError::Interpreter(path.clone());
        let ino = fs.lookup(cwd, path, true).map_err(|_| missing())?;
        let NodeKind::File(data) = &fs.node(ino).kind else {
            return Err(missing());
        };
        let name = Rc::from(fs.path_of_node(ino));
        let interp = elf::load_at(data, &mut mem, elf::INTERP_BASE, name).map_err(|_| missing())?;
        if interp.interp.is_some() {
            return Err(missing());
        }
        start = interp.entry;
        interp_base = interp.base;
    }
    let anon = Backing::Anonymous;
    mem.map_area(
        STACK_TOP - STACK_SIZE,
        STACK_TOP,
        Prot::RW,
        false,
        anon.clone(),
        Rc::from(&b"[stack]"[..]),
    );
    let trampoline_end = SIGRETURN_TRAMPOLINE + PAGE_SIZE;
    mem.map_area(
        SIGRETURN_TRAMPOLINE,
        trampoline_end,
        Prot::RX,
        false,
        anon,
        Rc::from(&b"[vdso]"[..]),
    );
    // li a7, 139 (rt_sigreturn); ecall
    mem.poke(
        SIGRETURN_TRAMPOLINE,
        &[0x93, 0x08, 0xb0, 0x08, 0x73, 0x00, 0x00, 0x00],
    )
    .expect("just mapped");
    let sp = build_stack(&mut mem, &loaded, interp_base, argv, envp, random);
    let mut regs = RegFile::new(&REGS);
    regs.set(reg_id(Reg::SP), u128::from(sp));
    Ok(Image {
        mem,
        regs,
        entry: start,
        end: loaded.end,
    })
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
    interp_base: u64,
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
        (AT_BASE, interp_base),
        (AT_FLAGS, 0),
        (AT_ENTRY, elf.entry),
        (AT_UID, UID),
        (AT_EUID, UID),
        (AT_GID, UID),
        (AT_EGID, UID),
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

// ---- Snapshots ------------------------------------------------------------

use crate::fd::{Descriptions, load_descriptions};
use crate::snapshot::{Reader, Result as SnapResult, SnapshotError, Writer, host_monotonic};

fn save_regs(w: &mut Writer, regs: &RegFile) {
    for i in 0..REGS.len() {
        let v = regs.get(opencpu_ir::RegId(i as u16));
        w.buf.extend_from_slice(&v.to_le_bytes());
    }
}

fn load_regs(r: &mut Reader) -> SnapResult<RegFile> {
    let mut regs = RegFile::new(&REGS);
    for i in 0..REGS.len() {
        let v = u128::from_le_bytes(r.array::<16>()?);
        regs.set(opencpu_ir::RegId(i as u16), v);
    }
    Ok(regs)
}

fn save_state(w: &mut Writer, state: State) {
    match state {
        State::Running => w.u8(0),
        State::Blocked(BlockReason::HostInput) => w.u8(1),
        State::Blocked(BlockReason::Retry) => w.u8(2),
        State::Vfork(child) => {
            w.u8(3);
            w.u32(child);
        }
        State::Exited => w.u8(4),
    }
}

fn load_state(r: &mut Reader) -> SnapResult<State> {
    Ok(match r.u8()? {
        0 => State::Running,
        1 => State::Blocked(BlockReason::HostInput),
        2 => State::Blocked(BlockReason::Retry),
        3 => State::Vfork(r.u32()?),
        4 => State::Exited,
        _ => return Err(SnapshotError::Format("bad thread state".into())),
    })
}

fn save_exit(w: &mut Writer, exit: Option<Exit>) {
    match exit {
        None => w.u8(0),
        Some(Exit::Code(c)) => {
            w.u8(1);
            w.u32(c as u32);
        }
        Some(Exit::Signal { signal, pc }) => {
            w.u8(2);
            w.u8(signal.number() as u8);
            w.u64(pc);
        }
    }
}

fn load_exit(r: &mut Reader) -> SnapResult<Option<Exit>> {
    Ok(match r.u8()? {
        0 => None,
        1 => Some(Exit::Code(r.u32()? as i32)),
        2 => Some(Exit::Signal {
            signal: Signal::from_number(r.u8()?),
            pc: r.u64()?,
        }),
        _ => return Err(SnapshotError::Format("bad exit".into())),
    })
}

/// A thread's own state, running or not.
struct ThreadState {
    regs: RegFile,
    pc: u64,
    tid: Pid,
    sig: Signals,
    state: State,
    sleep_until: Option<i128>,
    suspend_mask: Option<u64>,
    write_progress: usize,
    clear_tid: u64,
    futex: Option<FutexWait>,
    wake_hint: Option<i128>,
}

#[allow(clippy::too_many_arguments)]
fn save_thread(
    w: &mut Writer,
    regs: &RegFile,
    pc: u64,
    tid: Pid,
    sig: &Signals,
    state: State,
    sleep_until: Option<i128>,
    suspend_mask: Option<u64>,
    write_progress: usize,
    clear_tid: u64,
    futex: Option<FutexWait>,
    wake_hint: Option<i128>,
) {
    save_regs(w, regs);
    w.u64(pc);
    w.u32(tid);
    sig.save(w);
    save_state(w, state);
    w.opt_i128(sleep_until);
    w.bool(suspend_mask.is_some());
    w.u64(suspend_mask.unwrap_or(0));
    w.usize(write_progress);
    w.u64(clear_tid);
    w.bool(futex.is_some());
    if let Some(f) = futex {
        w.u64(f.addr);
        w.u32(f.bitset);
        w.bool(f.woken);
        w.u64(f.seq);
    }
    w.opt_i128(wake_hint);
}

fn load_thread(r: &mut Reader) -> SnapResult<ThreadState> {
    Ok(ThreadState {
        regs: load_regs(r)?,
        pc: r.u64()?,
        tid: r.u32()?,
        sig: Signals::load(r)?,
        state: load_state(r)?,
        sleep_until: r.opt_i128()?,
        suspend_mask: {
            let some = r.bool()?;
            let mask = r.u64()?;
            some.then_some(mask)
        },
        write_progress: r.usize()?,
        clear_tid: r.u64()?,
        futex: if r.bool()? {
            Some(FutexWait {
                addr: r.u64()?,
                bitset: r.u32()?,
                woken: r.bool()?,
                seq: r.u64()?,
            })
        } else {
            None
        },
        wake_hint: r.opt_i128()?,
    })
}

/// A process's own state, running or not.
struct ProcessState {
    mem: GuestMemory,
    brk_start: u64,
    brk: u64,
    fds: FdTable,
    cwd: Ino,
    umask: u32,
    pid: Pid,
    exe: Vec<u8>,
    ppid: Pid,
    pgid: Pid,
    sid: Pid,
    zombie: Option<Exit>,
    timers: Timers,
}

#[allow(clippy::too_many_arguments)]
fn save_process(
    w: &mut Writer,
    descriptions: &Descriptions,
    mem: &GuestMemory,
    brk_start: u64,
    brk: u64,
    fds: &FdTable,
    cwd: Ino,
    umask: u32,
    pid: Pid,
    exe: &[u8],
    ppid: Pid,
    pgid: Pid,
    sid: Pid,
    zombie: Option<Exit>,
    timers: &Timers,
) -> SnapResult<()> {
    mem.save(w)?;
    w.u64(brk_start);
    w.u64(brk);
    fds.save(w, descriptions);
    w.usize(cwd);
    w.u32(umask);
    w.u32(pid);
    w.bytes(exe);
    w.u32(ppid);
    w.u32(pgid);
    w.u32(sid);
    save_exit(w, zombie);
    timers.save(w);
    Ok(())
}

fn load_process(r: &mut Reader, descriptions: &[crate::fd::Shared]) -> SnapResult<ProcessState> {
    Ok(ProcessState {
        mem: GuestMemory::load(r)?,
        brk_start: r.u64()?,
        brk: r.u64()?,
        fds: FdTable::load(r, descriptions)?,
        cwd: r.usize()?,
        umask: r.u32()?,
        pid: r.u32()?,
        exe: r.bytes()?,
        ppid: r.u32()?,
        pgid: r.u32()?,
        sid: r.u32()?,
        zombie: load_exit(r)?,
        timers: Timers::load(r)?,
    })
}

impl Process {
    /// Saves the whole system (every process and thread, the file system,
    /// the terminal) as bytes that [`restore`](Self::restore) turns back
    /// into a system, here or on another host. Call it between
    /// [`step`](Self::step)s; `note` is kept with it for the host (what
    /// its terminal showed, say). Fails if a socket is open.
    pub fn snapshot(&self, host: &mut dyn Host, note: &[u8]) -> Result<Vec<u8>, SnapshotError> {
        if self.system_exit.is_some() {
            return Err(SnapshotError::Unsupported("a system that has exited"));
        }
        if !self.names.is_idle() {
            return Err(SnapshotError::Unsupported("an open socket"));
        }
        let mut w = crate::snapshot::begin(&self.fs, crate::snapshot::SYSTEM);
        let descriptions = Descriptions::collect(
            std::iter::once(&self.fds).chain(self.procs.values().map(|s| &s.fds)),
        );
        // The image's files a restore needs at once (mapped, or open),
        // listed first: a restore asks for them all before reading on.
        let mut needed = std::collections::BTreeSet::new();
        for mem in std::iter::once(&self.mem).chain(self.procs.values().map(|s| &s.mem)) {
            for data in mem.mapped_files() {
                if let Some(&(entry, _)) = w.unchanged.get(&(Rc::as_ptr(data) as usize)) {
                    needed.insert(entry);
                }
            }
        }
        for ino in descriptions.nodes() {
            if let NodeKind::File(data) = &self.fs.node(ino).kind
                && let Some(&(entry, _)) = w.unchanged.get(&(Rc::as_ptr(data) as usize))
            {
                needed.insert(entry);
            }
        }
        w.usize(needed.len());
        for entry in needed {
            w.u32(entry);
        }
        w.bytes(note);
        w.i128(host_monotonic(host) + self.clock_shift);
        self.fs.save(&mut w)?;
        self.tty.save(&mut w);
        w.u32(self.tty_pgrp);
        w.u32(self.next_pid);
        w.u32(self.init);
        w.u64(self.blocks_executed);
        w.u64(self.instructions_executed);
        w.u64(self.syscalls_executed);
        w.u64(self.futex_seq);

        descriptions.save(&mut w)?;
        let mut locks: Vec<(Ino, u32, bool)> = Vec::new();
        for (&ino, holders) in &self.flocks {
            for (d, exclusive) in holders {
                if let Some(i) = d.upgrade().and_then(|d| descriptions.index_of(&d)) {
                    locks.push((ino, i, *exclusive));
                }
            }
        }
        locks.sort_unstable();
        w.usize(locks.len());
        for (ino, d, exclusive) in locks {
            w.usize(ino);
            w.u32(d);
            w.bool(exclusive);
        }

        // The running thread and its process, then the others.
        save_thread(
            &mut w,
            &self.regs,
            self.pc,
            self.tid,
            &self.sig,
            self.state,
            self.sleep_until,
            self.suspend_mask,
            self.write_progress,
            self.clear_tid,
            self.futex,
            self.wake_hint,
        );
        save_process(
            &mut w,
            &descriptions,
            &self.mem,
            self.brk_start,
            self.brk,
            &self.fds,
            self.cwd,
            self.umask,
            self.pid,
            &self.exe,
            self.ppid,
            self.pgid,
            self.sid,
            self.zombie,
            &self.timers,
        )?;
        w.usize(self.threads.len());
        for t in self.threads.values() {
            w.u32(t.pid);
            save_thread(
                &mut w,
                &t.regs,
                t.pc,
                t.tid,
                &t.sig,
                t.state,
                t.sleep_until,
                t.suspend_mask,
                t.write_progress,
                t.clear_tid,
                t.futex,
                t.wake_hint,
            );
        }
        w.usize(self.procs.len());
        for s in self.procs.values() {
            save_process(
                &mut w,
                &descriptions,
                &s.mem,
                s.brk_start,
                s.brk,
                &s.fds,
                s.cwd,
                s.umask,
                s.pid,
                &s.exe,
                s.ppid,
                s.pgid,
                s.sid,
                s.zombie,
                &s.timers,
            )?;
        }
        Ok(w.buf)
    }

    /// Restores a system saved by [`snapshot`](Self::snapshot) (as it
    /// came, or compressed as one zstd frame), with the note saved with it. Its monotonic clocks continue from the time it
    /// was saved. The JIT is off until [`set_jit`](Self::set_jit).
    pub fn restore(data: &[u8], host: &mut dyn Host) -> Result<(Process, Vec<u8>), SnapshotError> {
        Process::restore_with_image(data, None, host)
    }

    /// [`restore`](Self::restore) for a snapshot made over an image (see
    /// [`snapshot_image`](crate::snapshot_image)), which must be `image`.
    /// Files the restored system has mapped or open are read from it
    /// through the host; while some are on their way this fails with
    /// [`SnapshotError::Pending`]: call again once they are here.
    pub fn restore_with_image(
        data: &[u8],
        image: Option<&crate::Image>,
        host: &mut dyn Host,
    ) -> Result<(Process, Vec<u8>), SnapshotError> {
        let data = crate::snapshot::unpack(data)?;
        let r = &mut crate::snapshot::begin_read(&data, image, crate::snapshot::SYSTEM)?;
        // Every file of the image needed now is asked for before anything
        // else is read: one wait, not one per file.
        let mut pending = false;
        for _ in 0..r.len()? {
            let entry = r.u32()?;
            let Some(store) = r.image.as_mut() else {
                return Err(SnapshotError::Format("image files without an image".into()));
            };
            match store.entry(entry, host) {
                Ok(_) => {}
                Err(crate::image::PENDING) => pending = true,
                Err(_) => return Err(SnapshotError::Format("unreadable image file".into())),
            }
        }
        if pending {
            return Err(SnapshotError::Pending);
        }
        r.host = Some(host);
        let note = r.bytes()?;
        let saved_now = r.i128()?;
        let fs = Fs::load(r)?;
        let tty = Tty::load(r)?;
        let tty_pgrp = r.u32()?;
        let next_pid = r.u32()?;
        let init = r.u32()?;
        let blocks_executed = r.u64()?;
        let instructions_executed = r.u64()?;
        let syscalls_executed = r.u64()?;
        let futex_seq = r.u64()?;

        let descriptions = load_descriptions(r)?;
        let mut flocks = Flocks::default();
        for _ in 0..r.len()? {
            let ino = r.usize()?;
            let d = descriptions
                .get(r.u32()? as usize)
                .ok_or_else(|| SnapshotError::Format("bad lock".into()))?;
            let exclusive = r.bool()?;
            flocks
                .entry(ino)
                .or_default()
                .push((Rc::downgrade(d), exclusive));
        }

        let t = load_thread(r)?;
        let p = load_process(r, &descriptions)?;
        let mut threads = BTreeMap::new();
        for _ in 0..r.len()? {
            let pid = r.u32()?;
            let s = load_thread(r)?;
            threads.insert(
                s.tid,
                Thread {
                    regs: s.regs,
                    pc: s.pc,
                    tid: s.tid,
                    pid,
                    sig: s.sig,
                    state: s.state,
                    sleep_until: s.sleep_until,
                    suspend_mask: s.suspend_mask,
                    write_progress: s.write_progress,
                    clear_tid: s.clear_tid,
                    futex: s.futex,
                    wake_hint: s.wake_hint,
                },
            );
        }
        let mut procs = BTreeMap::new();
        for _ in 0..r.len()? {
            let s = load_process(r, &descriptions)?;
            procs.insert(
                s.pid,
                Shared {
                    mem: s.mem,
                    brk_start: s.brk_start,
                    brk: s.brk,
                    fds: s.fds,
                    cwd: s.cwd,
                    umask: s.umask,
                    cache: Translations::default(),
                    pid: s.pid,
                    exe: s.exe,
                    ppid: s.ppid,
                    pgid: s.pgid,
                    sid: s.sid,
                    zombie: s.zombie,
                    timers: s.timers,
                },
            );
        }
        if !r.at_end() {
            return Err(SnapshotError::Format("trailing bytes".into()));
        }
        let host = r.host.take().expect("set above");
        let mut fs = fs;
        fs.image = r.image.take();
        // Open files saved by number are read now: descriptors expect
        // their contents at hand.
        for d in &descriptions {
            if let crate::fd::Target::Node(ino) = d.borrow().target
                && fs.read_in(ino, host) == Err(crate::image::PENDING)
            {
                r.pending = true;
            }
        }
        if r.pending {
            return Err(SnapshotError::Pending);
        }
        let process = Process {
            regs: t.regs,
            pc: t.pc,
            tid: t.tid,
            sig: t.sig,
            state: t.state,
            sleep_until: t.sleep_until,
            suspend_mask: t.suspend_mask,
            write_progress: t.write_progress,
            clear_tid: t.clear_tid,
            futex: t.futex,
            wake_hint: t.wake_hint,
            mem: p.mem,
            brk_start: p.brk_start,
            brk: p.brk,
            fds: p.fds,
            cwd: p.cwd,
            umask: p.umask,
            cache: Translations::default(),
            pid: p.pid,
            exe: p.exe,
            ppid: p.ppid,
            pgid: p.pgid,
            sid: p.sid,
            zombie: p.zombie,
            timers: p.timers,
            tty,
            tty_pgrp,
            fs,
            flocks,
            names: Default::default(),
            threads,
            procs,
            next_pid,
            init,
            system_exit: None,
            interp: Interpreter::new(),
            blocks_executed,
            instructions_executed,
            syscalls_executed,
            futex_seq,
            last_block: Link::NONE,
            jit: None,
            yield_now: false,
            clock_shift: saved_now - host_monotonic(host),
        };
        Ok((process, note))
    }
}
