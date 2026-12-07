//! A machine: a guest system the host starts programs in, one after
//! another or side by side, instead of running one program until it ends.
//!
//! [`Process::boot`] makes the system with an init process (pid 1) that
//! runs no code: it only adopts orphans, which are reaped as they exit,
//! as an init that loops on `wait` would. [`Process::spawn`] starts a
//! program as a child of init, in its own session, with its standard
//! streams on host channels: pipes whose other ends the host reads and
//! writes, or on a pseudo-terminal whose master the host holds. When a
//! program the host started exits, an [`ExitReport`] waits in
//! [`take_exits`](Process::take_exits).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::hostfs::HostWatches;
use super::reports::{ProcEvent, Wait};
use super::{
    Exit, Pid, Process, Shared, SnapResult, State, Thread, absolute, cmdline, comm_of, load_exit,
    load_image, resolve_program, save_exit,
};
use crate::snapshot::{Reader, SnapshotError, Writer};
use opencpu_interp::RegFile;
use opencpu_lift_riscv::REGS;

use crate::cache::{Link, Translations};
use crate::errno::*;
use crate::fd::{Description, FdTable, O_WRONLY, Target};

/// `O_RDWR`: a terminal's descriptors read and write.
const O_RDWR: u32 = 2;
use crate::fs::{Fs, Ino, NodeKind, ROOT, Who};
use crate::host::Host;
use crate::memory::GuestMemory;
use crate::pipe;
use crate::signal::{self, SigInfo, Signals};
use crate::task::{Cred, RLIMITS, Task};
use crate::timers::Timers;
use crate::tty::Tty;

/// The search path of programs started without a `PATH` (Alpine's
/// default for a login shell).
const DEFAULT_PATH: &[u8] = b"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// How a machine starts, and what [`Process::spawn_spec`] fills a
/// program's start with.
#[derive(Clone, Debug)]
pub struct BootOptions {
    /// The default user, who owns `/workspace` (and their home directory,
    /// if `/etc/passwd` names one that does not exist yet).
    pub uid: u32,
    pub gid: u32,
    /// The default working directory.
    pub cwd: Vec<u8>,
    /// The default environment.
    pub envp: Vec<Vec<u8>>,
    /// The default resource limits, as [`SpawnSpec::limits`].
    pub limits: Vec<(u32, u64, u64)>,
}

impl Default for BootOptions {
    /// User 1000 in `/workspace`, with `PATH` and `TERM` set.
    fn default() -> BootOptions {
        let mut path = b"PATH=".to_vec();
        path.extend_from_slice(DEFAULT_PATH);
        BootOptions {
            uid: 1000,
            gid: 1000,
            cwd: b"/workspace".to_vec(),
            envp: vec![path, b"TERM=xterm-256color".to_vec()],
            limits: Vec::new(),
        }
    }
}

/// A program for [`Process::spawn`] to start.
#[derive(Clone, Debug, Default)]
pub struct SpawnSpec {
    /// Its arguments. `argv[0]` is the program: a path if it has a `/`,
    /// otherwise searched in the `PATH` of `envp`.
    pub argv: Vec<Vec<u8>>,
    /// Its environment (`NAME=value`). `HOME`, `USER` and `LOGNAME` are
    /// added from `/etc/passwd` when missing.
    pub envp: Vec<Vec<u8>>,
    /// Its working directory (absolute); empty means `/`.
    pub cwd: Vec<u8>,
    pub uid: u32,
    pub gid: u32,
    /// Resource limits `(resource, soft, hard)`, as `setrlimit` takes
    /// them (`RLIMIT_CPU` is 0); the others keep Linux's defaults. A CPU
    /// limit usually gets a hard limit a second above the soft one, so the
    /// program gets `SIGXCPU` first and `SIGKILL` if it ignores it.
    pub limits: Vec<(u32, u64, u64)>,
    /// Where its standard streams go.
    pub stdio: Stdio,
}

/// A start by forking a waiting process ([`Process::spawn_fork`]).
#[derive(Clone, Debug, Default)]
pub struct ForkSpec {
    /// What the start is reported as ([`ProcEvent::Exec`] and
    /// `/proc/PID/cmdline`); the child itself learns what to do from
    /// `request`.
    pub argv: Vec<Vec<u8>>,
    /// The bytes the child reads on `request_fd` (at most 64 KiB), before
    /// end of file.
    pub request: Vec<u8>,
    /// The descriptor the waiting process reads (3 or above).
    pub request_fd: i32,
    /// Must be the waiting process's user and group.
    pub uid: u32,
    pub gid: u32,
    /// Resource limits `(resource, soft, hard)` of the child.
    pub limits: Vec<(u32, u64, u64)>,
}

/// Where a started program's standard streams go.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stdio {
    /// Three pipes: the host writes standard input and reads standard
    /// output and error, each on its own channel.
    #[default]
    Pipes,
    /// A new pseudo-terminal of this size, the program's controlling
    /// terminal (it leads the terminal's session and foreground group).
    /// The host holds the master: one channel for typing keys (Ctrl-C
    /// included) and reading what the terminal shows.
    Terminal { rows: u16, cols: u16 },
}

/// A program [`Process::spawn`] started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spawned {
    pub pid: Pid,
    /// The host channels of its standard input, output and error: the
    /// same channel three times for a terminal.
    pub stdin: u32,
    pub stdout: u32,
    pub stderr: u32,
}

/// How a program the host started ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExitReport {
    pub pid: Pid,
    pub exit: Exit,
    /// CPU time of the process, its threads and the children it reaped
    /// (nanoseconds).
    pub cpu_ns: u64,
    /// The largest resident size it or a child it reaped reached (KiB).
    pub max_rss_kib: u64,
    /// The resource limit that ended it, if one did.
    pub limit: Option<Limit>,
}

/// A resource limit that ended a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// `RLIMIT_CPU`: killed by `SIGXCPU` or, past the hard limit,
    /// `SIGKILL`.
    Cpu,
    /// `RLIMIT_FSIZE`: killed by `SIGXFSZ`.
    FileSize,
    /// `RLIMIT_AS` refused it memory and it then failed (a signal or a
    /// non-zero status), as a program that runs out of memory does.
    Memory,
}

/// The host's end of a channel.
enum Channel {
    /// The write end of a pipe a program reads (its standard input).
    Input(pipe::End),
    /// The read end of a pipe a program writes (its output).
    Output(pipe::End),
    /// The master of a pseudo-terminal.
    Terminal(crate::pty::End),
}

/// What a machine adds to a system: the host's channels and the programs
/// it started.
#[derive(Default)]
pub(crate) struct Machine {
    channels: BTreeMap<u32, Channel>,
    next_channel: u32,
    /// Processes the host started that have not exited yet.
    pub(crate) spawned: BTreeSet<Pid>,
    /// Exits not taken by the host yet.
    pub(crate) exits: Vec<ExitReport>,
    /// What programs start with by default.
    defaults: BootOptions,
    /// Start and end reports not taken yet, while they are on.
    pub(crate) proc_events: Option<Vec<ProcEvent>>,
    /// What each waiting thread waits on, by thread id.
    pub(crate) waits: BTreeMap<Pid, Wait>,
    /// The host's watches on the file system.
    pub(crate) watches: HostWatches,
}

impl Machine {
    fn add(&mut self, channel: Channel) -> u32 {
        self.next_channel += 1;
        self.channels.insert(self.next_channel, channel);
        self.next_channel
    }
}

impl Process {
    /// Starts a machine on the file system `fs`: init (pid 1, root) runs
    /// no program, and the host starts programs with
    /// [`spawn`](Self::spawn). `/workspace` is created for the default
    /// user if the tree lacks it, as is their home directory from
    /// `/etc/passwd`.
    pub fn boot(mut fs: Fs, options: &BootOptions) -> Process {
        fs.loads = Some(Vec::new());
        if fs.lookup(ROOT, b"/workspace", true).is_err() {
            let workspace = fs.mkdir_all(b"/workspace", 0o755).expect("directories");
            let node = fs.node_mut(workspace);
            node.uid = options.uid;
            node.gid = options.gid;
        }
        if let Some((home, _)) = passwd_entry(&fs, options.uid)
            && home.starts_with(b"/")
            && home != b"/"
            && fs.lookup(ROOT, &home, true).is_err()
            && let Ok(ino) = fs.mkdir_all(&home, 0o755)
        {
            let node = fs.node_mut(ino);
            node.uid = options.uid;
            node.gid = options.gid;
        }
        let pid = 1;
        let mut task = Task::new(0);
        task.cred = Cred::user(0, 0);
        task.cmdline = b"init\0".to_vec();
        task.comm = comm_of(b"init");
        Process {
            regs: RegFile::new(&REGS),
            pc: 0,
            tid: pid,
            sig: Signals::default(),
            state: State::Exited,
            sleep_until: None,
            suspend_mask: None,
            write_progress: 0,
            clear_tid: 0,
            futex: None,
            wake_hint: None,
            cpu: 0,
            comm: comm_of(b"init"),
            mem: GuestMemory::new(),
            brk_start: 0,
            brk: 0,
            fds: FdTable::default(),
            cwd: ROOT,
            umask: 0o022,
            cache: Translations::default(),
            pid,
            exe: b"/sbin/init".to_vec(),
            ppid: 0,
            pgid: pid,
            sid: pid,
            zombie: None,
            timers: Timers::default(),
            task,
            tty: Tty::default(),
            tty_pgrp: pid,
            tty_sid: None,
            ptys: Default::default(),
            inotify: Default::default(),
            locks: Default::default(),
            procfs: Default::default(),
            slice_start: None,
            fs,
            flocks: Default::default(),
            names: Default::default(),
            threads: BTreeMap::new(),
            procs: BTreeMap::new(),
            next_pid: 2,
            init: pid,
            system_exit: None,
            interp: Default::default(),
            blocks_executed: 0,
            instructions_executed: 0,
            syscalls_executed: 0,
            futex_seq: 0,
            last_block: Link::NONE,
            jit: None,
            yield_now: false,
            clock_shift: 0,
            machine: Some(Box::new(Machine {
                defaults: options.clone(),
                ..Default::default()
            })),
        }
    }

    /// A start of the program `argv` with the machine's defaults (its
    /// [`BootOptions`]): to change before [`spawn`](Self::spawn).
    pub fn spawn_spec(&self, argv: &[&[u8]]) -> SpawnSpec {
        let defaults = self
            .machine
            .as_ref()
            .map(|m| m.defaults.clone())
            .unwrap_or_default();
        SpawnSpec {
            argv: argv.iter().map(|a| a.to_vec()).collect(),
            envp: defaults.envp,
            cwd: defaults.cwd,
            uid: defaults.uid,
            gid: defaults.gid,
            limits: defaults.limits,
            stdio: Stdio::Pipes,
        }
    }

    /// Whether this is a machine ([`boot`](Self::boot)) rather than one
    /// program ([`load`](Self::load)).
    pub fn is_machine(&self) -> bool {
        self.machine.is_some()
    }

    /// Starts a program as a child of init, in a new session and process
    /// group, with its standard streams on new host channels.
    ///
    /// Files still in the image (the program, its `#!` interpreter, its
    /// dynamic loader, `/etc/passwd`) are asked of the host first: until
    /// they are here, this returns `Err(PENDING)`
    /// ([`is_pending`](crate::is_pending)); call it again after the host
    /// delivered them. Other errors are Linux's for `execve` (`ENOENT`,
    /// `EACCES`, `ENOEXEC`), `ENOTDIR` for the working directory,
    /// `EINVAL` for a bad limit or on a process that is not a machine, and
    /// `ENOENT` for a terminal without `/dev/ptmx` and `/dev/pts`.
    pub fn spawn(&mut self, host: &mut dyn Host, spec: &SpawnSpec) -> Result<Spawned, i64> {
        if self.machine.is_none() {
            return Err(EINVAL);
        }
        let name = spec.argv.first().ok_or(EINVAL)?;
        let cwd = if spec.cwd.is_empty() {
            ROOT
        } else {
            self.fs.lookup(ROOT, &spec.cwd, true)?
        };
        if !matches!(self.fs.node(cwd).kind, NodeKind::Dir { .. }) {
            return Err(ENOTDIR);
        }
        let mut task = Task::new(crate::events::monotonic(host) + self.clock_shift);
        task.cred = Cred::user(spec.uid, spec.gid);
        for &(resource, soft, hard) in &spec.limits {
            let resource = resource as usize;
            if resource >= RLIMITS || soft > hard {
                return Err(EINVAL);
            }
            task.limits[resource] = (soft, hard);
        }
        let mut envp = spec.envp.clone();
        let path_var = env_value(&envp, b"PATH").unwrap_or(DEFAULT_PATH).to_vec();
        // The files the start needs, from the image.
        let pid = self.next_pid;
        self.fs.reader = Some(pid);
        let read = self.read_start_files(host, cwd, name, &path_var);
        self.fs.reader = None;
        let path = read?;
        if let Some((home, user)) = passwd_entry(&self.fs, spec.uid) {
            for (var, value) in [
                (&b"HOME"[..], home),
                (b"USER", user.clone()),
                (b"LOGNAME", user),
            ] {
                if env_value(&envp, var).is_none() {
                    let mut entry = var.to_vec();
                    entry.push(b'=');
                    entry.extend_from_slice(&value);
                    envp.push(entry);
                }
            }
        }
        // The program, as its user finds it.
        self.fs.who = task.cred.who();
        let resolved = resolve_program(&self.fs, cwd, path, spec.argv.clone());
        self.fs.who = Who::root();
        let (program, path, argv, (owner_uid, owner_gid, perm)) = resolved?;
        let argv_refs: Vec<&[u8]> = argv.iter().map(Vec::as_slice).collect();
        let envp_refs: Vec<&[u8]> = envp.iter().map(Vec::as_slice).collect();
        let exe = absolute(&self.fs, cwd, &path);
        let mut random = [0u8; 16];
        host.random(&mut random);
        let image = load_image(
            &self.fs,
            cwd,
            &program,
            &exe,
            &argv_refs,
            &envp_refs,
            random,
            task.stack_size(),
        )
        .map_err(|e| match e {
            crate::elf::LoadError::Interpreter(_) => ENOENT,
            _ => ENOEXEC,
        })?;
        // Set-user-ID and set-group-ID programs run as their owner.
        let cred = &mut task.cred;
        if perm & crate::fs::S_ISUID != 0 {
            cred.euid = owner_uid;
            cred.suid = owner_uid;
            cred.fsuid = owner_uid;
        }
        if perm & crate::fs::S_ISGID != 0 && perm & 0o010 != 0 {
            cred.egid = owner_gid;
            cred.sgid = owner_gid;
            cred.fsgid = owner_gid;
        }
        if (cred.euid, cred.egid) != (spec.uid, spec.gid) {
            task.dumpable = false;
        }
        task.cmdline = cmdline(&argv_refs);
        let comm = comm_of(&path);
        task.comm = comm;

        // Its standard streams: pipes or a terminal, the host holding the
        // other ends.
        let mut fds = FdTable::default();
        fds.limit = task
            .limit(crate::task::RLIMIT_NOFILE)
            .min(crate::task::NR_OPEN) as usize;
        let channels = match spec.stdio {
            Stdio::Pipes => {
                let machine = self.machine.as_mut().expect("checked above");
                let (read, write) = pipe::new();
                let stdin = machine.add(Channel::Input(write));
                install(&mut fds, 0, Target::Pipe(Rc::new(read)), 0);
                let mut outputs = [0; 2];
                for (fd, channel) in [1, 2].into_iter().zip(&mut outputs) {
                    let (read, write) = pipe::new();
                    *channel = machine.add(Channel::Output(read));
                    install(&mut fds, fd, Target::Pipe(Rc::new(write)), O_WRONLY);
                }
                [stdin, outputs[0], outputs[1]]
            }
            Stdio::Terminal { rows, cols } => {
                let ptmx = self.fs.lookup(ROOT, b"/dev/ptmx", true)?;
                // The slave belongs to the user, as `login` leaves it.
                self.fs.who = Who::user(spec.uid, spec.gid);
                let master = crate::pty::open_master(self, ptmx);
                self.fs.who = Who::root();
                let master = master?;
                let (index, node) = {
                    let mut t = master.pty.borrow_mut();
                    t.locked = false;
                    t.winsize = [rows, cols, 0, 0];
                    t.session = Some(pid);
                    t.pgrp = pid;
                    (t.index, t.node)
                };
                let slave = crate::pty::open_slave(self, index, node)?;
                let description = Rc::new(RefCell::new(Description::new(
                    Target::Pty(Rc::new(slave)),
                    O_RDWR,
                )));
                for fd in 0..3 {
                    fds.put(fd, Rc::clone(&description), false);
                }
                let machine = self.machine.as_mut().expect("checked above");
                let channel = machine.add(Channel::Terminal(master));
                [channel; 3]
            }
        };
        self.next_pid += 1;
        let machine = self.machine.as_mut().expect("checked above");
        machine.spawned.insert(pid);
        self.procs.insert(
            pid,
            Shared {
                mem: image.mem,
                brk_start: image.end,
                brk: image.end,
                fds,
                cwd,
                umask: 0o022,
                cache: Translations::default(),
                pid,
                exe,
                ppid: self.init,
                pgid: pid,
                sid: pid,
                zombie: None,
                timers: Timers::default(),
                task,
            },
        );
        self.threads.insert(
            pid,
            Thread {
                regs: image.regs,
                pc: image.entry,
                tid: pid,
                pid,
                sig: Signals::default(),
                state: State::Running,
                sleep_until: None,
                suspend_mask: None,
                write_progress: 0,
                clear_tid: 0,
                futex: None,
                wake_hint: None,
                cpu: 0,
                comm,
            },
        );
        self.procfs.dirty = true;
        let event = ProcEvent::Exec {
            pid,
            ppid: self.init,
            argv: argv.clone(),
            cwd: self.fs.path_of(cwd),
            uid: self.procs[&pid].task.cred.euid,
            tty: matches!(spec.stdio, Stdio::Terminal { .. }),
        };
        self.proc_event(event);
        Ok(Spawned {
            pid,
            stdin: channels[0],
            stdout: channels[1],
            stderr: channels[2],
        })
    }

    /// Starts a program by forking process `from`, which waits in a
    /// system call (a read): a *zygote* that started and loaded what it
    /// needs once, so its children answer at once instead of starting
    /// from nothing.
    ///
    /// The child is `from`'s copy (memory, descriptors, its waiting
    /// call), but a child of init in a new session and process group,
    /// as [`spawn`](Self::spawn) makes them: its standard streams go to
    /// new host channels, its descriptor `spec.request_fd` reads
    /// `spec.request` then end of file (so its waiting read returns the
    /// request), and it gets `spec.limits`. `from` goes on waiting.
    ///
    /// `ESRCH` if `from` does not exist, `EINVAL` if it is not waiting in
    /// a system call, has more than one thread, or the request does not
    /// fit a pipe (64 KiB), `EPERM` unless it runs as `spec.uid` and
    /// `spec.gid`.
    pub fn spawn_fork(
        &mut self,
        host: &mut dyn Host,
        from: Pid,
        spec: &ForkSpec,
    ) -> Result<Spawned, i64> {
        if self.machine.is_none() {
            return Err(EINVAL);
        }
        if from == self.init || self.zombie_of(from).is_some() {
            return Err(ESRCH);
        }
        let threads = std::iter::once((self.tid, self.pid))
            .chain(self.threads.values().map(|t| (t.tid, t.pid)))
            .filter(|&(_, pid)| pid == from)
            .map(|(tid, _)| tid)
            .collect::<Vec<_>>();
        let [tid] = threads[..] else {
            return Err(if threads.is_empty() { ESRCH } else { EINVAL });
        };
        if spec.request.len() > pipe::CAPACITY || spec.request_fd < 3 {
            return Err(EINVAL);
        }
        for &(resource, soft, hard) in &spec.limits {
            if resource as usize >= RLIMITS || soft > hard {
                return Err(EINVAL);
            }
        }
        let running = self.tid;
        self.switch_to(tid);
        let result = self.fork_waiting(host, spec);
        self.switch_to(running);
        result
    }

    /// [`spawn_fork`](Self::spawn_fork) once the zygote is the running
    /// thread.
    fn fork_waiting(&mut self, host: &mut dyn Host, spec: &ForkSpec) -> Result<Spawned, i64> {
        if self.state != State::Blocked(crate::syscall::BlockReason::Retry) || self.task.stopped {
            return Err(EINVAL);
        }
        let cred = &self.task.cred;
        if (cred.ruid, cred.euid, cred.rgid, cred.egid) != (spec.uid, spec.uid, spec.gid, spec.gid)
        {
            return Err(EPERM);
        }
        let pid = self.next_pid;
        self.next_pid += 1;
        let mut task = self
            .task
            .fork(crate::events::monotonic(host) + self.clock_shift);
        for &(resource, soft, hard) in &spec.limits {
            task.limits[resource as usize] = (soft, hard);
        }
        task.cmdline = cmdline(&spec.argv.iter().map(Vec::as_slice).collect::<Vec<_>>());
        let mut fds = self.fds.clone();
        fds.limit = task
            .limit(crate::task::RLIMIT_NOFILE)
            .min(crate::task::NR_OPEN) as usize;
        let machine = self.machine.as_mut().expect("checked by spawn_fork");
        let (read, write) = pipe::new();
        let stdin = machine.add(Channel::Input(write));
        install(&mut fds, 0, Target::Pipe(Rc::new(read)), 0);
        let mut outputs = [0; 2];
        for (fd, channel) in [1, 2].into_iter().zip(&mut outputs) {
            let (read, write) = pipe::new();
            *channel = machine.add(Channel::Output(read));
            install(&mut fds, fd, Target::Pipe(Rc::new(write)), O_WRONLY);
        }
        // The request, whole, then end of file: the write end goes away.
        let (read, write) = pipe::new();
        write.buffer.borrow_mut().data.extend(&spec.request);
        drop(write);
        if !fds.put(
            spec.request_fd,
            Rc::new(RefCell::new(Description::new(
                Target::Pipe(Rc::new(read)),
                0,
            ))),
            false,
        ) {
            return Err(EINVAL);
        }
        machine.spawned.insert(pid);
        let comm = self.comm;
        self.procs.insert(
            pid,
            Shared {
                mem: self.mem.clone(),
                brk_start: self.brk_start,
                brk: self.brk,
                fds,
                cwd: self.cwd,
                umask: self.umask,
                cache: self.cache.for_child(),
                pid,
                exe: self.exe.clone(),
                ppid: self.init,
                pgid: pid,
                sid: pid,
                zombie: None,
                timers: Timers::default(),
                task,
            },
        );
        self.threads.insert(
            pid,
            Thread {
                regs: self.regs.clone(),
                pc: self.pc,
                tid: pid,
                pid,
                sig: self.sig.inherit(),
                state: State::Blocked(crate::syscall::BlockReason::Retry),
                sleep_until: None,
                suspend_mask: None,
                write_progress: 0,
                clear_tid: 0,
                futex: None,
                wake_hint: None,
                cpu: 0,
                comm,
            },
        );
        self.procfs.dirty = true;
        let event = ProcEvent::Exec {
            pid,
            ppid: self.init,
            argv: spec.argv.clone(),
            cwd: self.fs.path_of(self.cwd),
            uid: spec.uid,
            tty: false,
        };
        self.proc_event(event);
        Ok(Spawned {
            pid,
            stdin,
            stdout: outputs[0],
            stderr: outputs[1],
        })
    }

    /// Reads from the image what starting `name` needs: `/etc/passwd` and
    /// the program (with its interpreters). The program's path, or
    /// `PENDING` while pieces are on their way.
    fn read_start_files(
        &mut self,
        host: &mut dyn Host,
        cwd: Ino,
        name: &[u8],
        path_var: &[u8],
    ) -> Result<Vec<u8>, i64> {
        if let Ok(ino) = self.fs.lookup(ROOT, b"/etc/passwd", true) {
            self.fs.read_in(ino, host)?;
        }
        let path = self.find_program(cwd, name, path_var);
        if !self.fs.prepare_program(cwd, &path, host) {
            return Err(crate::image::PENDING);
        }
        Ok(path)
    }

    /// Where `execvp` would find `name`: itself if it has a `/`, else the
    /// first directory of `path` holding an entry of that name (the start
    /// reports `ENOENT` if none does).
    fn find_program(&self, cwd: Ino, name: &[u8], path: &[u8]) -> Vec<u8> {
        if name.contains(&b'/') {
            return name.to_vec();
        }
        for dir in path.split(|&c| c == b':') {
            let dir = if dir.is_empty() { &b"."[..] } else { dir };
            let mut candidate = dir.to_vec();
            candidate.push(b'/');
            candidate.extend_from_slice(name);
            if let Ok(ino) = self.fs.lookup(cwd, &candidate, true)
                && !matches!(self.fs.node(ino).kind, NodeKind::Dir { .. })
            {
                return candidate;
            }
        }
        Vec::new()
    }

    /// Sends signal `sig` to process `pid`, as `kill` does for root.
    /// `ESRCH` if there is no such process: init counts as none (it runs
    /// nothing), and neither does a process that has exited (init reaps
    /// them). `EINVAL` for a bad signal number.
    pub fn kill(&mut self, pid: Pid, sig: u8) -> Result<(), i64> {
        if sig > 64 {
            return Err(EINVAL);
        }
        if !self.is_alive(pid) {
            return Err(ESRCH);
        }
        // Killed by the host, not by its CPU limit (even after `SIGXCPU`).
        if sig == signal::SIGKILL
            && let Some(task) = self.task_of_mut(pid)
        {
            task.limit_hit = None;
        }
        if !self.signal_pid(pid, SigInfo::kernel(sig)) {
            return Err(ESRCH);
        }
        Ok(())
    }

    /// The exits of programs the host started, since the last call.
    pub fn take_exits(&mut self) -> Vec<ExitReport> {
        match &mut self.machine {
            Some(m) => std::mem::take(&mut m.exits),
            None => Vec::new(),
        }
    }

    /// Whether process `pid` exists and has not exited.
    pub fn is_alive(&self, pid: Pid) -> bool {
        pid != self.init
            && self.processes().any(|(p, ..)| p == pid)
            && self.zombie_of(pid).is_none()
    }

    /// Records the exit of the running process if the host started it.
    pub(super) fn machine_exit(&mut self, exit: Exit) {
        let pid = self.pid;
        let task = &self.task;
        let signal = match exit {
            Exit::Signal { signal, .. } => signal.number(),
            Exit::Code(_) => 0,
        };
        let limit = match (task.limit_hit, signal) {
            (Some(Limit::Cpu), 9 | 24) => Some(Limit::Cpu),
            (Some(Limit::FileSize), 25) => Some(Limit::FileSize),
            _ if task.as_refused && exit != Exit::Code(0) => Some(Limit::Memory),
            _ => None,
        };
        let cpu_ns = (task.cpu + task.children_cpu).max(0) as u64;
        let report = ExitReport {
            pid,
            exit,
            cpu_ns,
            max_rss_kib: task.maxrss.max(task.children_maxrss),
            limit,
        };
        if let Some(m) = &mut self.machine
            && m.spawned.remove(&pid)
        {
            m.exits.push(report);
        }
        self.proc_event(ProcEvent::Exit { pid, exit, cpu_ns });
    }

    /// Reaps init's exited children: init runs no code, so nobody `wait`s
    /// for them.
    pub(super) fn reap_init_children(&mut self) {
        let init = self.init;
        let before = self.procs.len();
        self.procs
            .retain(|_, s| !(s.ppid == init && s.zombie.is_some()));
        if self.procs.len() != before {
            self.procfs.dirty = true;
        }
        // Waits of threads that are gone.
        let (current, threads) = (self.tid, &self.threads);
        if let Some(m) = &mut self.machine {
            m.waits
                .retain(|tid, _| *tid == current || threads.contains_key(tid));
        }
        self.trim_image_loads();
    }

    // ---- Host channels -------------------------------------------------

    /// Writes `data` to an input channel. Returns how much fit (a pipe
    /// holds 64 KiB); `EPIPE` once every reader has closed it, `EBADF`
    /// for a channel that is not an open input.
    ///
    /// On a terminal, `data` is typed: the line discipline echoes it and
    /// edits lines, and Ctrl-C, Ctrl-\\ and Ctrl-Z signal the foreground
    /// group. All of it is taken.
    pub fn channel_write(&mut self, channel: u32, data: &[u8]) -> Result<usize, i64> {
        let end = match self.channel(channel) {
            Some(Channel::Input(end)) => end,
            Some(Channel::Terminal(end)) => {
                let (signal, pgrp) = {
                    let mut t = end.pty.borrow_mut();
                    (t.type_keys(data), t.pgrp)
                };
                if let Some(sig) = signal
                    && pgrp != 0
                {
                    self.signal_group(pgrp, SigInfo::kernel(sig.number() as u8));
                }
                return Ok(data.len());
            }
            _ => return Err(EBADF),
        };
        let mut b = end.buffer.borrow_mut();
        if b.readers == 0 {
            return Err(EPIPE);
        }
        let n = data.len().min(pipe::CAPACITY.saturating_sub(b.data.len()));
        b.data.extend(&data[..n]);
        if n > 0 {
            b.generation += 1;
        }
        Ok(n)
    }

    /// Reads what an output channel holds, up to `max` bytes. `Ok(None)`
    /// is the end of file: every writer has closed it and it is empty.
    /// `EBADF` for a channel that is not an open output.
    ///
    /// On a terminal, it is what the terminal shows (output and echo); the
    /// end of file comes once every program has closed it.
    pub fn channel_read(&mut self, channel: u32, max: usize) -> Result<Option<Vec<u8>>, i64> {
        let end = match self.channel(channel) {
            Some(Channel::Output(end)) => end,
            Some(Channel::Terminal(end)) => {
                let mut t = end.pty.borrow_mut();
                if t.to_master.is_empty() {
                    let closed = t.slave_opened && t.slaves == 0;
                    return Ok(if closed { None } else { Some(Vec::new()) });
                }
                let n = max.min(t.to_master.len());
                t.generation += 1;
                return Ok(Some(t.to_master.drain(..n).collect()));
            }
            _ => return Err(EBADF),
        };
        let mut b = end.buffer.borrow_mut();
        if b.data.is_empty() {
            return Ok(if b.writers == 0 {
                None
            } else {
                Some(Vec::new())
            });
        }
        let n = b.data.len().min(max);
        let out: Vec<u8> = b.data.drain(..n).collect();
        b.generation += 1;
        b.consumed += n as u64;
        Ok(Some(out))
    }

    /// Closes the host's end of a channel: the program reads the end of
    /// file on an input; writers of an output get `EPIPE` and `SIGPIPE`; a
    /// terminal hangs up (`SIGHUP` and `SIGCONT` to its foreground group).
    pub fn channel_close(&mut self, channel: u32) -> Result<(), i64> {
        let closed = self
            .machine
            .as_mut()
            .and_then(|m| m.channels.remove(&channel))
            .ok_or(EBADF)?;
        let terminal = matches!(closed, Channel::Terminal(_));
        drop(closed);
        if terminal {
            crate::pty::sweep(self);
        }
        Ok(())
    }

    /// Sets a terminal's size, as a terminal emulator does when its window
    /// changes: `SIGWINCH` goes to the foreground group if it changed.
    /// `ENOTTY` for a channel that is not a terminal.
    pub fn channel_resize(&mut self, channel: u32, rows: u16, cols: u16) -> Result<(), i64> {
        let (changed, pgrp) = match self.channel(channel) {
            Some(Channel::Terminal(end)) => {
                let mut t = end.pty.borrow_mut();
                let size = [rows, cols, t.winsize[2], t.winsize[3]];
                let changed = std::mem::replace(&mut t.winsize, size) != size;
                if changed {
                    t.generation += 1;
                }
                (changed, t.pgrp)
            }
            Some(_) => return Err(ENOTTY),
            None => return Err(EBADF),
        };
        if changed && pgrp != 0 {
            self.signal_group(pgrp, SigInfo::kernel(signal::SIGWINCH));
        }
        Ok(())
    }

    /// The output and terminal channels with bytes to read or at their end
    /// of file: what to [`channel_read`](Self::channel_read) after a step.
    pub fn channels_ready(&self) -> Vec<u32> {
        let Some(m) = &self.machine else {
            return Vec::new();
        };
        m.channels
            .iter()
            .filter_map(|(&id, c)| match c {
                Channel::Output(end) => {
                    let b = end.buffer.borrow();
                    (!b.data.is_empty() || b.writers == 0).then_some(id)
                }
                Channel::Terminal(end) => {
                    let t = end.pty.borrow();
                    let closed = t.slave_opened && t.slaves == 0;
                    (!t.to_master.is_empty() || closed).then_some(id)
                }
                Channel::Input(_) => None,
            })
            .collect()
    }

    fn channel(&self, channel: u32) -> Option<&Channel> {
        self.machine.as_ref()?.channels.get(&channel)
    }
}

/// Puts a new open file description on `fd`.
fn install(fds: &mut FdTable, fd: i32, target: Target, flags: u32) {
    let description = Rc::new(RefCell::new(Description::new(target, flags)));
    fds.put(fd, description, false);
}

/// The value of `name` in an environment.
fn env_value<'a>(envp: &'a [Vec<u8>], name: &[u8]) -> Option<&'a [u8]> {
    envp.iter().find_map(|e| {
        e.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(b"="))
    })
}

/// The home directory and name of user `uid` in `/etc/passwd`.
fn passwd_entry(fs: &Fs, uid: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let passwd = fs.read_file(b"/etc/passwd").ok()?;
    passwd.split(|&c| c == b'\n').find_map(|line| {
        let fields: Vec<&[u8]> = line.split(|&c| c == b':').collect();
        let id: u32 = std::str::from_utf8(fields.get(2)?).ok()?.parse().ok()?;
        (fields.len() >= 6 && id == uid).then(|| (fields[5].to_vec(), fields[0].to_vec()))
    })
}

// ---- Snapshots ---------------------------------------------------------

/// What a snapshot keeps of a machine, to make it again on restore.
pub(crate) struct SavedMachine {
    machine: Machine,
    watches: super::hostfs::SavedWatches,
}

impl Process {
    /// Why a machine cannot be saved now, if it cannot: the host's
    /// channels would have no other end after a restore.
    pub(super) fn machine_unsaveable(&self) -> Option<&'static str> {
        let m = self.machine.as_ref()?;
        (!m.channels.is_empty()).then_some("an open host channel")
    }

    /// Saves the machine part of the system (none for one program).
    pub(super) fn save_machine(&self, w: &mut Writer) {
        let Some(m) = &self.machine else {
            w.bool(false);
            return;
        };
        w.bool(true);
        let d = &m.defaults;
        w.u32(d.uid);
        w.u32(d.gid);
        w.bytes(&d.cwd);
        w.usize(d.envp.len());
        for e in &d.envp {
            w.bytes(e);
        }
        save_limits(w, &d.limits);
        w.u32(m.next_channel);
        w.usize(m.spawned.len());
        for &pid in &m.spawned {
            w.u32(pid);
        }
        w.usize(m.exits.len());
        for e in &m.exits {
            w.u32(e.pid);
            save_exit(w, Some(e.exit));
            w.u64(e.cpu_ns);
            w.u64(e.max_rss_kib);
            w.u8(match e.limit {
                None => 0,
                Some(Limit::Cpu) => 1,
                Some(Limit::FileSize) => 2,
                Some(Limit::Memory) => 3,
            });
        }
        w.bool(m.proc_events.is_some());
        let events = m.proc_events.as_deref().unwrap_or_default();
        w.usize(events.len());
        for event in events {
            match event {
                ProcEvent::Exec {
                    pid,
                    ppid,
                    argv,
                    cwd,
                    uid,
                    tty,
                } => {
                    w.u8(0);
                    w.u32(*pid);
                    w.u32(*ppid);
                    w.usize(argv.len());
                    for a in argv {
                        w.bytes(a);
                    }
                    w.bytes(cwd);
                    w.u32(*uid);
                    w.bool(*tty);
                }
                ProcEvent::Exit { pid, exit, cpu_ns } => {
                    w.u8(1);
                    w.u32(*pid);
                    save_exit(w, Some(*exit));
                    w.u64(*cpu_ns);
                }
            }
        }
        m.watches.save(w);
    }

    /// Reads what [`save_machine`](Self::save_machine) wrote.
    pub(super) fn load_machine(r: &mut Reader) -> SnapResult<Option<SavedMachine>> {
        if !r.bool()? {
            return Ok(None);
        }
        let bad = || SnapshotError::Format("bad machine".into());
        let uid = r.u32()?;
        let gid = r.u32()?;
        let cwd = r.bytes()?;
        let mut envp = Vec::new();
        for _ in 0..r.len()? {
            envp.push(r.bytes()?);
        }
        let limits = load_limits(r)?;
        let next_channel = r.u32()?;
        let mut spawned = BTreeSet::new();
        for _ in 0..r.len()? {
            spawned.insert(r.u32()?);
        }
        let mut exits = Vec::new();
        for _ in 0..r.len()? {
            let pid = r.u32()?;
            let exit = load_exit(r)?.ok_or_else(bad)?;
            let cpu_ns = r.u64()?;
            let max_rss_kib = r.u64()?;
            let limit = match r.u8()? {
                0 => None,
                1 => Some(Limit::Cpu),
                2 => Some(Limit::FileSize),
                3 => Some(Limit::Memory),
                _ => return Err(bad()),
            };
            exits.push(ExitReport {
                pid,
                exit,
                cpu_ns,
                max_rss_kib,
                limit,
            });
        }
        let events_on = r.bool()?;
        let mut events = Vec::new();
        for _ in 0..r.len()? {
            events.push(match r.u8()? {
                0 => {
                    let pid = r.u32()?;
                    let ppid = r.u32()?;
                    let mut argv = Vec::new();
                    for _ in 0..r.len()? {
                        argv.push(r.bytes()?);
                    }
                    ProcEvent::Exec {
                        pid,
                        ppid,
                        argv,
                        cwd: r.bytes()?,
                        uid: r.u32()?,
                        tty: r.bool()?,
                    }
                }
                1 => ProcEvent::Exit {
                    pid: r.u32()?,
                    exit: load_exit(r)?.ok_or_else(bad)?,
                    cpu_ns: r.u64()?,
                },
                _ => return Err(bad()),
            });
        }
        let watches = super::hostfs::HostWatches::load(r)?;
        Ok(Some(SavedMachine {
            machine: Machine {
                channels: BTreeMap::new(),
                next_channel,
                spawned,
                exits,
                defaults: BootOptions {
                    uid,
                    gid,
                    cwd,
                    envp,
                    limits,
                },
                proc_events: events_on.then_some(events),
                waits: BTreeMap::new(),
                watches: Default::default(),
            },
            watches,
        }))
    }

    /// Makes a restored system the machine it was.
    pub(super) fn restore_machine(&mut self, saved: SavedMachine) -> SnapResult<()> {
        super::hostfs::check_saved(&saved.watches, &self.fs)?;
        self.fs.loads = Some(Vec::new());
        self.machine = Some(Box::new(saved.machine));
        self.restore_watches(saved.watches);
        Ok(())
    }
}

fn save_limits(w: &mut Writer, limits: &[(u32, u64, u64)]) {
    w.usize(limits.len());
    for &(resource, soft, hard) in limits {
        w.u32(resource);
        w.u64(soft);
        w.u64(hard);
    }
}

fn load_limits(r: &mut Reader) -> SnapResult<Vec<(u32, u64, u64)>> {
    let mut limits = Vec::new();
    for _ in 0..r.len()? {
        limits.push((r.u32()?, r.u64()?, r.u64()?));
    }
    Ok(limits)
}
