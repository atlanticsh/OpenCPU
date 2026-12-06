//! Linux signals: dispositions, masks, queued signals with their
//! `siginfo_t`, the alternate signal stack, and the frame a handler runs
//! on.
//!
//! Delivering a signal to a handler pushes a frame on the guest's stack (or
//! its alternate stack, for `SA_ONSTACK` handlers) with a `siginfo_t` and a
//! `ucontext_t` (the interrupted registers, signal mask and alternate stack,
//! laid out as Linux does on RISC-V), points `ra` at a trampoline that calls
//! `rt_sigreturn`, and jumps to the handler. `rt_sigreturn` restores
//! everything from the frame, so a handler can change where the
//! interrupted code resumes by editing the saved `pc`.

use opencpu_decode_riscv::{FReg, Reg};
use opencpu_interp::{Memory, RegFile};
use opencpu_lift_riscv::{FCSR, freg_id, reg_id};

use crate::errno::{EINVAL, ENOMEM, EPERM};
use crate::memory::GuestMemory;
use crate::process::{Pid, UID};

pub const SIGHUP: u8 = 1;
pub const SIGILL: u8 = 4;
pub const SIGTRAP: u8 = 5;
pub const SIGBUS: u8 = 7;
pub const SIGFPE: u8 = 8;
pub const SIGKILL: u8 = 9;
pub const SIGSEGV: u8 = 11;
pub const SIGPIPE: u8 = 13;
pub const SIGALRM: u8 = 14;
pub const SIGCHLD: u8 = 17;
pub const SIGCONT: u8 = 18;
pub const SIGSTOP: u8 = 19;
pub const SIGTSTP: u8 = 20;
pub const SIGTTIN: u8 = 21;
pub const SIGTTOU: u8 = 22;
pub const SIGURG: u8 = 23;
pub const SIGXCPU: u8 = 24;
pub const SIGXFSZ: u8 = 25;
pub const SIGWINCH: u8 = 28;
pub const SIGSYS: u8 = 31;
/// The first real-time signal (the kernel's; C libraries reserve a few).
pub const SIGRTMIN: u8 = 32;
/// Highest signal number (real-time signals included).
pub const NSIG: u8 = 64;

pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;

pub const SA_NOCLDSTOP: u64 = 1;
pub const SA_ONSTACK: u64 = 0x0800_0000;
pub const SA_RESTART: u64 = 0x1000_0000;
pub const SA_NODEFER: u64 = 0x4000_0000;
pub const SA_RESETHAND: u64 = 0x8000_0000;

// `si_code`: who sent a signal, or why.
pub const SI_USER: i32 = 0;
pub const SI_KERNEL: i32 = 0x80;
pub const SI_TIMER: i32 = -2;
pub const SI_TKILL: i32 = -6;
pub const SEGV_MAPERR: i32 = 1;
pub const SEGV_ACCERR: i32 = 2;
pub const ILL_ILLOPC: i32 = 1;
pub const TRAP_BRKPT: i32 = 1;
pub const BUS_ADRALN: i32 = 1;
pub const FPE_INTDIV: i32 = 1;
pub const CLD_EXITED: i32 = 1;
pub const CLD_KILLED: i32 = 2;
pub const CLD_STOPPED: i32 = 5;
pub const CLD_CONTINUED: i32 = 6;

/// The bit of signal `sig` in a mask.
pub const fn bit(sig: u8) -> u64 {
    1 << (sig - 1)
}

/// Signals that can be neither caught, blocked nor ignored.
pub const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);

/// Signals raised by the instruction a thread runs. Linux delivers them
/// before any other pending signal.
const SYNCHRONOUS: u64 =
    bit(SIGSEGV) | bit(SIGBUS) | bit(SIGILL) | bit(SIGTRAP) | bit(SIGFPE) | bit(SIGSYS);

/// Real-time signals one thread can have queued. Linux's limit,
/// `RLIMIT_SIGPENDING`, is per user and in the thousands.
const MAX_QUEUED: usize = 4096;

/// How a process handles one signal (the kernel's `struct sigaction` on
/// RISC-V: handler, flags, mask; 24 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sigaction {
    pub handler: u64,
    pub flags: u64,
    pub mask: u64,
}

impl Sigaction {
    pub fn to_bytes(self) -> [u8; 24] {
        let mut b = [0u8; 24];
        b[0..8].copy_from_slice(&self.handler.to_le_bytes());
        b[8..16].copy_from_slice(&self.flags.to_le_bytes());
        b[16..24].copy_from_slice(&self.mask.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Sigaction {
        let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        Sigaction {
            handler: word(0),
            flags: word(8),
            mask: word(16),
        }
    }
}

/// A signal with what Linux tells its handler about it: a `siginfo_t` as
/// laid out on 64-bit Linux (128 bytes: `si_signo`, `si_errno`, `si_code`,
/// then a union whose fields depend on the code).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SigInfo([u8; SigInfo::SIZE]);

impl std::fmt::Debug for SigInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SigInfo({}, code {})", self.signo(), self.code())
    }
}

impl SigInfo {
    pub const SIZE: usize = 128;

    fn new(sig: u8, code: i32) -> SigInfo {
        let mut info = SigInfo([0; SigInfo::SIZE]);
        info.put32(0, u32::from(sig));
        info.put32(8, code as u32);
        info
    }

    /// Sent by the kernel itself: the terminal's `SIGINT`, `SIGWINCH`,
    /// `setitimer`'s `SIGALRM` (`SI_KERNEL`, no sender).
    pub fn kernel(sig: u8) -> SigInfo {
        SigInfo::new(sig, SI_KERNEL)
    }

    /// Sent by process `pid`: `kill` (`SI_USER`), `tkill`/`tgkill`
    /// (`SI_TKILL`).
    pub fn sender(sig: u8, code: i32, pid: Pid) -> SigInfo {
        let mut info = SigInfo::new(sig, code);
        info.put32(16, pid);
        info.put32(20, UID as u32);
        info
    }

    /// Raised by an instruction: the faulting address in `si_addr`.
    pub fn fault(sig: u8, code: i32, addr: u64) -> SigInfo {
        let mut info = SigInfo::new(sig, code);
        info.put64(16, addr);
        info
    }

    /// `SIGCHLD` for child `pid` of real user `uid`: `CLD_EXITED` with
    /// its exit code, `CLD_KILLED` with the signal, `CLD_STOPPED` with the
    /// stop signal, `CLD_CONTINUED`. CPU times are reported as 0.
    pub fn child(code: i32, pid: Pid, status: i32, uid: u32) -> SigInfo {
        let mut info = SigInfo::new(SIGCHLD, code);
        info.put32(16, pid);
        info.put32(20, uid);
        info.put32(24, status as u32);
        info
    }

    /// The expiry of POSIX timer `id`, with its `sigev_value`.
    pub fn timer(sig: u8, id: i32, overrun: u32, value: u64) -> SigInfo {
        let mut info = SigInfo::new(sig, SI_TIMER);
        info.put32(16, id as u32);
        info.put32(20, overrun);
        info.put64(24, value);
        info
    }

    /// A `siginfo_t` from the guest (`rt_sigqueueinfo`), as signal `sig`.
    pub fn from_guest(sig: u8, bytes: &[u8]) -> SigInfo {
        let mut info = SigInfo([0; SigInfo::SIZE]);
        info.0.copy_from_slice(&bytes[..SigInfo::SIZE]);
        info.put32(0, u32::from(sig));
        info
    }

    pub fn signo(&self) -> u8 {
        self.get32(0) as u8
    }

    pub fn code(&self) -> i32 {
        self.get32(8) as i32
    }

    pub fn bytes(&self) -> &[u8; SigInfo::SIZE] {
        &self.0
    }

    fn get32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.0[at..at + 4].try_into().unwrap())
    }

    fn get64(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.0[at..at + 8].try_into().unwrap())
    }

    fn put32(&mut self, at: usize, v: u32) {
        self.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn put64(&mut self, at: usize, v: u64) {
        self.0[at..at + 8].copy_from_slice(&v.to_le_bytes());
    }

    /// The `struct signalfd_siginfo` a signalfd read returns: the fields of
    /// the union that the code says are there, as Linux's
    /// `signalfd_copyinfo` copies them.
    pub fn signalfd_record(&self) -> [u8; SigInfo::SIZE] {
        let mut out = SigInfo([0; SigInfo::SIZE]);
        // signo, errno, code: the same place in both.
        out.0[..12].copy_from_slice(&self.0[..12]);
        let (sig, code) = (self.signo(), self.code());
        let by_kernel = code > SI_USER && code < SI_KERNEL;
        if by_kernel && matches!(sig, SIGILL | SIGFPE | SIGSEGV | SIGBUS | SIGTRAP) {
            out.put64(72, self.get64(16)); // ssi_addr
        } else if by_kernel && sig == SIGCHLD {
            out.put32(12, self.get32(16)); // ssi_pid
            out.put32(16, self.get32(20)); // ssi_uid
            out.put32(40, self.get32(24)); // ssi_status
        } else if code == SI_TIMER {
            out.put32(24, self.get32(16)); // ssi_tid
            out.put32(32, self.get32(20)); // ssi_overrun
            out.put32(44, self.get32(24)); // ssi_int
            out.put64(48, self.get64(24)); // ssi_ptr
        } else {
            // kill, tkill, sigqueue: the sender, and the value if queued.
            out.put32(12, self.get32(16));
            out.put32(16, self.get32(20));
            if code < 0 {
                out.put32(44, self.get32(24));
                out.put64(48, self.get64(24));
            }
        }
        out.0
    }
}

/// What happens to a signal nobody handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Default {
    Terminate,
    Ignore,
    /// Job control: the process stops until `SIGCONT`.
    Stop,
}

pub fn default_action(sig: u8) -> Default {
    match sig {
        SIGCHLD | SIGCONT | SIGURG | SIGWINCH => Default::Ignore,
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => Default::Stop,
        _ => Default::Terminate,
    }
}

/// What delivering a signal does, once its disposition is looked up.
pub enum Delivery {
    Ignore,
    Terminate,
    Stop,
    Handle(Sigaction),
}

pub const SS_ONSTACK: i32 = 1;
pub const SS_DISABLE: i32 = 2;
pub const SS_AUTODISARM: u32 = 1 << 31;
const MINSIGSTKSZ: u64 = 2048;

/// A thread's alternate signal stack (`sigaltstack`), where `SA_ONSTACK`
/// handlers run, so that a thread whose stack overflowed can still handle
/// the `SIGSEGV`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltStack {
    pub sp: u64,
    pub size: u64,
    /// The flags last set (`SS_DISABLE`, 0 or `SS_ONSTACK`, plus
    /// `SS_AUTODISARM`), which the signal frame saves.
    pub flags: u32,
}

impl std::default::Default for AltStack {
    fn default() -> AltStack {
        AltStack {
            sp: 0,
            size: 0,
            flags: SS_DISABLE as u32,
        }
    }
}

impl AltStack {
    /// Whether `sp` is on the alternate stack. With `SS_AUTODISARM` a
    /// handler never is, by Linux's definition: the stack was disarmed on
    /// entry.
    pub fn contains(&self, sp: u64) -> bool {
        self.flags & SS_AUTODISARM == 0 && sp > self.sp && sp - self.sp <= self.size
    }

    /// The mode `sigaltstack` reports for a thread whose stack pointer is
    /// `sp`.
    fn mode(&self, sp: u64) -> i32 {
        if self.size == 0 {
            SS_DISABLE
        } else if self.contains(sp) {
            SS_ONSTACK
        } else {
            0
        }
    }

    /// The `stack_t` `sigaltstack` reports (24 bytes).
    pub fn report(&self, sp: u64) -> [u8; 24] {
        let flags = self.mode(sp) as u32 | (self.flags & SS_AUTODISARM);
        stack_t(self.sp, flags, self.size)
    }

    /// `sigaltstack` with a new `stack_t`, for a thread whose stack pointer
    /// is `sp`.
    pub fn set(&mut self, new_sp: u64, flags: u32, size: u64, sp: u64) -> Result<(), i64> {
        if self.contains(sp) {
            return Err(EPERM);
        }
        let mode = (flags & !SS_AUTODISARM) as i32;
        if mode != SS_DISABLE && mode != SS_ONSTACK && mode != 0 {
            return Err(EINVAL);
        }
        if mode == SS_DISABLE {
            *self = AltStack {
                sp: 0,
                size: 0,
                flags,
            };
        } else if size < MINSIGSTKSZ {
            return Err(ENOMEM);
        } else {
            *self = AltStack {
                sp: new_sp,
                size,
                flags,
            };
        }
        Ok(())
    }
}

fn stack_t(sp: u64, flags: u32, size: u64) -> [u8; 24] {
    let mut b = [0u8; 24];
    b[0..8].copy_from_slice(&sp.to_le_bytes());
    b[8..12].copy_from_slice(&flags.to_le_bytes());
    b[16..24].copy_from_slice(&size.to_le_bytes());
    b
}

/// A task's signal state.
#[derive(Clone, Debug)]
pub struct Signals {
    /// Indexed by signal number − 1.
    pub actions: [Sigaction; NSIG as usize],
    /// Blocked signals.
    pub mask: u64,
    /// Signals sent but not delivered yet: the signals in `queued`.
    pub pending: u64,
    /// Their `siginfo`, in the order they were sent: at most one per
    /// standard signal, any number of each real-time signal.
    queued: Vec<SigInfo>,
    pub altstack: AltStack,
}

impl std::default::Default for Signals {
    fn default() -> Signals {
        Signals {
            actions: [Sigaction::default(); NSIG as usize],
            mask: 0,
            pending: 0,
            queued: Vec::new(),
            altstack: AltStack::default(),
        }
    }
}

impl Signals {
    /// What a new task inherits: handlers, mask and alternate stack, but no
    /// pending signals.
    pub fn inherit(&self) -> Signals {
        Signals {
            actions: self.actions,
            mask: self.mask,
            pending: 0,
            queued: Vec::new(),
            altstack: self.altstack,
        }
    }

    /// The lowest pending signal that is not blocked, synchronous ones
    /// (faults) first.
    pub fn next_deliverable(&self) -> Option<u8> {
        next_of(self.pending & (!self.mask | UNBLOCKABLE))
    }

    /// The pending signal of `set` to take next, in the same order.
    pub fn next_in(&self, set: u64) -> Option<u8> {
        next_of(self.pending & set)
    }

    /// Queues a signal. Ignored signals are dropped right away, as Linux
    /// does, unless blocked: the disposition may change before they are
    /// unblocked, and `sigwaitinfo` takes blocked signals whatever their
    /// disposition. A standard signal already pending is not queued twice,
    /// and a timer's signal still pending counts an overrun instead.
    /// Returns false if the real-time queue is full.
    pub fn send(&mut self, info: SigInfo) -> bool {
        let sig = info.signo();
        if sig == 0 || sig > NSIG {
            return true;
        }
        if bit(sig) & (UNBLOCKABLE | self.mask) == 0 {
            let action = self.actions[usize::from(sig - 1)];
            let ignored = action.handler == SIG_IGN
                || (action.handler == SIG_DFL && default_action(sig) == Default::Ignore);
            if ignored {
                return true;
            }
        }
        if info.code() == SI_TIMER {
            let id = info.get32(16);
            if let Some(q) = self
                .queued
                .iter_mut()
                .find(|q| q.signo() == sig && q.code() == SI_TIMER && q.get32(16) == id)
            {
                let overrun = q.get32(20).saturating_add(1 + info.get32(20));
                q.put32(20, overrun.min(i32::MAX as u32));
                return true;
            }
        }
        if self.pending & bit(sig) != 0 && sig < SIGRTMIN {
            return true;
        }
        if sig >= SIGRTMIN && self.queued.len() >= MAX_QUEUED {
            return false;
        }
        self.queued.push(info);
        self.pending |= bit(sig);
        true
    }

    /// Takes the oldest instance of pending signal `sig` off the queue.
    pub fn dequeue(&mut self, sig: u8) -> Option<SigInfo> {
        let i = self.queued.iter().position(|q| q.signo() == sig)?;
        let info = self.queued.remove(i);
        if !self.queued.iter().any(|q| q.signo() == sig) {
            self.pending &= !bit(sig);
        }
        Some(info)
    }

    /// Drops every pending instance of `sig` (it became ignored).
    pub fn discard(&mut self, sig: u8) {
        self.queued.retain(|q| q.signo() != sig);
        self.pending &= !bit(sig);
    }

    /// Takes `sig` off the pending set and decides what to do with it.
    pub fn take(&mut self, sig: u8) -> (Delivery, SigInfo) {
        let info = self.dequeue(sig).unwrap_or_else(|| SigInfo::kernel(sig));
        if sig == SIGKILL {
            return (Delivery::Terminate, info);
        }
        if sig == SIGSTOP {
            return (Delivery::Stop, info);
        }
        let idx = usize::from(sig - 1);
        let action = self.actions[idx];
        let delivery = match action.handler {
            SIG_IGN => Delivery::Ignore,
            SIG_DFL => match default_action(sig) {
                Default::Ignore => Delivery::Ignore,
                Default::Terminate => Delivery::Terminate,
                Default::Stop => Delivery::Stop,
            },
            _ => {
                if action.flags & SA_RESETHAND != 0 {
                    self.actions[idx] = Sigaction::default();
                }
                Delivery::Handle(action)
            }
        };
        (delivery, info)
    }

    /// After `execve`: handlers go back to the default, ignored signals stay
    /// ignored, and the alternate stack is gone; the mask and pending
    /// signals are kept.
    pub fn reset_handlers(&mut self) {
        for action in &mut self.actions {
            if action.handler != SIG_IGN {
                *action = Sigaction::default();
            }
        }
        self.altstack = AltStack::default();
    }
}

fn next_of(ready: u64) -> Option<u8> {
    let ready = if ready & SYNCHRONOUS != 0 {
        ready & SYNCHRONOUS
    } else {
        ready
    };
    (ready != 0).then(|| ready.trailing_zeros() as u8 + 1)
}

// Frame layout: siginfo_t (128 bytes), then ucontext_t.
const SIGINFO_SIZE: u64 = SigInfo::SIZE as u64;
/// `uc_stack` within `ucontext_t` (after `uc_flags` and `uc_link`).
const UC_STACK: u64 = 16;
/// `uc_sigmask` within `ucontext_t`.
const UC_SIGMASK: u64 = 40;
/// `uc_mcontext` within `ucontext_t`: `sc_regs` (pc, x1-x31), then the
/// D-extension state (f0-f31, fcsr).
const UC_MCONTEXT: u64 = 176;
const FP_STATE: u64 = UC_MCONTEXT + 32 * 8;
const FRAME_SIZE: u64 = (SIGINFO_SIZE + FP_STATE + 32 * 8 + 16 + 15) & !15;

/// Pushes a signal frame and sets the registers to run
/// `action.handler(sig, &info, &ucontext)`, returning through `trampoline`.
/// `pc` is where the interrupted code resumes. The frame goes below the
/// stack pointer, or at the top of the alternate stack for an `SA_ONSTACK`
/// handler when the thread is not on it already. Returns false if the
/// frame cannot be written (the stack overflowed): the caller then raises
/// `SIGSEGV`.
#[allow(clippy::too_many_arguments)]
pub fn push_frame(
    mem: &mut GuestMemory,
    regs: &mut RegFile,
    pc: &mut u64,
    info: &SigInfo,
    action: Sigaction,
    old_mask: u64,
    altstack: &mut AltStack,
    trampoline: u64,
) -> bool {
    let user_sp = regs.get(reg_id(Reg::SP)) as u64;
    let sp = if action.flags & SA_ONSTACK != 0 && altstack.mode(user_sp) == 0 {
        altstack.sp + altstack.size
    } else {
        user_sp
    };
    let frame = sp.wrapping_sub(FRAME_SIZE) & !15;
    if altstack.contains(sp) && !altstack.contains(frame) {
        // The alternate stack overflowed.
        return false;
    }
    let mut buf = vec![0u8; FRAME_SIZE as usize];
    buf[..SigInfo::SIZE].copy_from_slice(info.bytes());
    let uc = SIGINFO_SIZE as usize;
    let at = uc + UC_STACK as usize;
    buf[at..at + 24].copy_from_slice(&stack_t(altstack.sp, altstack.flags, altstack.size));
    let put = |buf: &mut Vec<u8>, at: u64, v: u64| {
        let at = uc + at as usize;
        buf[at..at + 8].copy_from_slice(&v.to_le_bytes());
    };
    put(&mut buf, UC_SIGMASK, old_mask);
    put(&mut buf, UC_MCONTEXT, *pc);
    for i in 1..32u8 {
        let v = regs.get(reg_id(Reg::new(i).unwrap())) as u64;
        put(&mut buf, UC_MCONTEXT + u64::from(i) * 8, v);
    }
    for i in 0..32u8 {
        let v = regs.get(freg_id(FReg::new(i).unwrap())) as u64;
        put(&mut buf, FP_STATE + u64::from(i) * 8, v);
    }
    put(&mut buf, FP_STATE + 32 * 8, regs.get(FCSR) as u64);
    if mem.write(frame, &buf).is_err() {
        return false;
    }
    if altstack.flags & SS_AUTODISARM != 0 {
        *altstack = AltStack::default();
    }
    regs.set(reg_id(Reg::A0), u128::from(info.signo()));
    regs.set(reg_id(Reg::A1), u128::from(frame));
    regs.set(reg_id(Reg::A2), u128::from(frame + SIGINFO_SIZE));
    regs.set(reg_id(Reg::SP), u128::from(frame));
    regs.set(reg_id(Reg::RA), u128::from(trampoline));
    // a0-a2 are set whether or not the handler asked for SA_SIGINFO.
    *pc = action.handler;
    true
}

/// `rt_sigreturn`: restores the registers, `pc` and the signal mask from
/// the frame at `sp`, and the alternate stack the frame saved (which Linux
/// ignores while the thread is still on it, as when one handler interrupted
/// another). Returns the mask, or `None` if the frame is unreadable.
pub fn pop_frame(
    mem: &mut GuestMemory,
    regs: &mut RegFile,
    pc: &mut u64,
    altstack: &mut AltStack,
) -> Option<u64> {
    let frame = regs.get(reg_id(Reg::SP)) as u64;
    let mut buf = vec![0u8; FRAME_SIZE as usize];
    mem.read(frame, &mut buf).ok()?;
    let uc = SIGINFO_SIZE as usize;
    let get = |at: u64| {
        let at = uc + at as usize;
        u64::from_le_bytes(buf[at..at + 8].try_into().unwrap())
    };
    *pc = get(UC_MCONTEXT);
    for i in 1..32u8 {
        regs.set(
            reg_id(Reg::new(i).unwrap()),
            u128::from(get(UC_MCONTEXT + u64::from(i) * 8)),
        );
    }
    for i in 0..32u8 {
        regs.set(
            freg_id(FReg::new(i).unwrap()),
            u128::from(get(FP_STATE + u64::from(i) * 8)),
        );
    }
    regs.set(FCSR, u128::from(get(FP_STATE + 32 * 8)));
    let sp = regs.get(reg_id(Reg::SP)) as u64;
    let _ = altstack.set(
        get(UC_STACK),
        get(UC_STACK + 8) as u32,
        get(UC_STACK + 16),
        sp,
    );
    Some(get(UC_SIGMASK))
}

/// The name of a signal (`SIGTERM`…), or `None` for an unnamed number.
pub fn name(sig: u8) -> Option<&'static str> {
    const NAMES: [&str; 31] = [
        "SIGHUP",
        "SIGINT",
        "SIGQUIT",
        "SIGILL",
        "SIGTRAP",
        "SIGABRT",
        "SIGBUS",
        "SIGFPE",
        "SIGKILL",
        "SIGUSR1",
        "SIGSEGV",
        "SIGUSR2",
        "SIGPIPE",
        "SIGALRM",
        "SIGTERM",
        "SIGSTKFLT",
        "SIGCHLD",
        "SIGCONT",
        "SIGSTOP",
        "SIGTSTP",
        "SIGTTIN",
        "SIGTTOU",
        "SIGURG",
        "SIGXCPU",
        "SIGXFSZ",
        "SIGVTALRM",
        "SIGPROF",
        "SIGWINCH",
        "SIGIO",
        "SIGPWR",
        "SIGSYS",
    ];
    NAMES.get(usize::from(sig).checked_sub(1)?).copied()
}

// ---- Snapshots ----------------------------------------------------------

use crate::snapshot::{Reader, Result as SnapResult, Writer};

impl Signals {
    pub(crate) fn save(&self, w: &mut Writer) {
        for a in &self.actions {
            w.u64(a.handler);
            w.u64(a.flags);
            w.u64(a.mask);
        }
        w.u64(self.mask);
        w.u64(self.pending);
        w.usize(self.queued.len());
        for info in &self.queued {
            w.buf.extend_from_slice(info.bytes());
        }
        w.u64(self.altstack.sp);
        w.u64(self.altstack.size);
        w.u32(self.altstack.flags);
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<Signals> {
        let mut s = Signals::default();
        for a in s.actions.iter_mut() {
            a.handler = r.u64()?;
            a.flags = r.u64()?;
            a.mask = r.u64()?;
        }
        s.mask = r.u64()?;
        s.pending = r.u64()?;
        for _ in 0..r.len()? {
            s.queued.push(SigInfo(r.array::<{ SigInfo::SIZE }>()?));
        }
        s.altstack.sp = r.u64()?;
        s.altstack.size = r.u64()?;
        s.altstack.flags = r.u32()?;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_signals_coalesce_and_real_time_ones_queue() {
        let mut s = Signals::default();
        s.actions[usize::from(SIGRTMIN - 1)].handler = 0x1000;
        s.actions[9].handler = 0x1000; // SIGUSR1
        for value in [1, 2] {
            let mut info = SigInfo::sender(SIGRTMIN, -1, 5);
            info.put64(24, value);
            s.send(info);
            s.send(SigInfo::sender(10, SI_USER, value as Pid));
        }
        // Lowest first; the first SIGUSR1 is the one kept.
        assert_eq!(s.dequeue(10).map(|i| i.get32(16)), Some(1));
        assert_eq!(s.dequeue(10), None);
        assert_eq!(s.dequeue(SIGRTMIN).map(|i| i.get64(24)), Some(1));
        assert_eq!(s.dequeue(SIGRTMIN).map(|i| i.get64(24)), Some(2));
        assert_eq!(s.pending, 0);
    }

    #[test]
    fn faults_go_first_and_blocked_ignored_signals_stay_pending() {
        let mut s = Signals::default();
        s.send(SigInfo::kernel(2)); // SIGINT
        s.send(SigInfo::fault(SIGSEGV, SEGV_MAPERR, 0));
        assert_eq!(s.next_deliverable(), Some(SIGSEGV));
        // SIGCHLD is ignored by default: dropped unless blocked.
        s.send(SigInfo::child(CLD_EXITED, 9, 0, 1000));
        assert_eq!(s.pending & bit(SIGCHLD), 0);
        s.mask = bit(SIGCHLD);
        s.send(SigInfo::child(CLD_EXITED, 9, 0, 1000));
        assert_eq!(s.next_in(bit(SIGCHLD)), Some(SIGCHLD));
    }

    #[test]
    fn a_pending_timer_signal_counts_overruns() {
        let mut s = Signals {
            mask: bit(SIGRTMIN),
            ..Signals::default()
        };
        s.send(SigInfo::timer(SIGRTMIN, 3, 0, 7));
        s.send(SigInfo::timer(SIGRTMIN, 3, 2, 7));
        let info = s.dequeue(SIGRTMIN).unwrap();
        assert_eq!((info.get32(20), s.dequeue(SIGRTMIN)), (3, None));
    }

    #[test]
    fn sigaltstack_rules() {
        let mut alt = AltStack::default();
        assert_eq!(alt.report(0x9000)[8], SS_DISABLE as u8);
        assert_eq!(alt.set(0x1000, 0, 1000, 0x9000), Err(ENOMEM));
        assert_eq!(alt.set(0x1000, 7, 0x4000, 0x9000), Err(EINVAL));
        assert_eq!(alt.set(0x1000, 0, 0x4000, 0x9000), Ok(()));
        // On it: reported, and it cannot change.
        assert_eq!(alt.report(0x3000)[8], SS_ONSTACK as u8);
        assert_eq!(alt.set(0x1000, SS_DISABLE as u32, 0, 0x3000), Err(EPERM));
        // SS_AUTODISARM: a thread never counts as on it, and the report
        // keeps the flag.
        assert_eq!(alt.set(0x1000, SS_AUTODISARM, 0x4000, 0x9000), Ok(()));
        assert!(!alt.contains(0x3000));
        let flags = u32::from_le_bytes(alt.report(0x3000)[8..12].try_into().unwrap());
        assert_eq!(flags, SS_AUTODISARM);
    }

    #[test]
    fn autodisarm_disarms_in_the_handler_and_rearms_on_return() {
        let mut mem = GuestMemory::new();
        mem.map(0x10000, 0x20000);
        let mut regs = RegFile::new(&opencpu_lift_riscv::REGS);
        regs.set(reg_id(Reg::SP), 0x2f000);
        let mut pc = 0x1234;
        let mut alt = AltStack::default();
        alt.set(0x10000, SS_AUTODISARM, 0x8000, 0x2f000).unwrap();
        let action = Sigaction {
            handler: 0x5000,
            flags: SA_ONSTACK,
            mask: 0,
        };
        let info = SigInfo::kernel(10);
        assert!(push_frame(
            &mut mem, &mut regs, &mut pc, &info, action, 0, &mut alt, 0
        ));
        let sp = regs.get(reg_id(Reg::SP)) as u64;
        assert!((0x10000..0x18000).contains(&sp));
        assert_eq!((pc, alt), (0x5000, AltStack::default()));
        assert_eq!(pop_frame(&mut mem, &mut regs, &mut pc, &mut alt), Some(0));
        assert_eq!(pc, 0x1234);
        assert_eq!(
            (alt.sp, alt.size, alt.flags),
            (0x10000, 0x8000, SS_AUTODISARM)
        );
    }
}
