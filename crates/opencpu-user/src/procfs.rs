//! `/proc`: a directory for each process (and `self` for the caller) with
//! `stat`, `status`, `cmdline`, `comm`, `maps`, `statm` and `mounts`, and
//! the system's `mounts`, `uptime`, `loadavg`, `stat`, `cpuinfo`,
//! `meminfo` and `version`.
//!
//! The tree holds empty placeholder files; opening one gives a fresh file
//! with what it shows at that moment, for the process it describes (see
//! [`contents`]). The process directories follow the process table: they
//! are made and removed as processes start and are reaped, without
//! counting as changes to the file system. The links `/proc/self/exe` and
//! `/proc/self/fd/N` are answered by `readlink` (see `files`).

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use crate::fs::{Fs, Ino, NodeKind, ROOT};
use crate::process::{Pid, Process};

/// What a placeholder shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Which {
    Stat,
    Status,
    Cmdline,
    Comm,
    Maps,
    Statm,
    Mounts,
    Uptime,
    Loadavg,
    SysStat,
}

const PER_PROCESS: [(&[u8], Which); 7] = [
    (b"stat", Which::Stat),
    (b"status", Which::Status),
    (b"cmdline", Which::Cmdline),
    (b"comm", Which::Comm),
    (b"maps", Which::Maps),
    (b"statm", Which::Statm),
    (b"mounts", Which::Mounts),
];

/// The placeholders of `/proc`, and the process directories.
pub(crate) struct ProcFs {
    /// The process table changed: the directories need updating.
    pub dirty: bool,
    built: bool,
    /// Placeholder → (the process it describes, `None` for the opener;
    /// what it shows).
    files: HashMap<Ino, (Option<Pid>, Which)>,
    dirs: BTreeMap<Pid, Ino>,
}

impl Default for ProcFs {
    fn default() -> ProcFs {
        ProcFs {
            dirty: true,
            built: false,
            files: HashMap::new(),
            dirs: BTreeMap::new(),
        }
    }
}

/// The static files of a new tree's `/proc`.
pub(crate) fn populate(fs: &mut Fs, proc: Ino) {
    for (name, text) in [
        (&b"cpuinfo"[..], &b"processor\t: 0\nhart\t\t: 0\nisa\t\t: rv64imafdc_zicsr_zifencei\nmmu\t\t: sv39\nuarch\t\t: opencpu\n\n"[..]),
        (b"meminfo", b"MemTotal:        2097152 kB\nMemFree:         1048576 kB\nMemAvailable:    1048576 kB\nBuffers:               0 kB\nCached:                0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\n"),
        (b"version", b"Linux version 6.6.0 (opencpu) #1 OpenCPU\n"),
    ] {
        fs.create(proc, name, NodeKind::File(Rc::new(text.to_vec())), 0o444)
            .expect("fresh tree");
    }
}

const STATIC: [&[u8]; 3] = [b"cpuinfo", b"meminfo", b"version"];

/// Brings the process directories up to date with the process table.
pub(crate) fn sync(p: &mut Process) {
    if !p.procfs.dirty {
        return;
    }
    p.procfs.dirty = false;
    let Ok(proc) = p.fs.lookup(ROOT, b"/proc", true) else {
        return;
    };
    let generation = p.fs.generation;
    let who = std::mem::take(&mut p.fs.who);
    if !p.procfs.built {
        p.procfs.built = true;
        adopt(p, proc);
    }
    if !p
        .procfs
        .files
        .values()
        .any(|&(pid, w)| pid.is_none() && w == Which::Uptime)
    {
        // A fresh tree: the files of the system and of `self`.
        let me = p.fs.mkdir(proc, b"self", 0o555).expect("/proc is ours");
        for (name, which) in PER_PROCESS {
            let ino = placeholder(&mut p.fs, me, name);
            p.procfs.files.insert(ino, (None, which));
        }
        for (name, which) in [
            (&b"mounts"[..], Which::Mounts),
            (b"uptime", Which::Uptime),
            (b"loadavg", Which::Loadavg),
            (b"stat", Which::SysStat),
        ] {
            let ino = placeholder(&mut p.fs, proc, name);
            p.procfs.files.insert(ino, (None, which));
        }
    }
    let pids: Vec<(Pid, u32, u32)> = p
        .processes()
        .map(|(pid, ..)| {
            let c = &p.task_of(pid).expect("listed").cred;
            (pid, c.euid, c.egid)
        })
        .collect();
    let gone: Vec<Pid> = p
        .procfs
        .dirs
        .keys()
        .copied()
        .filter(|d| !pids.iter().any(|&(pid, ..)| pid == *d))
        .collect();
    for pid in gone {
        let ino = p.procfs.dirs.remove(&pid).expect("listed");
        p.procfs.files.retain(|_, (owner, _)| *owner != Some(pid));
        remove(&mut p.fs, proc, pid.to_string().as_bytes(), ino);
    }
    for (pid, uid, gid) in pids {
        if p.procfs.dirs.contains_key(&pid) {
            continue;
        }
        let Ok(dir) = p.fs.mkdir(proc, pid.to_string().as_bytes(), 0o555) else {
            continue;
        };
        for (name, which) in PER_PROCESS {
            let ino = placeholder(&mut p.fs, dir, name);
            p.procfs.files.insert(ino, (Some(pid), which));
            let node = p.fs.node_mut(ino);
            (node.uid, node.gid) = (uid, gid);
        }
        let node = p.fs.node_mut(dir);
        (node.uid, node.gid) = (uid, gid);
        p.procfs.dirs.insert(pid, dir);
    }
    p.fs.who = who;
    p.fs.generation = generation;
}

fn placeholder(fs: &mut Fs, dir: Ino, name: &[u8]) -> Ino {
    fs.create(dir, name, NodeKind::File(Rc::default()), 0o444)
        .expect("a new name in /proc")
}

/// Takes over what a restored tree has in `/proc` (a snapshot keeps the
/// tree, not this table), so that the placeholders are not made again;
/// anything it does not know goes.
fn adopt(p: &mut Process, proc: Ino) {
    let which_of = |name: &[u8]| {
        PER_PROCESS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|&(_, w)| w)
    };
    for (name, ino) in p.fs.list(proc).unwrap_or_default() {
        if STATIC.contains(&name.as_slice()) {
            continue;
        }
        let system = match name.as_slice() {
            b"mounts" => Some(Which::Mounts),
            b"uptime" => Some(Which::Uptime),
            b"loadavg" => Some(Which::Loadavg),
            b"stat" => Some(Which::SysStat),
            _ => None,
        };
        if let Some(which) = system {
            p.procfs.files.insert(ino, (None, which));
            continue;
        }
        let owner = if name == b"self" {
            Some(None)
        } else {
            std::str::from_utf8(&name)
                .ok()
                .and_then(|n| n.parse::<Pid>().ok())
                .map(Some)
        };
        match owner {
            Some(owner) if p.fs.node(ino).is_dir() => {
                for (file, file_ino) in p.fs.list(ino).unwrap_or_default() {
                    if let Some(which) = which_of(&file) {
                        p.procfs.files.insert(file_ino, (owner, which));
                    }
                }
                if let Some(pid) = owner {
                    p.procfs.dirs.insert(pid, ino);
                }
            }
            _ => remove(&mut p.fs, proc, &name, ino),
        }
    }
    // Incomplete leftovers are made again.
    let complete = p.procfs.files.len() == 4 + PER_PROCESS.len() * (p.procfs.dirs.len() + 1);
    if !complete {
        p.procfs.files.clear();
        p.procfs.dirs.clear();
        clear(&mut p.fs);
    }
}

/// Takes out of `/proc` everything but its static files.
pub(crate) fn clear(fs: &mut Fs) {
    let Ok(proc) = fs.lookup(ROOT, b"/proc", true) else {
        return;
    };
    for (name, ino) in fs.list(proc).unwrap_or_default() {
        if !STATIC.contains(&name.as_slice()) {
            remove(fs, proc, &name, ino);
        }
    }
}

/// Removes `dir/name` and, for a directory, what is in it.
fn remove(fs: &mut Fs, dir: Ino, name: &[u8], ino: Ino) {
    if fs.node(ino).is_dir() {
        for (child, child_ino) in fs.list(ino).unwrap_or_default() {
            remove(fs, ino, &child, child_ino);
        }
        let _ = fs.unlink(dir, name, true);
    } else if fs.unlink(dir, name, false).is_ok() {
        // Placeholders are never held open: opening one gives a copy.
        fs.forget(ino);
    }
}

/// What opening `ino` shows, if it is one of `/proc`'s placeholders:
/// `Err(ENOENT)` if the process it describes has been reaped since.
pub(crate) fn contents(
    p: &mut Process,
    host: &mut dyn crate::Host,
    ino: Ino,
) -> Option<Result<Vec<u8>, i64>> {
    let &(pid, which) = p.procfs.files.get(&ino)?;
    let pid = pid.unwrap_or(p.pid);
    let now = crate::events::monotonic(host);
    Some(match which {
        Which::Mounts => Ok(b"rootfs / tmpfs rw 0 0\nproc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\ndevpts /dev/pts devpts rw,nosuid,noexec,relatime,mode=620,ptmxmode=666 0 0\n".to_vec()),
        Which::Uptime => {
            let secs = now as f64 / 1e9;
            Ok(format!("{secs:.2} {secs:.2}\n").into_bytes())
        }
        Which::Loadavg => {
            let (running, total) = p.thread_counts();
            Ok(format!(
                "0.00 0.00 0.00 {}/{} {}\n",
                running.max(1),
                total,
                p.next_pid - 1
            )
            .into_bytes())
        }
        Which::SysStat => {
            let ticks = |ns: i128| ns / 10_000_000;
            let cpu = p.processes().map(|(pid, ..)| p.task_of(pid).map_or(0, |t| t.cpu)).sum::<i128>();
            let user = ticks(cpu);
            let idle = (ticks(now) - user).max(0);
            let (running, _) = p.thread_counts();
            let boot = host.clock(0).map_or(0, |(sec, _)| sec) - (now / 1_000_000_000) as i64;
            Ok(format!(
                "cpu  {user} 0 0 {idle} 0 0 0 0 0 0\ncpu0 {user} 0 0 {idle} 0 0 0 0 0 0\nintr 0\nctxt 0\nbtime {boot}\nprocesses {}\nprocs_running {}\nprocs_blocked 0\n",
                p.next_pid - 100,
                running.max(1)
            )
            .into_bytes())
        }
        _ => match p.view(pid, host) {
            Some(v) => Ok(process_file(&v, which, now)),
            None => Err(crate::errno::ENOENT),
        },
    })
}

/// What `/proc` shows about one process.
pub(crate) struct View {
    pub pid: Pid,
    pub comm: Vec<u8>,
    /// `R`, `S`, `T` or `Z`.
    pub state: char,
    pub ppid: Pid,
    pub pgid: Pid,
    pub sid: Pid,
    pub tty_nr: u32,
    pub tpgid: i64,
    pub threads: usize,
    pub task: crate::task::Task,
    /// Its threads' CPU time, the caller's current slice included.
    pub cpu: i128,
    pub umask: u32,
    pub vsize: u64,
    pub rss_pages: u64,
    pub maps: Vec<u8>,
    /// Pending, blocked, ignored and caught signals of its first thread.
    pub signals: [u64; 4],
    pub fd_slots: usize,
}

fn process_file(v: &View, which: Which, now: i128) -> Vec<u8> {
    let comm = String::from_utf8_lossy(&v.comm);
    let ticks = |ns: i128| ns.max(0) / 10_000_000;
    let c = &v.task.cred;
    match which {
        Which::Stat => {
            let mut f = vec![
                v.pid.to_string(),
                format!("({comm})"),
                v.state.to_string(),
                v.ppid.to_string(),
                v.pgid.to_string(),
                v.sid.to_string(),
                v.tty_nr.to_string(),
                v.tpgid.to_string(),
                "4194304".into(), // flags: PF_RANDOMIZE
            ];
            f.extend(["0", "0", "0", "0"].map(String::from)); // faults
            f.push(ticks(v.cpu).to_string());
            f.push("0".into());
            f.push(ticks(v.task.children_cpu).to_string());
            f.push("0".into());
            f.push((20 + v.task.nice).to_string());
            f.push(v.task.nice.to_string());
            f.push(v.threads.to_string());
            f.push("0".into());
            f.push(ticks(v.task.start).to_string());
            f.push(v.vsize.to_string());
            f.push(v.rss_pages.to_string());
            f.push(u64::MAX.to_string()); // rsslim
            f.extend(std::iter::repeat_n("0".to_string(), 6)); // code, stack, esp, eip
            for s in v.signals {
                f.push((s & 0x7fff_ffff).to_string());
            }
            f.extend(["0", "0", "0", "17", "0", "0"].map(String::from));
            f.push(v.task.policy.to_string());
            f.extend(std::iter::repeat_n("0".to_string(), 10));
            let exit = v.task.report.map_or(0, |_| 0);
            f.push(exit.to_string());
            let mut out = f.join(" ").into_bytes();
            out.push(b'\n');
            out
        }
        Which::Status => {
            let state = match v.state {
                'R' => "R (running)",
                'S' => "S (sleeping)",
                'T' => "T (stopped)",
                _ => "Z (zombie)",
            };
            let groups: Vec<String> = c.groups.iter().map(u32::to_string).collect();
            let kib = |pages: u64| pages * 4;
            format!(
                "Name:\t{comm}\nUmask:\t{:04o}\nState:\t{state}\nTgid:\t{pid}\nNgid:\t0\nPid:\t{pid}\nPPid:\t{}\nTracerPid:\t0\nUid:\t{}\t{}\t{}\t{}\nGid:\t{}\t{}\t{}\t{}\nFDSize:\t{}\nGroups:\t{}\nVmPeak:\t{:8} kB\nVmSize:\t{:8} kB\nVmHWM:\t{:8} kB\nVmRSS:\t{:8} kB\nThreads:\t{}\nSigQ:\t0/{}\nSigPnd:\t{:016x}\nShdPnd:\t0000000000000000\nSigBlk:\t{:016x}\nSigIgn:\t{:016x}\nSigCgt:\t{:016x}\nCapInh:\t0000000000000000\nCapPrm:\t{cap}\nCapEff:\t{cap}\nCapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\nNoNewPrivs:\t{}\nCpus_allowed:\t1\nCpus_allowed_list:\t0\nvoluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n",
                v.umask,
                v.ppid,
                c.ruid,
                c.euid,
                c.suid,
                c.fsuid,
                c.rgid,
                c.egid,
                c.sgid,
                c.fsgid,
                v.fd_slots.next_multiple_of(64).max(64),
                groups.join(" "),
                v.vsize / 1024,
                v.vsize / 1024,
                v.task.maxrss.max(kib(v.rss_pages)),
                kib(v.rss_pages),
                v.threads,
                v.task.limits[11].0,
                v.signals[0],
                v.signals[1],
                v.signals[2],
                v.signals[3],
                u8::from(v.task.no_new_privs),
                pid = v.pid,
                cap = if c.euid == 0 { "000001ffffffffff" } else { "0000000000000000" },
            )
            .into_bytes()
        }
        Which::Cmdline => v.task.cmdline.clone(),
        Which::Comm => {
            let mut out = v.comm.clone();
            out.push(b'\n');
            out
        }
        Which::Maps => v.maps.clone(),
        Which::Statm => format!(
            "{} {} 0 0 0 {} 0\n",
            v.vsize / 4096,
            v.rss_pages,
            v.rss_pages
        )
        .into_bytes(),
        Which::Mounts | Which::Uptime | Which::Loadavg | Which::SysStat => {
            let _ = now;
            Vec::new()
        }
    }
}
