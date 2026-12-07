//! What a machine tells its host besides output: every program's start and
//! end ([`ProcEvent`]), what it is doing or waiting on ([`Activity`]), and
//! which files it read from its image ([`ImageLoad`]). An interface shows
//! them as they happen ("`npm` ran `node`, which ran `sh`", "loading
//! `libpython3.12.so`", "waiting for input").

use super::{Exit, Pid, Process, State};
use crate::fd::Target;
use crate::fs::Ino;
use crate::host::Host;
use crate::syscall::{BlockReason, nr};

/// A program started or ended, anywhere in the machine (see
/// [`Process::set_proc_events`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcEvent {
    /// A program now runs in `pid`: after a successful `execve`, or
    /// started by the host. A `fork` alone is not reported: the child
    /// runs the same program until it calls `execve`.
    Exec {
        pid: Pid,
        ppid: Pid,
        argv: Vec<Vec<u8>>,
        /// Its working directory.
        cwd: Vec<u8>,
        /// Its effective user.
        uid: u32,
        /// Whether its standard output is a terminal.
        tty: bool,
    },
    /// Process `pid` ended (it is a zombie, or already reaped by init).
    Exit {
        pid: Pid,
        exit: Exit,
        /// Its CPU time, its threads' and its reaped children's
        /// (nanoseconds).
        cpu_ns: u64,
    },
}

/// What a machine is doing (see [`Process::activity`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    /// No program left: only init.
    Idle,
    /// A thread can run: call [`step`](Process::step).
    Running,
    /// Every thread waits; for the first one found waiting on the most
    /// interesting thing (in the order of [`WaitReason`]'s variants).
    Waiting { pid: Pid, on: WaitReason },
}

/// What a waiting thread waits on, most interesting first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitReason {
    /// Pieces of the image holding this file (the host was asked for
    /// them).
    Image { path: Vec<u8> },
    /// Input: a read from a pipe, a terminal or another descriptor that
    /// is not a socket, or `poll` on such descriptors.
    Input,
    /// Room to write: a full pipe or terminal whose reader (perhaps the
    /// host) has not read yet.
    Output,
    /// The network: a socket call, or `poll` in a process with a socket.
    Network,
    /// Time: `nanosleep`, or `poll` with no descriptor and a timeout.
    Timer,
    /// A child: `wait4`, `waitid`, or a `vfork` child still running.
    Child,
    /// Anything else: a stopped process, a futex, `sigsuspend`, a lock.
    Other,
}

/// What a waiting thread waits on, as recorded when its call blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    Image(Ino),
    Input,
    Output,
    Network,
    Timer,
    Child,
    Other,
}

impl Wait {
    /// Lower is more interesting.
    fn rank(self) -> u8 {
        match self {
            Wait::Image(_) => 0,
            Wait::Input => 1,
            Wait::Output => 2,
            Wait::Network => 3,
            Wait::Timer => 4,
            Wait::Child => 5,
            Wait::Other => 6,
        }
    }
}

/// A file read in from the image (see [`Process::take_image_loads`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageLoad {
    pub path: Vec<u8>,
    pub bytes: u64,
    /// The process that read it, or for whose start it was read; `None`
    /// for the host's own reads ([`fs_read`](Process::fs_read)).
    pub pid: Option<Pid>,
}

/// Image loads kept for the host at most: a host that never takes them
/// does not make the machine grow.
const LOADS_KEPT: usize = 4096;

impl Process {
    /// Turns the reports of programs starting and ending on or off (off
    /// by default, and on a machine only). Turning them off drops those
    /// not taken.
    pub fn set_proc_events(&mut self, on: bool) {
        if let Some(m) = &mut self.machine {
            m.proc_events = on.then(Vec::new);
        }
    }

    /// The programs that started and ended since the last call, in order.
    pub fn take_proc_events(&mut self) -> Vec<ProcEvent> {
        self.machine
            .as_mut()
            .and_then(|m| m.proc_events.as_mut())
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// Records a report if they are on.
    pub(super) fn proc_event(&mut self, event: ProcEvent) {
        if let Some(events) = self.machine.as_mut().and_then(|m| m.proc_events.as_mut()) {
            events.push(event);
        }
    }

    /// Reports the program the running process now runs (after `execve`).
    pub(super) fn report_exec(&mut self, host: &mut dyn Host) {
        if !self
            .machine
            .as_ref()
            .is_some_and(|m| m.proc_events.is_some())
        {
            return;
        }
        let argv = argv_of(&self.task.cmdline);
        let tty = match self.fds.get(1).map(|d| d.borrow().target.clone()) {
            Some(Target::Pty(_)) => true,
            Some(Target::Host(fd)) => host.is_tty(fd),
            _ => false,
        };
        let event = ProcEvent::Exec {
            pid: self.pid,
            ppid: self.ppid,
            argv,
            cwd: self.fs.path_of(self.cwd),
            uid: self.task.cred.euid,
            tty,
        };
        self.proc_event(event);
    }

    /// Files read in from the image since the last call, in order (at most
    /// the last few thousand): what a status line shows while a program
    /// loads. Machines only.
    pub fn take_image_loads(&mut self) -> Vec<ImageLoad> {
        self.fs
            .loads
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// Keeps the image loads list bounded.
    pub(super) fn trim_image_loads(&mut self) {
        if let Some(loads) = &mut self.fs.loads
            && loads.len() > LOADS_KEPT
        {
            let extra = loads.len() - LOADS_KEPT;
            loads.drain(..extra);
        }
    }

    /// Records what the running thread waits on after system call
    /// `number` (with arguments `a`) blocked, or that it no longer waits.
    pub(crate) fn note_wait(&mut self, number: u64, a: [u64; 6], blocked: bool) {
        let tid = self.tid;
        let wait = blocked.then(|| self.classify_wait(number, a));
        let Some(m) = &mut self.machine else {
            return;
        };
        match wait {
            Some(w) => {
                m.waits.insert(tid, w);
            }
            None => {
                m.waits.remove(&tid);
            }
        }
    }

    fn classify_wait(&self, number: u64, a: [u64; 6]) -> Wait {
        if let Some(ino) = self.fs.pending {
            return Wait::Image(ino);
        }
        let on_fd =
            |fd: u64, write: bool| match self.fds.get(fd as i32).map(|d| d.borrow().target.clone())
            {
                Some(Target::Socket(_)) => Wait::Network,
                _ if write => Wait::Output,
                _ => Wait::Input,
            };
        match number {
            nr::WAIT4 | nr::WAITID => Wait::Child,
            nr::NANOSLEEP | nr::CLOCK_NANOSLEEP => Wait::Timer,
            nr::ACCEPT
            | nr::ACCEPT4
            | nr::CONNECT
            | nr::RECVFROM
            | nr::RECVMSG
            | nr::SENDTO
            | nr::SENDMSG => Wait::Network,
            nr::READ | nr::READV | nr::PREAD64 | nr::PREADV | nr::PREADV2 => on_fd(a[0], false),
            nr::WRITE | nr::WRITEV | nr::PWRITE64 | nr::PWRITEV | nr::PWRITEV2 => on_fd(a[0], true),
            nr::SENDFILE | nr::SPLICE => on_fd(a[0], true),
            nr::PPOLL | nr::PSELECT6 | nr::EPOLL_PWAIT | nr::EPOLL_PWAIT2 => {
                let (fds_count, timeout) = match number {
                    nr::PPOLL => (a[1], a[2]),
                    nr::PSELECT6 => (a[0], a[4]),
                    // epoll_pwait's timeout is in milliseconds, -1 for none.
                    _ => (1, 0),
                };
                if fds_count == 0 {
                    if timeout == 0 {
                        Wait::Other
                    } else {
                        Wait::Timer
                    }
                } else if self.fds.open_fds().into_iter().any(|fd| {
                    self.fds
                        .get(fd)
                        .is_some_and(|d| matches!(d.borrow().target, Target::Socket(_)))
                }) {
                    Wait::Network
                } else {
                    Wait::Input
                }
            }
            _ => Wait::Other,
        }
    }

    /// What the machine is doing now: idle (only init left), running, or
    /// waiting, and on what. Cheap enough to ask after every
    /// [`step`](Self::step).
    pub fn activity(&self) -> Activity {
        let alive = self
            .processes()
            .any(|(pid, ..)| pid != self.init && self.zombie_of(pid).is_none());
        if !alive {
            return Activity::Idle;
        }
        let threads = std::iter::once((self.tid, self.pid, &self.state))
            .chain(self.threads.values().map(|t| (t.tid, t.pid, &t.state)));
        let mut best: Option<(Pid, Wait)> = None;
        for (tid, pid, state) in threads {
            if pid == self.init || matches!(state, State::Exited) {
                continue;
            }
            let wait = if self.is_stopped(pid) {
                Wait::Other
            } else {
                match state {
                    State::Running => return Activity::Running,
                    State::Blocked(BlockReason::HostInput) => Wait::Input,
                    State::Vfork(_) => Wait::Child,
                    State::Blocked(BlockReason::Retry) => self
                        .machine
                        .as_ref()
                        .and_then(|m| m.waits.get(&tid).copied())
                        .unwrap_or(Wait::Other),
                    State::Exited => continue,
                }
            };
            if best.is_none_or(|(_, b)| wait.rank() < b.rank()) {
                best = Some((pid, wait));
            }
        }
        let Some((pid, wait)) = best else {
            return Activity::Idle;
        };
        let on = match wait {
            Wait::Image(ino) if self.fs.exists(ino) => WaitReason::Image {
                path: self.fs.path_of_node(ino),
            },
            Wait::Image(_) => WaitReason::Image { path: Vec::new() },
            Wait::Input => WaitReason::Input,
            Wait::Output => WaitReason::Output,
            Wait::Network => WaitReason::Network,
            Wait::Timer => WaitReason::Timer,
            Wait::Child => WaitReason::Child,
            Wait::Other => WaitReason::Other,
        };
        Activity::Waiting { pid, on }
    }
}

/// `argv` from a `/proc/PID/cmdline` (NUL-terminated arguments).
pub(super) fn argv_of(cmdline: &[u8]) -> Vec<Vec<u8>> {
    let cmdline = cmdline.strip_suffix(b"\0").unwrap_or(cmdline);
    if cmdline.is_empty() {
        return Vec::new();
    }
    cmdline.split(|&c| c == 0).map(<[u8]>::to_vec).collect()
}
