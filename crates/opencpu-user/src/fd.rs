//! File descriptors and open file descriptions.
//!
//! As on Linux, a file descriptor points to an open file description, which
//! holds the file offset and status flags. `dup` makes a second descriptor
//! for the same description, so the two share their offset.

use std::cell::RefCell;
use std::rc::Rc;

use crate::events::{Epoll, EventFd, SignalFd, TimerFd};
use crate::fs::Ino;
use crate::pipe;
use crate::socket::Socket;

/// What an open file description reads and writes.
#[derive(Clone, Debug)]
pub(crate) enum Target {
    /// One of the host's standard streams (0, 1, 2), as given to the process
    /// at start. When it is a terminal, reads come from the keyboard through
    /// the line discipline and writes go to the screen.
    Host(i32),
    /// An inode of the guest file system.
    Node(Ino),
    /// One end of a pipe.
    Pipe(Rc<pipe::End>),
    /// A socket (Unix, TCP or UDP over loopback).
    Socket(Rc<RefCell<Socket>>),
    EventFd(Rc<RefCell<EventFd>>),
    TimerFd(Rc<RefCell<TimerFd>>),
    SignalFd(Rc<RefCell<SignalFd>>),
    Epoll(Rc<RefCell<Epoll>>),
    /// One side of a pseudo-terminal.
    Pty(Rc<crate::pty::End>),
    Inotify(Rc<RefCell<crate::inotify::Inotify>>),
}

// Status flags (asm-generic `fcntl.h`).
pub(crate) const O_ACCMODE: u32 = 0o3;
pub(crate) const O_WRONLY: u32 = 0o1;
pub(crate) const O_CREAT: u32 = 0o100;
pub(crate) const O_EXCL: u32 = 0o200;
pub(crate) const O_NOCTTY: u32 = 0o400;
pub(crate) const O_TRUNC: u32 = 0o1000;
pub(crate) const O_APPEND: u32 = 0o2000;
pub(crate) const O_NONBLOCK: u32 = 0o4000;
pub(crate) const O_DIRECTORY: u32 = 0o200000;
pub(crate) const O_NOFOLLOW: u32 = 0o400000;
pub(crate) const O_CLOEXEC: u32 = 0o2000000;
pub(crate) const O_PATH: u32 = 0o10000000;
/// Flags `F_SETFL` may change.
pub(crate) const SETFL_MASK: u32 = O_APPEND | O_NONBLOCK;

/// An open file description.
#[derive(Debug)]
pub(crate) struct Description {
    pub target: Target,
    pub offset: u64,
    /// Access mode and status flags (`O_RDWR | O_APPEND`…).
    pub flags: u32,
    /// For directories: how many entries `getdents64` has returned.
    pub dir_pos: usize,
    /// The directory and name it was opened by, for `inotify`'s events
    /// on the directory.
    pub name: Option<(Ino, Vec<u8>)>,
}

impl Description {
    pub fn new(target: Target, flags: u32) -> Description {
        Description {
            target,
            offset: 0,
            flags,
            dir_pos: 0,
            name: None,
        }
    }

    pub fn readable(&self) -> bool {
        self.flags & O_PATH == 0 && self.flags & O_ACCMODE != O_WRONLY
    }

    pub fn writable(&self) -> bool {
        self.flags & O_PATH == 0 && self.flags & O_ACCMODE != 0
    }
}

pub(crate) type Shared = Rc<RefCell<Description>>;

/// The default `RLIMIT_NOFILE`.
pub(crate) const MAX_FDS: usize = 1024;

#[derive(Clone)]
struct Slot {
    description: Shared,
    cloexec: bool,
}

/// A process's file descriptor table.
#[derive(Clone)]
pub(crate) struct FdTable {
    slots: Vec<Option<Slot>>,
    /// Descriptors must be below this (`RLIMIT_NOFILE`).
    pub limit: usize,
}

impl Default for FdTable {
    fn default() -> FdTable {
        FdTable {
            slots: Vec::new(),
            limit: MAX_FDS,
        }
    }
}

impl FdTable {
    /// Descriptors 0, 1 and 2 on the host's standard streams.
    pub fn standard() -> FdTable {
        let mut table = FdTable::default();
        for (fd, flags) in [(0, 0), (1, O_WRONLY), (2, O_WRONLY)] {
            let description = Rc::new(RefCell::new(Description::new(Target::Host(fd), flags)));
            table.install(fd as usize, description, false);
        }
        table
    }

    pub fn get(&self, fd: i32) -> Option<Shared> {
        let slot = self.slots.get(usize::try_from(fd).ok()?)?.as_ref()?;
        Some(Rc::clone(&slot.description))
    }

    pub fn cloexec(&self, fd: i32) -> Option<bool> {
        let slot = self.slots.get(usize::try_from(fd).ok()?)?.as_ref()?;
        Some(slot.cloexec)
    }

    pub fn set_cloexec(&mut self, fd: i32, cloexec: bool) -> bool {
        match usize::try_from(fd).ok().and_then(|i| self.slots.get_mut(i)) {
            Some(Some(slot)) => {
                slot.cloexec = cloexec;
                true
            }
            _ => false,
        }
    }

    fn install(&mut self, fd: usize, description: Shared, cloexec: bool) {
        if self.slots.len() <= fd {
            self.slots.resize(fd + 1, None);
        }
        self.slots[fd] = Some(Slot {
            description,
            cloexec,
        });
    }

    /// Puts `description` at the lowest free descriptor ≥ `min`.
    pub fn alloc(&mut self, description: Shared, cloexec: bool, min: usize) -> Option<i32> {
        let fd = (min..self.limit).find(|&i| self.slots.get(i).is_none_or(Option::is_none))?;
        self.install(fd, description, cloexec);
        Some(fd as i32)
    }

    /// Puts `description` at `fd`, closing what was there (`dup2`, `dup3`).
    pub fn put(&mut self, fd: i32, description: Shared, cloexec: bool) -> bool {
        match usize::try_from(fd) {
            Ok(i) if i < self.limit => {
                self.install(i, description, cloexec);
                true
            }
            _ => false,
        }
    }

    pub fn close(&mut self, fd: i32) -> bool {
        match usize::try_from(fd).ok().and_then(|i| self.slots.get_mut(i)) {
            Some(slot @ Some(_)) => {
                *slot = None;
                true
            }
            _ => false,
        }
    }

    /// Open descriptors, in order.
    pub fn open_fds(&self) -> Vec<i32> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_some())
            .map(|(i, _)| i as i32)
            .collect()
    }
}

// ---- Snapshots ----------------------------------------------------------

use std::collections::HashMap;

use crate::events::PendingWatch;
use crate::snapshot::{Kind, Reader, Result as SnapResult, SnapshotError, Writer};

/// The open file descriptions of every descriptor table, each once, in
/// the order first met: a snapshot numbers them so that descriptors
/// sharing one (`dup`, `fork`) still share it when restored.
pub(crate) struct Descriptions {
    pub list: Vec<Shared>,
    index: HashMap<usize, u32>,
}

impl Descriptions {
    pub fn collect<'a>(tables: impl Iterator<Item = &'a FdTable>) -> Descriptions {
        let mut d = Descriptions {
            list: Vec::new(),
            index: HashMap::new(),
        };
        for table in tables {
            for slot in table.slots.iter().flatten() {
                let key = Rc::as_ptr(&slot.description) as usize;
                if !d.index.contains_key(&key) {
                    d.index.insert(key, d.list.len() as u32);
                    d.list.push(Rc::clone(&slot.description));
                }
            }
        }
        d
    }

    /// The files these descriptions have open.
    pub fn nodes(&self) -> impl Iterator<Item = crate::fs::Ino> + '_ {
        self.list.iter().filter_map(|d| match d.borrow().target {
            Target::Node(ino) => Some(ino),
            _ => None,
        })
    }

    pub fn index_of(&self, description: &Shared) -> Option<u32> {
        self.index.get(&(Rc::as_ptr(description) as usize)).copied()
    }

    pub fn save(&self, w: &mut Writer) -> SnapResult<()> {
        w.usize(self.list.len());
        for description in &self.list {
            let d = description.borrow();
            w.u64(d.offset);
            w.u32(d.flags);
            w.usize(d.dir_pos);
            self.save_target(w, &d.target)?;
        }
        Ok(())
    }

    fn save_target(&self, w: &mut Writer, target: &Target) -> SnapResult<()> {
        match target {
            Target::Host(fd) => {
                w.u8(0);
                w.u32(*fd as u32);
            }
            Target::Node(ino) => {
                w.u8(1);
                w.usize(*ino);
            }
            Target::Pipe(end) => {
                w.u8(2);
                w.bool(end.write);
                w.shared(Kind::PipeBuffer, &end.buffer, |w, b| {
                    let b = b.borrow();
                    let (front, back) = b.data.as_slices();
                    w.usize(front.len() + back.len());
                    w.buf.extend_from_slice(front);
                    w.buf.extend_from_slice(back);
                    w.u64(b.generation);
                    w.u64(b.consumed);
                    Ok(())
                })?;
            }
            Target::Socket(_) => return Err(SnapshotError::Unsupported("an open socket")),
            Target::Pty(_) => return Err(SnapshotError::Unsupported("a pseudo-terminal")),
            Target::Inotify(_) => return Err(SnapshotError::Unsupported("an inotify instance")),
            Target::EventFd(e) => {
                w.u8(3);
                w.shared(Kind::EventFd, e, |w, e| {
                    let e = e.borrow();
                    w.u64(e.count);
                    w.bool(e.semaphore);
                    w.u64(e.generation);
                    Ok(())
                })?;
            }
            Target::TimerFd(t) => {
                w.u8(4);
                w.shared(Kind::TimerFd, t, |w, t| {
                    let t = t.borrow();
                    w.u32(t.clock as u32);
                    w.opt_i128(t.next);
                    w.i128(t.interval);
                    w.u64(t.expired);
                    w.u64(t.generation);
                    Ok(())
                })?;
            }
            Target::SignalFd(s) => {
                w.u8(5);
                w.shared(Kind::SignalFd, s, |w, s| {
                    w.u64(s.borrow().mask);
                    Ok(())
                })?;
            }
            Target::Epoll(e) => {
                w.u8(6);
                w.shared(Kind::Epoll, e, |w, e| {
                    e.borrow().save(w, &|d| self.index_of(d));
                    Ok(())
                })?;
            }
        }
        Ok(())
    }
}

/// The descriptions written by [`Descriptions::save`], with their `epoll`
/// watches attached.
pub(crate) fn load_descriptions(r: &mut Reader) -> SnapResult<Vec<Shared>> {
    let mut pending = Vec::new();
    let count = r.len()?;
    let mut list = Vec::with_capacity(count);
    for _ in 0..count {
        let offset = r.u64()?;
        let flags = r.u32()?;
        let dir_pos = r.usize()?;
        let target = load_target(r, &mut pending)?;
        list.push(Rc::new(RefCell::new(Description {
            target,
            offset,
            flags,
            dir_pos,
            name: None,
        })));
    }
    for watch in pending {
        let Some(d) = list.get(watch.description as usize) else {
            return Err(SnapshotError::Format(
                "epoll watch of no description".into(),
            ));
        };
        let d = Rc::clone(d);
        watch.attach(&d);
    }
    Ok(list)
}

fn load_target(r: &mut Reader, pending: &mut Vec<PendingWatch>) -> SnapResult<Target> {
    Ok(match r.u8()? {
        0 => Target::Host(r.u32()? as i32),
        1 => Target::Node(r.usize()?),
        2 => {
            let write = r.bool()?;
            let buffer = r.shared(Kind::PipeBuffer, |r| {
                let n = r.len()?;
                let mut data = std::collections::VecDeque::with_capacity(n);
                for _ in 0..n {
                    data.push_back(r.u8()?);
                }
                Ok(Rc::new(RefCell::new(pipe::Buffer {
                    data,
                    readers: 0,
                    writers: 0,
                    generation: r.u64()?,
                    consumed: r.u64()?,
                })))
            })?;
            Target::Pipe(Rc::new(pipe::attach(&buffer, write)))
        }
        3 => Target::EventFd(r.shared(Kind::EventFd, |r| {
            Ok(Rc::new(RefCell::new(EventFd {
                count: r.u64()?,
                semaphore: r.bool()?,
                generation: r.u64()?,
            })))
        })?),
        4 => Target::TimerFd(r.shared(Kind::TimerFd, |r| {
            Ok(Rc::new(RefCell::new(TimerFd {
                clock: r.u32()? as i32,
                next: r.opt_i128()?,
                interval: r.i128()?,
                expired: r.u64()?,
                generation: r.u64()?,
            })))
        })?),
        5 => Target::SignalFd(r.shared(Kind::SignalFd, |r| {
            Ok(Rc::new(RefCell::new(SignalFd { mask: r.u64()? })))
        })?),
        6 => Target::Epoll(r.shared(Kind::Epoll, |r| Epoll::load(r, pending))?),
        _ => return Err(SnapshotError::Format("bad file description".into())),
    })
}

impl FdTable {
    pub(crate) fn save(&self, w: &mut Writer, descriptions: &Descriptions) {
        w.usize(self.slots.len());
        for slot in &self.slots {
            match slot {
                None => w.u8(0),
                Some(s) => {
                    w.u8(1);
                    w.u32(
                        descriptions
                            .index_of(&s.description)
                            .expect("collected from this table"),
                    );
                    w.bool(s.cloexec);
                }
            }
        }
    }

    pub(crate) fn load(r: &mut Reader, descriptions: &[Shared]) -> SnapResult<FdTable> {
        let mut table = FdTable::default();
        for _ in 0..r.len()? {
            table.slots.push(match r.u8()? {
                0 => None,
                _ => {
                    let d = descriptions
                        .get(r.u32()? as usize)
                        .ok_or_else(|| SnapshotError::Format("bad descriptor".into()))?;
                    Some(Slot {
                        description: Rc::clone(d),
                        cloexec: r.bool()?,
                    })
                }
            });
        }
        Ok(table)
    }
}
