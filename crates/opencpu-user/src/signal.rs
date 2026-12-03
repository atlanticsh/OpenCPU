//! Linux signals: dispositions, masks, and the frame a handler runs on.
//!
//! Delivering a signal to a handler pushes a frame on the guest's stack with
//! a `siginfo_t` and a `ucontext_t` (the interrupted registers and signal
//! mask, laid out as Linux does on RISC-V), points `ra` at a trampoline that
//! calls `rt_sigreturn`, and jumps to the handler. `rt_sigreturn` restores
//! everything from the frame.

use opencpu_decode_riscv::{FReg, Reg};
use opencpu_interp::{Memory, RegFile};
use opencpu_lift_riscv::{FCSR, freg_id, reg_id};

use crate::memory::GuestMemory;

pub const SIGKILL: u8 = 9;
pub const SIGPIPE: u8 = 13;
pub const SIGCHLD: u8 = 17;
pub const SIGCONT: u8 = 18;
pub const SIGSTOP: u8 = 19;
pub const SIGTSTP: u8 = 20;
pub const SIGTTIN: u8 = 21;
pub const SIGTTOU: u8 = 22;
pub const SIGURG: u8 = 23;
pub const SIGWINCH: u8 = 28;
/// Highest signal number (real-time signals included).
pub const NSIG: u8 = 64;

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

pub const SA_RESTART: u64 = 0x1000_0000;
pub const SA_NODEFER: u64 = 0x4000_0000;
pub const SA_RESETHAND: u64 = 0x8000_0000;

/// The bit of signal `sig` in a mask.
pub const fn bit(sig: u8) -> u64 {
    1 << (sig - 1)
}

/// Signals that can be neither caught, blocked nor ignored.
pub const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);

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

/// What happens to a signal nobody handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Default {
    Terminate,
    Ignore,
}

pub fn default_action(sig: u8) -> Default {
    match sig {
        SIGCHLD | SIGCONT | SIGURG | SIGWINCH => Default::Ignore,
        // No job control stops: treated as ignored.
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => Default::Ignore,
        _ => Default::Terminate,
    }
}

/// What delivering a signal does, once its disposition is looked up.
pub enum Delivery {
    Ignore,
    Terminate,
    Handle(Sigaction),
}

/// A task's signal state.
#[derive(Clone, Debug)]
pub struct Signals {
    /// Indexed by signal number − 1.
    pub actions: [Sigaction; NSIG as usize],
    /// Blocked signals.
    pub mask: u64,
    /// Signals sent but not delivered yet.
    pub pending: u64,
}

impl std::default::Default for Signals {
    fn default() -> Signals {
        Signals {
            actions: [Sigaction::default(); NSIG as usize],
            mask: 0,
            pending: 0,
        }
    }
}

impl Signals {
    /// The lowest pending signal that is not blocked.
    pub fn next_deliverable(&self) -> Option<u8> {
        let ready = self.pending & (!self.mask | UNBLOCKABLE);
        (ready != 0).then(|| ready.trailing_zeros() as u8 + 1)
    }

    /// Marks `sig` sent. Ignored signals are dropped right away, as Linux
    /// does.
    pub fn send(&mut self, sig: u8) {
        if sig == 0 || sig > NSIG {
            return;
        }
        if bit(sig) & UNBLOCKABLE == 0 {
            let action = self.actions[usize::from(sig - 1)];
            let ignored = action.handler == SIG_IGN
                || (action.handler == SIG_DFL && default_action(sig) == Default::Ignore);
            if ignored {
                return;
            }
        }
        self.pending |= bit(sig);
    }

    /// Takes `sig` off the pending set and decides what to do with it.
    pub fn take(&mut self, sig: u8) -> Delivery {
        self.pending &= !bit(sig);
        if bit(sig) & UNBLOCKABLE != 0 {
            return Delivery::Terminate;
        }
        let idx = usize::from(sig - 1);
        let action = self.actions[idx];
        match action.handler {
            SIG_IGN => Delivery::Ignore,
            SIG_DFL => match default_action(sig) {
                Default::Ignore => Delivery::Ignore,
                Default::Terminate => Delivery::Terminate,
            },
            _ => {
                if action.flags & SA_RESETHAND != 0 {
                    self.actions[idx] = Sigaction::default();
                }
                Delivery::Handle(action)
            }
        }
    }

    /// After `execve`: handlers go back to the default, ignored signals stay
    /// ignored; the mask and pending signals are kept.
    pub fn reset_handlers(&mut self) {
        for action in &mut self.actions {
            if action.handler != SIG_IGN {
                *action = Sigaction::default();
            }
        }
    }
}

// Frame layout: siginfo_t (128 bytes), then ucontext_t.
const SIGINFO_SIZE: u64 = 128;
/// `uc_sigmask` within `ucontext_t`.
const UC_SIGMASK: u64 = 40;
/// `uc_mcontext` within `ucontext_t`: `sc_regs` (pc, x1-x31), then the
/// D-extension state (f0-f31, fcsr).
const UC_MCONTEXT: u64 = 176;
const FP_STATE: u64 = UC_MCONTEXT + 32 * 8;
const FRAME_SIZE: u64 = (SIGINFO_SIZE + FP_STATE + 32 * 8 + 16 + 15) & !15;

/// Pushes a signal frame below `sp` and sets the registers to run
/// `action.handler(sig, &info, &ucontext)`, returning through `trampoline`.
/// `pc` is where the interrupted code resumes. Returns false if the stack
/// is not writable (the caller then kills the process).
pub fn push_frame(
    mem: &mut GuestMemory,
    regs: &mut RegFile,
    pc: &mut u64,
    sig: u8,
    action: Sigaction,
    old_mask: u64,
    trampoline: u64,
) -> bool {
    let sp = regs.get(reg_id(Reg::SP)) as u64;
    let frame = (sp - FRAME_SIZE) & !15;
    let mut buf = vec![0u8; FRAME_SIZE as usize];
    // siginfo_t: signo, errno, code (SI_KERNEL).
    buf[0..4].copy_from_slice(&i32::from(sig).to_le_bytes());
    buf[8..12].copy_from_slice(&0x80i32.to_le_bytes());
    let uc = SIGINFO_SIZE as usize;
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
    regs.set(reg_id(Reg::A0), u128::from(sig));
    regs.set(reg_id(Reg::A1), u128::from(frame));
    regs.set(reg_id(Reg::A2), u128::from(frame + SIGINFO_SIZE));
    regs.set(reg_id(Reg::SP), u128::from(frame));
    regs.set(reg_id(Reg::RA), u128::from(trampoline));
    // a0-a2 are set whether or not the handler asked for SA_SIGINFO.
    *pc = action.handler;
    true
}

/// `rt_sigreturn`: restores the registers, `pc` and the signal mask from
/// the frame at `sp`. Returns the mask, or `None` if the frame is
/// unreadable.
pub fn pop_frame(mem: &mut GuestMemory, regs: &mut RegFile, pc: &mut u64) -> Option<u64> {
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
