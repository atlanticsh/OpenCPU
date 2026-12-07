//! `inotify`: watching files and directories for changes.
//!
//! An instance (`inotify_init1`) is a descriptor with watches, each on an
//! inode with an event mask, and a queue of events that `read` returns as
//! `struct inotify_event` records. The file system calls report what they
//! do ([`notify`]): a watch on a directory hears about its entries (with
//! their names) and itself, a watch on a file about the file. As on Linux,
//! an event identical to the last one queued is not queued again, moves
//! pair `IN_MOVED_FROM` and `IN_MOVED_TO` by a cookie, a watch ends with
//! `IN_IGNORED` (removed, one-shot, or its inode deleted), and a read too
//! small for the next event fails with `EINVAL`.
//!
//! Differences: `IN_DELETE_SELF` comes when the last name goes, even if
//! the file is still open; there is no queue limit (`IN_Q_OVERFLOW`).
//! Snapshots refuse a system with an instance open.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::{Rc, Weak};

use crate::errno::*;
use crate::fd::{Description, O_CLOEXEC, O_NONBLOCK, Target};
use crate::fs::Ino;
use crate::process::Process;
use crate::syscall::{BlockReason, SyscallResult};

pub(crate) const IN_ACCESS: u32 = 0x1;
pub(crate) const IN_MODIFY: u32 = 0x2;
pub(crate) const IN_ATTRIB: u32 = 0x4;
pub(crate) const IN_CLOSE_WRITE: u32 = 0x8;
pub(crate) const IN_CLOSE_NOWRITE: u32 = 0x10;
pub(crate) const IN_OPEN: u32 = 0x20;
pub(crate) const IN_MOVED_FROM: u32 = 0x40;
pub(crate) const IN_MOVED_TO: u32 = 0x80;
pub(crate) const IN_CREATE: u32 = 0x100;
pub(crate) const IN_DELETE: u32 = 0x200;
pub(crate) const IN_DELETE_SELF: u32 = 0x400;
pub(crate) const IN_MOVE_SELF: u32 = 0x800;
const IN_ALL_EVENTS: u32 = 0xfff;
pub(crate) const IN_IGNORED: u32 = 0x8000;
pub(crate) const IN_ISDIR: u32 = 0x4000_0000;
const IN_ONLYDIR: u32 = 0x0100_0000;
const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_EXCL_UNLINK: u32 = 0x0400_0000;
const IN_MASK_CREATE: u32 = 0x1000_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
const IN_ONESHOT: u32 = 0x8000_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Event {
    wd: i32,
    mask: u32,
    cookie: u32,
    name: Vec<u8>,
}

impl Event {
    /// `struct inotify_event` with the name NUL-padded to a multiple of 16
    /// bytes, as Linux pads it.
    fn bytes(&self) -> Vec<u8> {
        let len = if self.name.is_empty() {
            0
        } else {
            (self.name.len() + 1).next_multiple_of(16)
        };
        let mut out = Vec::with_capacity(16 + len);
        out.extend_from_slice(&self.wd.to_le_bytes());
        out.extend_from_slice(&self.mask.to_le_bytes());
        out.extend_from_slice(&self.cookie.to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&self.name);
        out.resize(16 + len, 0);
        out
    }

    fn size(&self) -> usize {
        16 + if self.name.is_empty() {
            0
        } else {
            (self.name.len() + 1).next_multiple_of(16)
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Inotify {
    /// Watches by descriptor: inode and mask.
    watches: BTreeMap<i32, (Ino, u32)>,
    next_wd: i32,
    queue: VecDeque<Event>,
    pub generation: u64,
}

impl Inotify {
    /// Bytes queued (`FIONREAD`).
    pub fn queued(&self) -> usize {
        self.queue.iter().map(Event::size).sum()
    }

    pub fn readable(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Watches `ino` for `mask` (added to the mask of a watch it already
    /// has): its watch descriptor.
    pub fn watch(&mut self, ino: Ino, mask: u32) -> i32 {
        if let Some((&wd, &(_, old))) = self.watches.iter().find(|(_, (w, _))| *w == ino) {
            self.watches.insert(wd, (ino, old | mask));
            return wd;
        }
        let wd = self.next_wd;
        self.next_wd += 1;
        self.watches.insert(wd, (ino, mask));
        wd
    }

    /// Ends watch `wd` (with `IN_IGNORED`, as `inotify_rm_watch`).
    pub fn unwatch(&mut self, wd: i32) {
        if self.watches.remove(&wd).is_some() {
            self.push(ignored(wd));
        }
    }

    /// The inode watch `wd` is on.
    pub fn ino_of(&self, wd: i32) -> Option<Ino> {
        self.watches.get(&wd).map(|&(ino, _)| ino)
    }

    /// The watch on `ino`, if any.
    pub fn wd_of(&self, ino: Ino) -> Option<i32> {
        self.watches
            .iter()
            .find(|(_, (w, _))| *w == ino)
            .map(|(&wd, _)| wd)
    }

    /// Queues an event for watch `wd` (one the host makes up).
    pub fn queue(&mut self, wd: i32, mask: u32, cookie: u32, name: Vec<u8>) {
        self.push(Event {
            wd,
            mask,
            cookie,
            name,
        });
    }

    /// Takes the queued events: `(wd, mask, cookie, name)`.
    pub fn take(&mut self) -> Vec<(i32, u32, u32, Vec<u8>)> {
        if !self.queue.is_empty() {
            self.generation += 1;
        }
        self.queue
            .drain(..)
            .map(|e| (e.wd, e.mask, e.cookie, e.name))
            .collect()
    }

    fn push(&mut self, event: Event) {
        if self.queue.back() != Some(&event) {
            self.queue.push_back(event);
            self.generation += 1;
        }
    }
}

/// The instances open, to tell about changes.
#[derive(Default)]
pub(crate) struct Instances {
    list: Vec<Weak<RefCell<Inotify>>>,
    /// The last move cookie handed out.
    cookie: u32,
}

impl Instances {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// A new cookie to pair the two halves of a rename.
    pub fn cookie(&mut self) -> u32 {
        self.cookie = self.cookie.wrapping_add(1).max(1);
        self.cookie
    }
}

/// Reports `mask` on `ino` to every watch on it and, with `parent`, to
/// every watch on the directory `parent.0` holding it as `parent.1`
/// (first, as Linux does). `IN_ISDIR` in `mask` marks a directory.
pub(crate) fn notify(
    p: &mut Process,
    ino: Ino,
    parent: Option<(Ino, &[u8])>,
    mask: u32,
    cookie: u32,
) {
    if p.inotify.is_empty() {
        return;
    }
    p.inotify.list.retain(|w| w.strong_count() > 0);
    for weak in &p.inotify.list {
        let Some(instance) = weak.upgrade() else {
            continue;
        };
        let mut i = instance.borrow_mut();
        let mut targets: Vec<(Ino, Vec<u8>)> = Vec::new();
        if let Some((dir, name)) = parent {
            targets.push((dir, name.to_vec()));
        }
        targets.push((ino, Vec::new()));
        for (target, name) in targets {
            let wds: Vec<(i32, u32)> = i
                .watches
                .iter()
                .filter(|(_, (w_ino, w_mask))| {
                    *w_ino == target && w_mask & mask & IN_ALL_EVENTS != 0
                })
                .map(|(&wd, &(_, m))| (wd, m))
                .collect();
            for (wd, watch_mask) in wds {
                i.push(Event {
                    wd,
                    mask: mask & (IN_ALL_EVENTS | IN_ISDIR),
                    cookie,
                    name: name.clone(),
                });
                if watch_mask & IN_ONESHOT != 0 {
                    i.watches.remove(&wd);
                    i.push(ignored(wd));
                }
            }
        }
    }
}

fn ignored(wd: i32) -> Event {
    Event {
        wd,
        mask: IN_IGNORED,
        cookie: 0,
        name: Vec::new(),
    }
}

/// `ino` is gone (its last name removed): its watches report
/// `IN_DELETE_SELF` and end.
pub(crate) fn deleted(p: &mut Process, ino: Ino) {
    if p.inotify.is_empty() {
        return;
    }
    notify(p, ino, None, IN_DELETE_SELF, 0);
    for weak in &p.inotify.list {
        let Some(instance) = weak.upgrade() else {
            continue;
        };
        let mut i = instance.borrow_mut();
        let wds: Vec<i32> = i
            .watches
            .iter()
            .filter(|(_, (w, _))| *w == ino)
            .map(|(&wd, _)| wd)
            .collect();
        for wd in wds {
            i.watches.remove(&wd);
            i.push(ignored(wd));
        }
    }
}

/// A new instance without a descriptor, for the host's watches: it hears
/// of changes as long as the host holds it.
pub(crate) fn host_instance(p: &mut Process) -> Rc<RefCell<Inotify>> {
    let instance = Rc::new(RefCell::new(Inotify {
        next_wd: 1,
        ..Inotify::default()
    }));
    p.inotify.list.push(Rc::downgrade(&instance));
    instance
}

/// `inotify_init1(flags)`.
pub(crate) fn init1(p: &mut Process, flags: u64) -> i64 {
    let flags = flags as u32;
    if flags & !(O_NONBLOCK | O_CLOEXEC) != 0 {
        return EINVAL;
    }
    let instance = Rc::new(RefCell::new(Inotify {
        next_wd: 1,
        ..Inotify::default()
    }));
    p.inotify.list.push(Rc::downgrade(&instance));
    let d = Rc::new(RefCell::new(Description::new(
        Target::Inotify(instance),
        flags & O_NONBLOCK,
    )));
    p.fds
        .alloc(d, flags & O_CLOEXEC != 0, 0)
        .map_or(EMFILE, i64::from)
}

fn instance_of(p: &Process, fd: i32) -> Result<Rc<RefCell<Inotify>>, i64> {
    match &p.fds.get(fd).ok_or(EBADF)?.borrow().target {
        Target::Inotify(i) => Ok(Rc::clone(i)),
        _ => Err(EINVAL),
    }
}

/// `inotify_add_watch(fd, path, mask)`: the watch descriptor (the same
/// one for an inode already watched).
pub(crate) fn add_watch(p: &mut Process, fd: i32, path: u64, mask: u64) -> i64 {
    let mask = mask as u32;
    let instance = match instance_of(p, fd) {
        Ok(i) => i,
        Err(e) => return e,
    };
    if mask & IN_ALL_EVENTS == 0 || (mask & IN_MASK_ADD != 0 && mask & IN_MASK_CREATE != 0) {
        return EINVAL;
    }
    let Ok(name) = p.mem.read_cstr(path, crate::fs::PATH_MAX) else {
        return EFAULT;
    };
    let ino = match p.fs.lookup(p.cwd, &name, mask & IN_DONT_FOLLOW == 0) {
        Ok(ino) => ino,
        Err(e) => return e,
    };
    if mask & IN_ONLYDIR != 0 && !p.fs.node(ino).is_dir() {
        return ENOTDIR;
    }
    if !p.fs.node(ino).permitted(&p.fs.who, crate::fs::MAY_READ) {
        return EACCES;
    }
    let keep = mask & (IN_ALL_EVENTS | IN_ONESHOT | IN_EXCL_UNLINK);
    let mut i = instance.borrow_mut();
    if let Some((&wd, &(_, old))) = i.watches.iter().find(|(_, (w, _))| *w == ino) {
        if mask & IN_MASK_CREATE != 0 {
            return EEXIST;
        }
        let new = if mask & IN_MASK_ADD != 0 {
            old | keep
        } else {
            keep
        };
        i.watches.insert(wd, (ino, new));
        return i64::from(wd);
    }
    let wd = i.next_wd;
    i.next_wd += 1;
    i.watches.insert(wd, (ino, keep));
    i64::from(wd)
}

/// `inotify_rm_watch(fd, wd)`: the watch ends with `IN_IGNORED`.
pub(crate) fn rm_watch(p: &mut Process, fd: i32, wd: i32) -> i64 {
    let instance = match instance_of(p, fd) {
        Ok(i) => i,
        Err(e) => return e,
    };
    let mut i = instance.borrow_mut();
    if i.watches.remove(&wd).is_none() {
        return EINVAL;
    }
    i.push(ignored(wd));
    0
}

/// `read` on an instance: whole events, as many as fit.
pub(crate) fn read(
    i: &RefCell<Inotify>,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    let mut i = i.borrow_mut();
    let Some(first) = i.queue.front() else {
        return Err(if nonblock {
            EAGAIN.into()
        } else {
            SyscallResult::Block(BlockReason::Retry)
        });
    };
    if first.size() > max {
        return Err(EINVAL.into());
    }
    let mut out = Vec::new();
    while let Some(e) = i.queue.front() {
        if out.len() + e.size() > max {
            break;
        }
        out.extend(e.bytes());
        i.queue.pop_front();
    }
    i.generation += 1;
    Ok(out)
}
