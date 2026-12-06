//! Pseudo-terminals: `/dev/ptmx` and `/dev/pts/N`.
//!
//! Opening `/dev/ptmx` makes a pair: the master, which a terminal emulator
//! or `script` holds, and the slave `/dev/pts/N`, which programs use as
//! their terminal. Bytes written to the master go through the slave's line
//! discipline ([`Tty`]: editing, echo, Ctrl-C, Ctrl-Z) as typed keys;
//! bytes written to the slave go through its output processing to the
//! master. As on Linux:
//!
//! - the slave cannot be opened until `unlockpt` (`TIOCSPTLCK`) unlocks it;
//! - when every master descriptor is closed the terminal hangs up: the
//!   slave reads end of file (pending input is dropped), writes fail with
//!   `EIO`, its session's foreground group gets `SIGHUP` and `SIGCONT`, and
//!   `/dev/pts/N` goes away;
//! - once the slave has been opened and every slave descriptor is closed,
//!   reading the master fails with `EIO`;
//! - a session leader without a controlling terminal takes the slave with
//!   `TIOCSCTTY`; its session's background groups are then stopped by
//!   `SIGTTIN` and `SIGTTOU` as on the host's terminal.
//!
//! Snapshots refuse a system with a pseudo-terminal open.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};

use crate::fs::{Device, Ino, NodeKind};
use crate::process::{Pid, Process};
use crate::tty::Tty;

/// Bytes the slave's output holds before its writers wait.
pub(crate) const CAPACITY: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct Pty {
    pub index: u32,
    /// The slave's settings and input.
    pub tty: Tty,
    /// What the slave wrote (echo included), for the master to read.
    pub to_master: VecDeque<u8>,
    /// `TIOCSPTLCK`: the slave cannot be opened yet.
    pub locked: bool,
    /// `struct winsize`: rows, columns, x and y pixels.
    pub winsize: [u16; 4],
    /// The session it is the controlling terminal of.
    pub session: Option<Pid>,
    /// Its foreground process group.
    pub pgrp: Pid,
    /// Open descriptions of each side.
    pub masters: usize,
    pub slaves: usize,
    /// The slave has been opened at least once.
    pub slave_opened: bool,
    /// Every master is closed: the terminal hung up.
    pub hung_up: bool,
    /// Its session has been told of the hang-up.
    pub hangup_sent: bool,
    /// `/dev/pts/N`.
    pub node: Ino,
    /// Counts changes, for edge-triggered `epoll`.
    pub generation: u64,
}

impl Pty {
    /// Applies keys typed on the master: echo goes back to the master, and
    /// a signal (Ctrl-C, Ctrl-\, Ctrl-Z) is returned for the foreground
    /// group.
    pub fn type_keys(&mut self, data: &[u8]) -> Option<crate::process::Signal> {
        let mut echo = Vec::new();
        let signal = self.tty.input(data, &mut echo);
        self.to_master.extend(echo);
        self.generation += 1;
        signal
    }
}

/// One side of a pseudo-terminal, held by an open file description.
/// Dropping it (the description closed for good) counts the side closed.
#[derive(Debug)]
pub(crate) struct End {
    pub pty: Rc<RefCell<Pty>>,
    pub master: bool,
    /// `/dev/ptmx` or `/dev/pts/N`: what `fstat` reports.
    pub ino: Ino,
}

impl End {
    pub fn new(pty: &Rc<RefCell<Pty>>, master: bool, ino: Ino) -> End {
        {
            let mut p = pty.borrow_mut();
            if master {
                p.masters += 1;
            } else {
                p.slaves += 1;
                p.slave_opened = true;
            }
            p.generation += 1;
        }
        End {
            pty: Rc::clone(pty),
            master,
            ino,
        }
    }
}

impl Drop for End {
    fn drop(&mut self) {
        let mut p = self.pty.borrow_mut();
        p.generation += 1;
        if self.master {
            p.masters -= 1;
            if p.masters == 0 {
                p.hung_up = true;
                p.tty.flush_input();
            }
        } else {
            p.slaves -= 1;
        }
    }
}

/// Every pseudo-terminal, by number.
#[derive(Default)]
pub(crate) struct Ptys {
    by_index: BTreeMap<u32, Weak<RefCell<Pty>>>,
}

impl Ptys {
    pub fn is_empty(&self) -> bool {
        self.by_index.is_empty()
    }

    /// The pseudo-terminals still open.
    pub fn live(&self) -> impl Iterator<Item = Rc<RefCell<Pty>>> + '_ {
        self.by_index.values().filter_map(Weak::upgrade)
    }

    pub fn get(&self, index: u32) -> Option<Rc<RefCell<Pty>>> {
        self.by_index.get(&index)?.upgrade()
    }
}

/// `open("/dev/ptmx")`: a new pair, its slave node owned by the opener.
/// Returns the master's end.
pub(crate) fn open_master(p: &mut Process, ptmx: Ino) -> Result<End, i64> {
    let index = (0..)
        .find(|i| !p.ptys.by_index.contains_key(i))
        .expect("a free number");
    let pts =
        p.fs.lookup(crate::fs::ROOT, b"/dev/pts", true)
            .map_err(|_| crate::errno::ENOENT)?;
    let name = index.to_string().into_bytes();
    let node =
        p.fs.create(pts, &name, NodeKind::Device(Device::PtySlave(index)), 0o620)?;
    let pty = Rc::new(RefCell::new(Pty {
        index,
        tty: Tty::default(),
        to_master: VecDeque::new(),
        locked: true,
        winsize: [0; 4],
        session: None,
        pgrp: 0,
        masters: 0,
        slaves: 0,
        slave_opened: false,
        hung_up: false,
        hangup_sent: false,
        node,
        generation: 0,
    }));
    p.ptys.by_index.insert(index, Rc::downgrade(&pty));
    Ok(End::new(&pty, true, ptmx))
}

/// `open("/dev/pts/N")`: `EIO` while it is locked or after a hang-up.
pub(crate) fn open_slave(p: &mut Process, index: u32, ino: Ino) -> Result<End, i64> {
    let pty = p.ptys.get(index).ok_or(crate::errno::EIO)?;
    let (locked, hung_up) = {
        let t = pty.borrow();
        (t.locked, t.hung_up)
    };
    if locked || hung_up {
        return Err(crate::errno::EIO);
    }
    Ok(End::new(&pty, false, ino))
}

/// Tidies up after closes: a terminal whose masters are gone tells its
/// session (`SIGHUP` and `SIGCONT` to the foreground group) and loses its
/// name; one that nothing holds is forgotten. Names in `/dev/pts` that no
/// terminal backs (from a restored file system) are removed.
pub(crate) fn sweep(p: &mut Process) {
    let mut hangups = Vec::new();
    let mut gone = Vec::new();
    for (&index, weak) in &p.ptys.by_index {
        match weak.upgrade() {
            Some(pty) => {
                let mut t = pty.borrow_mut();
                if t.hung_up && !t.hangup_sent {
                    t.hangup_sent = true;
                    if t.session.take().is_some() && t.pgrp != 0 {
                        hangups.push(t.pgrp);
                    }
                    gone.push(index);
                }
            }
            None => gone.push(index),
        }
    }
    p.ptys.by_index.retain(|_, weak| weak.strong_count() > 0);
    if let Ok(pts) = p.fs.lookup(crate::fs::ROOT, b"/dev/pts", true)
        && let Ok(names) = p.fs.list(pts)
    {
        for (name, ino) in names {
            let index = match p.fs.node(ino).kind {
                NodeKind::Device(Device::PtySlave(n)) => n,
                _ => continue,
            };
            let backed = p
                .ptys
                .get(index)
                .is_some_and(|t| !t.borrow().hung_up && t.borrow().node == ino);
            if !backed || gone.contains(&index) {
                let _ = p.fs.unlink(pts, &name, false);
            }
        }
    }
    for pgrp in hangups {
        p.signal_group(pgrp, crate::signal::SigInfo::kernel(crate::signal::SIGHUP));
        p.signal_group(pgrp, crate::signal::SigInfo::kernel(crate::signal::SIGCONT));
    }
}
