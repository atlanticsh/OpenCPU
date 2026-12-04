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
use crate::socket::UnixStream;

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
    /// One end of a connected pair of Unix stream sockets (`socketpair`).
    Socket(Rc<RefCell<UnixStream>>),
    EventFd(Rc<RefCell<EventFd>>),
    TimerFd(Rc<RefCell<TimerFd>>),
    SignalFd(Rc<RefCell<SignalFd>>),
    Epoll(Rc<RefCell<Epoll>>),
}

// Status flags (asm-generic `fcntl.h`).
pub(crate) const O_ACCMODE: u32 = 0o3;
pub(crate) const O_WRONLY: u32 = 0o1;
pub(crate) const O_CREAT: u32 = 0o100;
pub(crate) const O_EXCL: u32 = 0o200;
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
}

impl Description {
    pub fn new(target: Target, flags: u32) -> Description {
        Description {
            target,
            offset: 0,
            flags,
            dir_pos: 0,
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

/// Most descriptors a process may have open (`RLIMIT_NOFILE`).
pub(crate) const MAX_FDS: usize = 1024;

#[derive(Clone)]
struct Slot {
    description: Shared,
    cloexec: bool,
}

/// A process's file descriptor table.
#[derive(Clone, Default)]
pub(crate) struct FdTable {
    slots: Vec<Option<Slot>>,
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
        let fd = (min..MAX_FDS).find(|&i| self.slots.get(i).is_none_or(Option::is_none))?;
        self.install(fd, description, cloexec);
        Some(fd as i32)
    }

    /// Puts `description` at `fd`, closing what was there (`dup2`, `dup3`).
    pub fn put(&mut self, fd: i32, description: Shared, cloexec: bool) -> bool {
        match usize::try_from(fd) {
            Ok(i) if i < MAX_FDS => {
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
