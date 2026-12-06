//! Moving data between descriptors in the kernel: `sendfile`,
//! `copy_file_range`, `splice` and `tee`.
//!
//! They work as reads and writes would, without the copy through guest
//! memory: a pipe or socket on the writing side takes what fits now (the
//! call waits only when nothing fits), and offsets given by pointer are
//! read and updated in place of the file positions, as on Linux.

use crate::errno::*;
use crate::fd::{O_APPEND, O_NONBLOCK, Target};
use crate::files::{PIPE_FULL, pipe_read, pipe_write};
use crate::fs::NodeKind;
use crate::host::Host;
use crate::process::Process;
use crate::syscall::{BlockReason, SyscallResult, read_guest, write_or_fault};

/// Most bytes one call moves.
const CHUNK: u64 = 1 << 20;

fn wait(nonblock: bool) -> SyscallResult {
    if nonblock {
        SyscallResult::Return(EAGAIN)
    } else {
        SyscallResult::Block(BlockReason::Retry)
    }
}

/// An offset passed by pointer (`NULL`: use the file position).
fn read_offset(p: &mut Process, addr: u64) -> Result<Option<u64>, i64> {
    if addr == 0 {
        return Ok(None);
    }
    let b = read_guest(p, addr, 8)?;
    let off = i64::from_le_bytes(b.try_into().unwrap());
    if off < 0 {
        return Err(EINVAL);
    }
    Ok(Some(off as u64))
}

/// Bytes of a regular file `fd` from `at` (or its position, which then
/// advances), at most `max`. `EINVAL` for anything but a file.
fn read_file(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    at: Option<u64>,
    max: u64,
) -> Result<Vec<u8>, i64> {
    let d = p.fds.get(fd).ok_or(EBADF)?;
    let ino = match d.borrow().target {
        Target::Node(ino) => ino,
        _ => return Err(EINVAL),
    };
    if !d.borrow().readable() {
        return Err(EBADF);
    }
    if matches!(p.fs.node(ino).kind, NodeKind::Stored { .. }) {
        p.fs.read_in(ino, host)?;
    }
    let NodeKind::File(data) = &p.fs.node(ino).kind else {
        return Err(EINVAL);
    };
    let mut d = d.borrow_mut();
    let from = at.unwrap_or(d.offset).min(data.len() as u64) as usize;
    let to = (from as u64 + max.min(CHUNK)).min(data.len() as u64) as usize;
    let out = data[from..to].to_vec();
    if at.is_none() {
        d.offset = to as u64;
    }
    Ok(out)
}

/// Writes what fits of `data` to `fd` now: a pipe or socket takes what
/// it has room for; when nothing fits, waits (or `EAGAIN`).
fn write_partial(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    data: &[u8],
    at: Option<u64>,
) -> Result<i64, SyscallResult> {
    let d = p.fds.get(fd).ok_or(EBADF)?;
    if !d.borrow().writable() {
        return Err(EBADF.into());
    }
    let nonblock = d.borrow().flags & O_NONBLOCK != 0;
    let target = d.borrow().target.clone();
    drop(d);
    let r = match target {
        Target::Pipe(end) => pipe_write(p, &end, data, true, true),
        Target::Socket(s) => crate::socket::write(p, host, &s, data, true),
        _ => crate::files::write_to(p, host, fd, data, at),
    };
    match r {
        EAGAIN | PIPE_FULL => Err(wait(nonblock)),
        r => Ok(r),
    }
}

/// `sendfile(out, in, offset, count)`: from a file to anything.
pub(crate) fn sendfile(
    p: &mut Process,
    host: &mut dyn Host,
    out: i32,
    input: i32,
    offset: u64,
    count: u64,
) -> Result<i64, SyscallResult> {
    let in_ok = p.fds.get(input).is_some_and(|d| d.borrow().readable());
    let out_d = p.fds.get(out);
    if !in_ok || !out_d.as_ref().is_some_and(|d| d.borrow().writable()) {
        return Ok(EBADF);
    }
    if out_d.is_some_and(|d| d.borrow().flags & O_APPEND != 0) {
        return Ok(EINVAL);
    }
    let at = read_offset(p, offset)?;
    // Read without moving the position: it moves by what is written.
    let pos = match at {
        Some(at) => at,
        None => match p.fds.get(input).map(|d| d.borrow().offset) {
            Some(pos) => pos,
            None => return Ok(EBADF),
        },
    };
    let data = read_file(p, host, input, Some(pos), count)?;
    if data.is_empty() {
        return Ok(0);
    }
    let n = write_partial(p, host, out, &data, None)?;
    if n > 0 {
        let new = pos + n as u64;
        match at {
            Some(_) => {
                if write_or_fault(p, offset, &(new as i64).to_le_bytes(), 0) != 0 {
                    return Ok(EFAULT);
                }
            }
            None => {
                if let Some(d) = p.fds.get(input) {
                    d.borrow_mut().offset = new;
                }
            }
        }
    }
    Ok(n)
}

/// `copy_file_range(in, off_in, out, off_out, len, flags)`: between two
/// regular files.
pub(crate) fn copy_file_range(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    let (input, off_in, out, off_out, len, flags) =
        (a[0] as i32, a[1], a[2] as i32, a[3], a[4], a[5]);
    if flags != 0 {
        return Ok(EINVAL);
    }
    let (Some(din), Some(dout)) = (p.fds.get(input), p.fds.get(out)) else {
        return Ok(EBADF);
    };
    if !din.borrow().readable() || !dout.borrow().writable() || dout.borrow().flags & O_APPEND != 0
    {
        return Ok(EBADF);
    }
    let (Target::Node(ino_in), Target::Node(ino_out)) =
        (din.borrow().target.clone(), dout.borrow().target.clone())
    else {
        return Ok(EINVAL);
    };
    let file = |p: &Process, ino| {
        matches!(
            p.fs.node(ino).kind,
            NodeKind::File(_) | NodeKind::Stored { .. }
        )
    };
    if !file(p, ino_in) || !file(p, ino_out) {
        return Ok(EINVAL);
    }
    let at_in = read_offset(p, off_in)?;
    let at_out = read_offset(p, off_out)?;
    let from = at_in.unwrap_or(din.borrow().offset);
    let to = at_out.unwrap_or(dout.borrow().offset);
    if ino_in == ino_out && from < to + len && to < from + len {
        return Ok(EINVAL);
    }
    let data = read_file(p, host, input, Some(from), len)?;
    if data.is_empty() {
        return Ok(0);
    }
    let n = crate::files::write_to(p, host, out, &data, Some(to));
    if n < 0 {
        return Ok(n);
    }
    for (ptr, at, d, base) in [(off_in, at_in, &din, from), (off_out, at_out, &dout, to)] {
        let new = base + n as u64;
        if at.is_some() {
            if write_or_fault(p, ptr, &(new as i64).to_le_bytes(), 0) != 0 {
                return Ok(EFAULT);
            }
        } else {
            d.borrow_mut().offset = new;
        }
    }
    Ok(n)
}

/// `splice(in, off_in, out, off_out, len, flags)`: one side a pipe.
pub(crate) fn splice(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    const SPLICE_F_NONBLOCK: u64 = 2;
    let (input, off_in, out, off_out, len, flags) =
        (a[0] as i32, a[1], a[2] as i32, a[3], a[4], a[5]);
    let (Some(din), Some(dout)) = (p.fds.get(input), p.fds.get(out)) else {
        return Ok(EBADF);
    };
    if !din.borrow().readable() || !dout.borrow().writable() {
        return Ok(EBADF);
    }
    let pipe_in = match &din.borrow().target {
        Target::Pipe(end) if !end.write => Some(std::rc::Rc::clone(end)),
        _ => None,
    };
    let pipe_out = match &dout.borrow().target {
        Target::Pipe(end) if end.write => Some(std::rc::Rc::clone(end)),
        _ => None,
    };
    if pipe_in.is_none() && pipe_out.is_none() {
        return Ok(EINVAL);
    }
    if (pipe_in.is_some() && off_in != 0) || (pipe_out.is_some() && off_out != 0) {
        return Ok(ESPIPE);
    }
    let len = len.min(CHUNK) as usize;
    if let Some(src) = pipe_in {
        let nonblock = flags & SPLICE_F_NONBLOCK != 0 || din.borrow().flags & O_NONBLOCK != 0;
        let data = pipe_read(&src, len, nonblock, true)?;
        if data.is_empty() {
            return Ok(0);
        }
        let at = read_offset(p, off_out)?;
        let n = write_partial(p, host, out, &data, at)?;
        if n > 0 {
            pipe_read(&src, n as usize, true, false)?;
            if let Some(at) = at
                && write_or_fault(p, off_out, &((at + n as u64) as i64).to_le_bytes(), 0) != 0
            {
                return Ok(EFAULT);
            }
        }
        return Ok(n);
    }
    // Into a pipe, from a file (or anything readable).
    let dst = pipe_out.expect("one side is a pipe");
    let nonblock = flags & SPLICE_F_NONBLOCK != 0 || dout.borrow().flags & O_NONBLOCK != 0;
    let room = {
        let b = dst.buffer.borrow();
        if b.readers == 0 {
            drop(b);
            return Ok(pipe_write(p, &dst, b"", true, true).min(EPIPE));
        }
        crate::pipe::CAPACITY - b.data.len()
    };
    if room == 0 {
        return Err(wait(nonblock));
    }
    let at = read_offset(p, off_in)?;
    let data = match din.borrow().target {
        Target::Node(_) => None,
        _ => Some(()),
    };
    let data = match data {
        None => read_file(p, host, input, at, room.min(len) as u64)?,
        Some(()) => crate::files::read_from(p, host, input, room.min(len))?,
    };
    if data.is_empty() {
        return Ok(0);
    }
    let n = pipe_write(p, &dst, &data, true, true);
    if let Some(at) = at
        && n > 0
        && write_or_fault(p, off_in, &((at + n as u64) as i64).to_le_bytes(), 0) != 0
    {
        return Ok(EFAULT);
    }
    Ok(n)
}

/// `tee(in, out, len, flags)`: copies from one pipe to another, leaving
/// the bytes in the first.
pub(crate) fn tee(
    p: &mut Process,
    input: i32,
    out: i32,
    len: u64,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let (Some(din), Some(dout)) = (p.fds.get(input), p.fds.get(out)) else {
        return Ok(EBADF);
    };
    let src = match &din.borrow().target {
        Target::Pipe(end) if !end.write => std::rc::Rc::clone(end),
        _ => return Ok(EINVAL),
    };
    let dst = match &dout.borrow().target {
        Target::Pipe(end) if end.write => std::rc::Rc::clone(end),
        _ => return Ok(EINVAL),
    };
    let nonblock = flags & 2 != 0;
    let data = pipe_read(&src, len.min(CHUNK) as usize, nonblock, true)?;
    if data.is_empty() {
        return Ok(0);
    }
    match pipe_write(p, &dst, &data, true, true) {
        EAGAIN => Err(wait(nonblock)),
        n => Ok(n),
    }
}
