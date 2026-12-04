//! Sockets: for now only connected pairs of Unix stream sockets
//! (`socketpair`), which event loops use to wake themselves (Python's
//! `asyncio`, libuv). Each socket reads from one pipe buffer and writes to
//! the other. Other sockets (`socket`, `bind`, `connect`…) are not
//! supported yet and fail with `ENOSYS`.

use std::cell::RefCell;
use std::rc::Rc;

use opencpu_interp::Memory;

use crate::errno::*;
use crate::fd::{Description, O_CLOEXEC, O_NONBLOCK, Target};
use crate::files::{pipe_read, pipe_write};
use crate::pipe;
use crate::process::Process;
use crate::syscall::{SyscallResult, read_guest, write_if_nonnull, write_or_fault};

const AF_UNIX: u64 = 1;
const SOCK_STREAM: u64 = 1;
const SOCK_TYPE_MASK: u64 = 0xf;
const SOCK_NONBLOCK: u64 = O_NONBLOCK as u64;
const SOCK_CLOEXEC: u64 = O_CLOEXEC as u64;

const MSG_PEEK: u64 = 0x2;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;

const SOL_SOCKET: u64 = 1;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_DOMAIN: u64 = 39;
const SO_ACCEPTCONN: u64 = 30;

const ENOTSOCK: i64 = -88;
const ENOPROTOOPT: i64 = -92;
const EOPNOTSUPP: i64 = -95;
const EAFNOSUPPORT: i64 = -97;
const ENOTCONN: i64 = -107;

/// One end of a connected Unix stream socket pair. Shutting a direction
/// down drops its pipe end, which the peer sees as end of file (or
/// `EPIPE`).
#[derive(Debug)]
pub(crate) struct UnixStream {
    pub rx: Option<pipe::End>,
    pub tx: Option<pipe::End>,
}

/// `socketpair(domain, type, protocol, sv)`.
pub(crate) fn socketpair(p: &mut Process, domain: u64, kind: u64, sv: u64) -> i64 {
    if domain != AF_UNIX {
        return EAFNOSUPPORT;
    }
    if kind & !(SOCK_TYPE_MASK | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return EINVAL;
    }
    if kind & SOCK_TYPE_MASK != SOCK_STREAM {
        return EOPNOTSUPP;
    }
    let (a_rx, b_tx) = pipe::new();
    let (b_rx, a_tx) = pipe::new();
    let status = (kind & SOCK_NONBLOCK) as u32 | 2; // O_RDWR
    let cloexec = kind & SOCK_CLOEXEC != 0;
    let socket = |rx, tx| {
        let s = UnixStream {
            rx: Some(rx),
            tx: Some(tx),
        };
        Rc::new(RefCell::new(Description::new(
            Target::Socket(Rc::new(RefCell::new(s))),
            status,
        )))
    };
    let Some(a) = p.fds.alloc(socket(a_rx, a_tx), cloexec, 0) else {
        return EMFILE;
    };
    let Some(b) = p.fds.alloc(socket(b_rx, b_tx), cloexec, 0) else {
        p.fds.close(a);
        return EMFILE;
    };
    let pair = [a.to_le_bytes(), b.to_le_bytes()].concat();
    if p.mem.write(sv, &pair).is_err() {
        p.fds.close(a);
        p.fds.close(b);
        return EFAULT;
    }
    0
}

/// The socket `fd` refers to, and whether it is non-blocking.
fn socket_of(p: &Process, fd: i32) -> Result<(Rc<RefCell<UnixStream>>, bool), i64> {
    let description = p.fds.get(fd).ok_or(EBADF)?;
    let d = description.borrow();
    match &d.target {
        Target::Socket(s) => Ok((Rc::clone(s), d.flags & O_NONBLOCK != 0)),
        _ => Err(ENOTSOCK),
    }
}

/// `sendto(fd, buf, len, flags, addr, addrlen)` on a connected socket (the
/// address is ignored).
pub(crate) fn sendto(
    p: &mut Process,
    fd: i32,
    buf: u64,
    len: u64,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    let data = read_guest(p, buf, len)?;
    let s = s.borrow();
    let Some(tx) = &s.tx else {
        return Ok(EPIPE);
    };
    let done = p.write_progress.min(data.len());
    let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
    match pipe_write(p, tx, &data[done..], nonblock, flags & MSG_NOSIGNAL == 0) {
        crate::files::PIPE_FULL => Err(SyscallResult::Block(crate::syscall::BlockReason::Retry)),
        n => {
            p.write_progress = 0;
            Ok(if n < 0 && done > 0 {
                done as i64
            } else if n < 0 {
                n
            } else {
                done as i64 + n
            })
        }
    }
}

/// `recvfrom(fd, buf, len, flags, addr, addrlen)`: the peer of a
/// `socketpair` has no address (only its family).
pub(crate) fn recvfrom(
    p: &mut Process,
    fd: i32,
    buf: u64,
    len: u64,
    flags: u64,
    addr: u64,
    addrlen: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
    let data = match &s.borrow().rx {
        Some(rx) => pipe_read(
            rx,
            (len as usize).min(1 << 20),
            nonblock,
            flags & MSG_PEEK != 0,
        )?,
        None => Vec::new(),
    };
    if addr != 0 && addrlen != 0 {
        let _ = p.mem.write(addr, &1u16.to_le_bytes());
        let _ = p.mem.write(addrlen, &2u32.to_le_bytes());
    }
    Ok(write_or_fault(p, buf, &data, data.len() as i64))
}

/// `shutdown(fd, how)`: `SHUT_RD`, `SHUT_WR` or `SHUT_RDWR`.
pub(crate) fn shutdown(p: &mut Process, fd: i32, how: u64) -> i64 {
    let s = match socket_of(p, fd) {
        Ok((s, _)) => s,
        Err(e) => return e,
    };
    let mut s = s.borrow_mut();
    match how {
        0 => s.rx = None,
        1 => s.tx = None,
        2 => {
            s.rx = None;
            s.tx = None;
        }
        _ => return EINVAL,
    }
    0
}

/// `getsockopt(fd, level, name, value, len)`: the few `SOL_SOCKET` options
/// a pair has.
pub(crate) fn getsockopt(
    p: &mut Process,
    fd: i32,
    level: u64,
    name: u64,
    value: u64,
    len: u64,
) -> i64 {
    if let Err(e) = socket_of(p, fd) {
        return e;
    }
    let v: u32 = match (level, name) {
        (SOL_SOCKET, SO_TYPE) => SOCK_STREAM as u32,
        (SOL_SOCKET, SO_ERROR | SO_ACCEPTCONN) => 0,
        (SOL_SOCKET, SO_DOMAIN) => AF_UNIX as u32,
        _ => return ENOPROTOOPT,
    };
    if write_or_fault(p, value, &v.to_le_bytes(), 0) != 0 {
        return EFAULT;
    }
    write_if_nonnull(p, len, &4u32.to_le_bytes())
}

/// `setsockopt`: accepted and ignored for socket-level options (buffer
/// sizes, timeouts), which do not change how a pair behaves here.
pub(crate) fn setsockopt(p: &mut Process, fd: i32, level: u64) -> i64 {
    match socket_of(p, fd) {
        Err(e) => e,
        Ok(_) if level == SOL_SOCKET => 0,
        Ok(_) => ENOPROTOOPT,
    }
}

/// `getsockname`/`getpeername`: an unnamed Unix socket (just the family).
pub(crate) fn sockname(p: &mut Process, fd: i32, addr: u64, addrlen: u64, peer: bool) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if peer
        && s.borrow()
            .tx
            .as_ref()
            .is_none_or(|tx| tx.buffer.borrow().readers == 0)
    {
        return ENOTCONN;
    }
    if write_or_fault(p, addr, &1u16.to_le_bytes(), 0) != 0 {
        return EFAULT;
    }
    write_or_fault(p, addrlen, &2u32.to_le_bytes(), 0)
}
