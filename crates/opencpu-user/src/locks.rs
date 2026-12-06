//! `fcntl` record locks: POSIX locks (`F_SETLK`, `F_SETLKW`, `F_GETLK`),
//! owned by a process, and open file description locks (`F_OFD_*`), owned
//! by a description.
//!
//! As on Linux: a lock covers a byte range (to the end of the file and
//! beyond when its length is 0); an owner's own locks never conflict and
//! are split, replaced and merged as it locks and unlocks; a read lock
//! needs the descriptor open for reading and a write lock for writing; a
//! process loses all its POSIX locks on a file when it closes any
//! descriptor of that file, or exits; description locks go with the
//! description. `F_SETLKW` waits; deadlocks are not detected.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::errno::*;
use crate::fd::{Description, Shared, Target};
use crate::fs::{Ino, NodeKind};
use crate::process::{Pid, Process};
use crate::syscall::{BlockReason, SyscallResult, read_guest, write_or_fault};

const F_RDLCK: u16 = 0;
const F_WRLCK: u16 = 1;
const F_UNLCK: u16 = 2;

#[derive(Clone, Debug)]
enum Owner {
    Process(Pid),
    Description(Weak<RefCell<Description>>),
}

impl Owner {
    fn same(&self, other: &Owner) -> bool {
        match (self, other) {
            (Owner::Process(a), Owner::Process(b)) => a == b,
            (Owner::Description(a), Owner::Description(b)) => a.ptr_eq(b),
            _ => false,
        }
    }

    fn alive(&self) -> bool {
        match self {
            Owner::Process(_) => true,
            Owner::Description(d) => d.strong_count() > 0,
        }
    }
}

#[derive(Clone, Debug)]
struct Lock {
    owner: Owner,
    write: bool,
    start: u64,
    /// Exclusive; `u64::MAX` for "to the end of the file and beyond".
    end: u64,
}

/// The record locks of every file.
#[derive(Default)]
pub(crate) struct Locks {
    by_file: HashMap<Ino, Vec<Lock>>,
}

impl Locks {
    /// Process `pid` closed a descriptor of `ino`: its POSIX locks on it go.
    pub fn release(&mut self, pid: Pid, ino: Ino) {
        if let Some(list) = self.by_file.get_mut(&ino) {
            list.retain(|l| !matches!(l.owner, Owner::Process(p) if p == pid));
        }
    }

    /// Process `pid` exited.
    pub fn release_process(&mut self, pid: Pid) {
        for list in self.by_file.values_mut() {
            list.retain(|l| !matches!(l.owner, Owner::Process(p) if p == pid));
        }
        self.by_file.retain(|_, list| !list.is_empty());
    }

    /// Whether process `pid` holds a POSIX lock on `ino`.
    pub fn holds(&self, pid: Pid, ino: Ino) -> bool {
        self.by_file.get(&ino).is_some_and(|list| {
            list.iter()
                .any(|l| matches!(l.owner, Owner::Process(p) if p == pid))
        })
    }

    fn list(&mut self, ino: Ino) -> &mut Vec<Lock> {
        let list = self.by_file.entry(ino).or_default();
        list.retain(|l| l.owner.alive());
        list
    }
}

/// `struct flock`: type, whence, start, length, pid (32 bytes).
struct Flock {
    kind: u16,
    whence: u16,
    start: i64,
    len: i64,
    pid: i32,
}

fn read_flock(p: &mut Process, addr: u64) -> Result<Flock, i64> {
    let b = read_guest(p, addr, 32)?;
    Ok(Flock {
        kind: u16::from_le_bytes([b[0], b[1]]),
        whence: u16::from_le_bytes([b[2], b[3]]),
        start: i64::from_le_bytes(b[8..16].try_into().unwrap()),
        len: i64::from_le_bytes(b[16..24].try_into().unwrap()),
        pid: i32::from_le_bytes(b[24..28].try_into().unwrap()),
    })
}

fn write_flock(p: &mut Process, addr: u64, f: &Flock) -> i64 {
    let mut b = [0u8; 32];
    b[0..2].copy_from_slice(&f.kind.to_le_bytes());
    b[2..4].copy_from_slice(&f.whence.to_le_bytes());
    b[8..16].copy_from_slice(&f.start.to_le_bytes());
    b[16..24].copy_from_slice(&f.len.to_le_bytes());
    b[24..28].copy_from_slice(&f.pid.to_le_bytes());
    write_or_fault(p, addr, &b, 0)
}

/// `fcntl(fd, cmd, &flock)` for the lock commands: `F_GETLK` (5),
/// `F_SETLK` (6), `F_SETLKW` (7), and the description ones (36, 37, 38).
pub(crate) fn fcntl(
    p: &mut Process,
    description: Shared,
    cmd: u64,
    arg: u64,
) -> Result<i64, SyscallResult> {
    let ofd = cmd >= 36;
    let (ino, offset, readable, writable) = {
        let d = description.borrow();
        let Target::Node(ino) = d.target else {
            return Ok(EINVAL);
        };
        (ino, d.offset, d.readable(), d.writable())
    };
    let mut f = read_flock(p, arg)?;
    if ofd && f.pid != 0 {
        return Ok(EINVAL);
    }
    let size = match &p.fs.node(ino).kind {
        NodeKind::File(data) => data.len() as i64,
        NodeKind::Stored { size, .. } => *size as i64,
        _ => 0,
    };
    let base = match f.whence {
        0 => 0,
        1 => offset as i64,
        2 => size,
        _ => return Ok(EINVAL),
    };
    let Some(mut start) = base.checked_add(f.start) else {
        return Ok(EOVERFLOW);
    };
    let mut end = if f.len == 0 {
        u64::MAX
    } else if f.len > 0 {
        match start.checked_add(f.len) {
            Some(e) => e as u64,
            None => return Ok(EOVERFLOW),
        }
    } else {
        let e = start as u64;
        start += f.len;
        e
    };
    if start < 0 {
        return Ok(EINVAL);
    }
    if end == 0 {
        end = u64::MAX;
    }
    let start = start as u64;
    let owner = if ofd {
        Owner::Description(Rc::downgrade(&description))
    } else {
        Owner::Process(p.pid)
    };
    let write = match f.kind {
        F_RDLCK => false,
        F_WRLCK => true,
        F_UNLCK => false,
        _ => return Ok(EINVAL),
    };
    let conflict = |list: &[Lock]| {
        list.iter()
            .find(|l| !l.owner.same(&owner) && l.start < end && start < l.end && (write || l.write))
            .cloned()
    };
    if cmd == 5 || cmd == 36 {
        // F_GETLK: the first lock that would stop this one.
        if f.kind == F_UNLCK {
            return Ok(EINVAL);
        }
        let found = conflict(p.locks.list(ino));
        match found {
            Some(l) => {
                f.kind = if l.write { F_WRLCK } else { F_RDLCK };
                f.whence = 0;
                f.start = l.start as i64;
                f.len = if l.end == u64::MAX {
                    0
                } else {
                    (l.end - l.start) as i64
                };
                f.pid = match l.owner {
                    Owner::Process(pid) => pid as i32,
                    Owner::Description(_) => -1,
                };
            }
            None => f.kind = F_UNLCK,
        }
        return Ok(write_flock(p, arg, &f));
    }
    if f.kind == F_RDLCK && !readable || f.kind == F_WRLCK && !writable {
        return Ok(EBADF);
    }
    let list = p.locks.list(ino);
    if f.kind != F_UNLCK && conflict(list).is_some() {
        return if cmd == 7 || cmd == 38 {
            Err(SyscallResult::Block(BlockReason::Retry))
        } else {
            Ok(EAGAIN)
        };
    }
    // Take the range out of the owner's locks, splitting them.
    let mut kept = Vec::new();
    for l in list.drain(..) {
        if !l.owner.same(&owner) || l.end <= start || end <= l.start {
            kept.push(l);
            continue;
        }
        if l.start < start {
            kept.push(Lock {
                end: start,
                ..l.clone()
            });
        }
        if end < l.end {
            kept.push(Lock { start: end, ..l });
        }
    }
    if f.kind != F_UNLCK {
        // Merge with the owner's touching locks of the same kind.
        let (mut start, mut end) = (start, end);
        kept.retain(|l| {
            let touches =
                l.owner.same(&owner) && l.write == write && l.start <= end && start <= l.end;
            if touches {
                start = start.min(l.start);
                end = end.max(l.end);
            }
            !touches
        });
        kept.push(Lock {
            owner,
            write,
            start,
            end,
        });
    }
    kept.sort_by_key(|l| l.start);
    *list = kept;
    Ok(0)
}

// ---- Snapshots ----------------------------------------------------------------

use crate::fd::Descriptions;
use crate::snapshot::{Reader, Result as SnapResult, SnapshotError, Writer};

impl Locks {
    pub(crate) fn save(&self, w: &mut Writer, descriptions: &Descriptions) {
        let mut all = Vec::new();
        for (&ino, list) in &self.by_file {
            for l in list {
                let owner = match &l.owner {
                    Owner::Process(pid) => Some((0u8, *pid)),
                    Owner::Description(d) => d
                        .upgrade()
                        .and_then(|d| descriptions.index_of(&d))
                        .map(|i| (1u8, i)),
                };
                if let Some(owner) = owner {
                    all.push((ino, owner, l.write, l.start, l.end));
                }
            }
        }
        all.sort_unstable();
        w.usize(all.len());
        for (ino, (kind, id), write, start, end) in all {
            w.usize(ino);
            w.u8(kind);
            w.u32(id);
            w.bool(write);
            w.u64(start);
            w.u64(end);
        }
    }

    pub(crate) fn load(r: &mut Reader, descriptions: &[Shared]) -> SnapResult<Locks> {
        let mut locks = Locks::default();
        for _ in 0..r.len()? {
            let ino = r.usize()?;
            let owner = match (r.u8()?, r.u32()?) {
                (0, pid) => Owner::Process(pid),
                (1, i) => Owner::Description(Rc::downgrade(
                    descriptions
                        .get(i as usize)
                        .ok_or_else(|| SnapshotError::Format("bad lock owner".into()))?,
                )),
                _ => return Err(SnapshotError::Format("bad lock owner".into())),
            };
            let lock = Lock {
                owner,
                write: r.bool()?,
                start: r.u64()?,
                end: r.u64()?,
            };
            locks.by_file.entry(ino).or_default().push(lock);
        }
        Ok(locks)
    }
}
