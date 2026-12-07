//! Memory system calls: `brk`, `mmap`, `munmap`, `mprotect`, `mremap`,
//! `msync` and `madvise`, over the areas of [`GuestMemory`].
//!
//! [`GuestMemory`]: crate::memory::GuestMemory

use std::rc::Rc;

use crate::errno::*;
use crate::files::{self, MmapSource};
use crate::fs::NodeKind;
use crate::memory::{
    Backing, MremapError, PAGE_SIZE, Prot, Remap, Writeback, page_ceil, page_floor,
};
use crate::process::{MMAP_TOP, Process, STACK_SIZE, STACK_TOP};

/// Largest heap `brk` may grow to; `mmap` stays above it.
const BRK_LIMIT: u64 = 1 << 30;
/// Lowest address `mmap` hands out (Linux's `vm.mmap_min_addr`).
const MMAP_MIN: u64 = 0x10000;

const MAP_SHARED: u64 = 0x01;
const MAP_PRIVATE: u64 = 0x02;
const MAP_SHARED_VALIDATE: u64 = 0x03;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;

const MREMAP_MAYMOVE: u64 = 1;
const MREMAP_FIXED: u64 = 2;

const MADV_DONTNEED: u64 = 4;
const MADV_FREE: u64 = 8;

/// `PROT_GROWSDOWN` and `PROT_GROWSUP`, accepted and ignored by `mprotect`.
const PROT_GROWS: u64 = 0x0300_0000;

/// The range `mmap` searches for free space.
fn mmap_range(p: &Process) -> (u64, u64) {
    (
        p.brk_start.saturating_add(BRK_LIMIT).max(MMAP_MIN),
        MMAP_TOP,
    )
}

/// Whether `more` bytes of address space stay within `RLIMIT_AS`. A
/// refusal is recorded for the host's exit report.
fn within_as(p: &mut Process, more: u64) -> bool {
    let limit = p.task.limit(crate::task::RLIMIT_AS);
    let within =
        limit == crate::task::RLIM_INFINITY || p.mem.reserved_bytes().saturating_add(more) <= limit;
    if !within {
        p.task.as_refused = true;
    }
    within
}

/// `brk(addr)`: grows or shrinks the heap and returns the new break, or the
/// current one if the request is invalid (Linux returns the old break on
/// failure).
pub(crate) fn brk(p: &mut Process, addr: u64) -> u64 {
    if addr < p.brk_start || addr > p.brk_start + BRK_LIMIT {
        return p.brk;
    }
    let (Some(old_end), Some(new_end)) = (page_ceil(p.brk), page_ceil(addr)) else {
        return p.brk;
    };
    if new_end > old_end {
        if !p.mem.is_free(old_end, new_end - old_end) || !within_as(p, new_end - old_end) {
            return p.brk;
        }
        let wb = p.mem.map_area(
            old_end,
            new_end,
            Prot::RW,
            false,
            Backing::Anonymous,
            Rc::from(&b"[heap]"[..]),
        );
        write_back(p, wb);
    } else if new_end < old_end {
        let wb = p.mem.unmap(new_end, old_end - new_end);
        write_back(p, wb);
    }
    p.brk = addr;
    addr
}

/// `mmap(addr, len, prot, flags, fd, offset)`.
pub(crate) fn mmap(
    p: &mut Process,
    addr: u64,
    len: u64,
    prot: u64,
    flags: u64,
    fd: i32,
    offset: u64,
) -> i64 {
    let Some(map_len) = page_ceil(len).filter(|&l| l > 0) else {
        return EINVAL;
    };
    if !offset.is_multiple_of(PAGE_SIZE) || prot & !7 != 0 {
        return EINVAL;
    }
    let shared = match flags & 3 {
        MAP_SHARED | MAP_SHARED_VALIDATE => true,
        MAP_PRIVATE => false,
        _ => return EINVAL,
    };
    let prot = Prot(prot as u8);
    let (backing, name) = if flags & MAP_ANONYMOUS != 0 {
        (Backing::Anonymous, Rc::from(&b""[..]))
    } else {
        match files::mmap_source(p, fd) {
            Ok(MmapSource::Zero) => (Backing::Anonymous, Rc::from(&b"/dev/zero"[..])),
            Ok(MmapSource::File {
                ino,
                data,
                writable,
            }) => {
                if shared && prot.0 & Prot::WRITE != 0 && !writable {
                    return EACCES;
                }
                let name: Rc<[u8]> = Rc::from(p.fs.path_of_node(ino));
                (Backing::File { ino, data, offset }, name)
            }
            Err(e) => return e,
        }
    };

    if !within_as(p, map_len) {
        return ENOMEM;
    }
    let fixed = flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0;
    let start = if fixed {
        if !addr.is_multiple_of(PAGE_SIZE) {
            return EINVAL;
        }
        if addr.checked_add(map_len).is_none_or(|end| end > STACK_TOP) {
            return ENOMEM;
        }
        if flags & MAP_FIXED == 0 && !p.mem.is_free(addr, map_len) {
            return EEXIST;
        }
        addr
    } else {
        let hint = page_floor(addr);
        let (floor, below) = mmap_range(p);
        if hint >= MMAP_MIN
            && hint
                .checked_add(map_len)
                .is_some_and(|end| end <= STACK_TOP - STACK_SIZE)
            && p.mem.is_free(hint, map_len)
        {
            hint
        } else {
            match p.mem.find_free(map_len, floor, below) {
                Some(start) => start,
                None => return ENOMEM,
            }
        }
    };
    let exec_replaced = p.mem.has_exec(start, map_len);
    let wb = p
        .mem
        .map_area(start, start + map_len, prot, shared, backing, name);
    write_back(p, wb);
    if exec_replaced {
        p.invalidate_code(start, start + map_len);
    }
    start as i64
}

/// `munmap(addr, len)`.
pub(crate) fn munmap(p: &mut Process, addr: u64, len: u64) -> i64 {
    if !addr.is_multiple_of(PAGE_SIZE) || len == 0 {
        return EINVAL;
    }
    let exec = p.mem.has_exec(addr, len);
    let wb = p.mem.unmap(addr, len);
    write_back(p, wb);
    if exec {
        p.invalidate_code(addr, addr.saturating_add(len));
    }
    0
}

/// `mprotect(addr, len, prot)`.
pub(crate) fn mprotect(p: &mut Process, addr: u64, len: u64, prot: u64) -> i64 {
    if !addr.is_multiple_of(PAGE_SIZE) || prot & !(7 | PROT_GROWS) != 0 {
        return EINVAL;
    }
    if len == 0 {
        return 0;
    }
    let exec = p.mem.has_exec(addr, len);
    match p.mem.protect(addr, len, Prot(prot as u8 & 7)) {
        Ok(()) => {
            if exec {
                p.invalidate_code(addr, addr.saturating_add(len));
            }
            0
        }
        Err(()) => ENOMEM,
    }
}

/// `mremap(old, old_len, new_len, flags, new_addr)`.
pub(crate) fn mremap(
    p: &mut Process,
    old: u64,
    old_len: u64,
    new_len: u64,
    flags: u64,
    new_addr: u64,
) -> i64 {
    if !old.is_multiple_of(PAGE_SIZE) || flags & !(MREMAP_MAYMOVE | MREMAP_FIXED) != 0 {
        return EINVAL;
    }
    let (Some(old_len), Some(new_len)) = (page_ceil(old_len), page_ceil(new_len)) else {
        return EINVAL;
    };
    // `old_len == 0` duplicates a shared mapping: not supported.
    if new_len == 0 || old_len == 0 {
        return EINVAL;
    }
    let mode = if flags & MREMAP_FIXED != 0 {
        if flags & MREMAP_MAYMOVE == 0 || !new_addr.is_multiple_of(PAGE_SIZE) {
            return EINVAL;
        }
        Remap::Fixed(new_addr)
    } else if flags & MREMAP_MAYMOVE != 0 {
        let (floor, below) = mmap_range(p);
        Remap::MayMove { floor, below }
    } else {
        Remap::InPlace
    };
    if new_len > old_len && !within_as(p, new_len - old_len) {
        return ENOMEM;
    }
    let exec = p.mem.has_exec(old, old_len);
    let replaced = match mode {
        Remap::Fixed(at) => p.mem.has_exec(at, new_len),
        _ => false,
    };
    match p.mem.remap(old, old_len, new_len, mode) {
        Ok((at, wb)) => {
            write_back(p, wb);
            if exec {
                p.invalidate_code(old, old + old_len);
            }
            if exec || replaced {
                p.invalidate_code(at, at + new_len);
            }
            at as i64
        }
        Err(MremapError::Fault) => EFAULT,
        Err(MremapError::NoMemory) => ENOMEM,
        Err(MremapError::Invalid) => EINVAL,
    }
}

/// `msync(addr, len, flags)`: writes shared file pages back to their files.
pub(crate) fn msync(p: &mut Process, addr: u64, len: u64) -> i64 {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return EINVAL;
    }
    let Some(end) = addr.checked_add(len).and_then(page_ceil) else {
        return ENOMEM;
    };
    if !p.mem.is_covered(addr, end) {
        return ENOMEM;
    }
    let wb = p.mem.dirty_shared(Some((addr, end)));
    write_back(p, wb);
    0
}

/// `madvise(addr, len, advice)`: only the advice that changes what memory
/// reads (`MADV_DONTNEED`, `MADV_FREE`) does anything.
pub(crate) fn madvise(p: &mut Process, addr: u64, len: u64, advice: u64) -> i64 {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return EINVAL;
    }
    if matches!(advice, MADV_DONTNEED | MADV_FREE) {
        p.mem.discard(addr, len);
    }
    0
}

/// Writes shared mapping pages back to their files. Bytes past the end of
/// a file are dropped: a mapping does not grow its file.
pub(crate) fn write_back(p: &mut Process, writebacks: Vec<Writeback>) {
    for wb in writebacks {
        p.fs.load_read(wb.ino);
        if let NodeKind::File(data) = &mut p.fs.node_mut(wb.ino).kind {
            let Ok(at) = usize::try_from(wb.offset) else {
                continue;
            };
            if at < data.len() {
                let n = (data.len() - at).min(wb.data.len());
                if data[at..at + n] != wb.data[..n] {
                    Rc::make_mut(data)[at..at + n].copy_from_slice(&wb.data[..n]);
                }
            }
        }
    }
}
