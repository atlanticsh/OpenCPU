//! System calls on files, directories and file descriptors.
//!
//! Paths are resolved in the process's in-memory [`Fs`](crate::fs::Fs),
//! relative to its working directory or to a directory descriptor
//! (`*at` calls). Descriptors 0, 1 and 2 start on the host's standard
//! streams; when those are a terminal, reads go through the line
//! discipline and writes through its output processing.

use std::cell::RefCell;
use std::rc::Rc;

use opencpu_interp::Memory;

use crate::errno::*;
use crate::events;
use crate::fd::*;
use crate::fs::{
    Device, Ino, MAY_EXEC, MAY_READ, MAY_WRITE, NodeKind, PATH_MAX, S_IFCHR, S_ISGID, S_ISUID,
    S_ISVTX, Timespec,
};
use crate::host::{Host, WOULD_BLOCK};
use crate::inotify::{self as ino_events, notify};
use crate::pipe;
use crate::process::{Pid, Process};
use crate::signal::{self, SI_USER, SIGPIPE, SigInfo};
use crate::syscall::{BlockReason, SyscallResult, nr, read_guest, write_or_fault};
use crate::tty::TERMIOS_SIZE;

const AT_FDCWD: i32 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_SYMLINK_FOLLOW: u64 = 0x400;
const AT_EMPTY_PATH: u64 = 0x1000;
const RENAME_NOREPLACE: u64 = 1;

// ioctl requests.
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TCXONC: u64 = 0x540a;
const TCFLSH: u64 = 0x540b;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541b;
const FIONBIO: u64 = 0x5421;

// fcntl commands.
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_GETLK: u64 = 5;
const F_SETLK: u64 = 6;
const F_SETLKW: u64 = 7;
const F_DUPFD_CLOEXEC: u64 = 1030;
const FD_CLOEXEC: u64 = 1;

const ENXIO: i64 = -6;
/// `write_fd`'s answer when a pipe is full and the write must wait.
pub(crate) const PIPE_FULL: i64 = i64::MIN + 1;
/// `S_IFIFO`, reported for host streams that are not terminals (pipes).
const S_IFIFO: u32 = 0o010000;
const S_IFSOCK: u32 = 0o140000;

/// Handles the call if it is about files; `None` otherwise.
pub(crate) fn dispatch(
    p: &mut Process,
    host: &mut dyn Host,
    number: u64,
    a: [u64; 6],
) -> Option<SyscallResult> {
    let fd = a[0] as i32;
    let r: Result<i64, SyscallResult> = match number {
        nr::READ => read(p, host, fd, a[1], a[2], None),
        nr::WRITE => write(p, host, fd, a[1], a[2], None),
        nr::PREAD64 => read(p, host, fd, a[1], a[2], Some(a[3])),
        nr::PWRITE64 => write(p, host, fd, a[1], a[2], Some(a[3])),
        nr::READV | nr::WRITEV => vectored(p, host, number == nr::WRITEV, fd, a[1], a[2]),
        nr::PREADV | nr::PWRITEV => positioned(p, host, number == nr::PWRITEV, fd, a, 0),
        nr::PREADV2 | nr::PWRITEV2 => positioned(p, host, number == nr::PWRITEV2, fd, a, a[5]),
        nr::SENDFILE => crate::transfer::sendfile(p, host, a[0] as i32, a[1] as i32, a[2], a[3]),
        nr::COPY_FILE_RANGE => crate::transfer::copy_file_range(p, host, a),
        nr::SPLICE => crate::transfer::splice(p, host, a),
        nr::TEE => crate::transfer::tee(p, a[0] as i32, a[1] as i32, a[2], a[3]),
        nr::OPENAT => image_wait(openat(p, host, a[0] as i32, a[1], a[2] as u32, a[3] as u32)),
        nr::CLOSE => Ok(close_fd(p, fd)),
        nr::CLOSE_RANGE => {
            for open in p.fds.open_fds() {
                if (a[0]..=a[1]).contains(&(open as u64)) {
                    close_fd(p, open);
                }
            }
            Ok(0)
        }
        nr::PPOLL => events::ppoll(p, host, a[0], a[1], a[2], a[3]),
        nr::LSEEK => Ok(lseek(p, fd, a[1] as i64, a[2])),
        nr::GETDENTS64 => Ok(getdents64(p, fd, a[1], a[2])),
        // The request is an `unsigned int`: C libraries pass an `int`,
        // sign-extended.
        nr::IOCTL => match ioctl(p, host, fd, a[1] & 0xffff_ffff, a[2]) {
            crate::syscall::RESTART => Err(SyscallResult::Block(BlockReason::Retry)),
            r => Ok(r),
        },
        nr::FSTAT => Ok(match stat_fd(p, host, fd) {
            Ok(st) => write_or_fault(p, a[1], &st, 0),
            Err(e) => e,
        }),
        nr::NEWFSTATAT => Ok(match lookup_at(p, a[0] as i32, a[1], a[3]) {
            Ok(Some(ino)) => {
                let st = stat_node(p, ino);
                write_or_fault(p, a[2], &st, 0)
            }
            Ok(None) => match stat_fd(p, host, fd) {
                Ok(st) => write_or_fault(p, a[2], &st, 0),
                Err(e) => e,
            },
            Err(e) => e,
        }),
        nr::STATX => Ok(statx(p, host, a[0] as i32, a[1], a[2], a[4])),
        nr::FACCESSAT | nr::FACCESSAT2 => {
            let flags = if number == nr::FACCESSAT2 { a[3] } else { 0 };
            Ok(faccessat(p, a[0] as i32, a[1], a[2], flags))
        }
        nr::MKDIRAT => Ok(match parent_at(p, a[0] as i32, a[1]) {
            Ok((dir, name)) => match may_create(p, dir) {
                Ok(()) => {
                    let perm = a[2] as u32 & 0o1777 & !p.umask;
                    match p.fs.mkdir(dir, &name, perm) {
                        Ok(ino) => {
                            ino_created(p, dir, &name, ino);
                            0
                        }
                        Err(e) => e,
                    }
                }
                Err(e) => e,
            },
            Err(e) => e,
        }),
        nr::UNLINKAT => Ok(match parent_at(p, a[0] as i32, a[1]) {
            Ok((dir, name)) => unlink(p, dir, &name, a[2] & AT_REMOVEDIR != 0),
            Err(e) => e,
        }),
        nr::RENAMEAT | nr::RENAMEAT2 => {
            let flags = if number == nr::RENAMEAT2 { a[4] } else { 0 };
            Ok(rename(p, a[0] as i32, a[1], a[2] as i32, a[3], flags))
        }
        nr::SYMLINKAT => Ok(symlinkat(p, a[0], a[1] as i32, a[2])),
        nr::LINKAT => Ok(linkat(p, a[0] as i32, a[1], a[2] as i32, a[3], a[4])),
        nr::READLINKAT => Ok(readlinkat(p, a[0] as i32, a[1], a[2], a[3])),
        nr::CHDIR => Ok(match lookup_at(p, AT_FDCWD, a[0], 0) {
            Ok(Some(ino)) if p.fs.node(ino).is_dir() => match may(p, ino, MAY_EXEC) {
                Ok(()) => {
                    p.cwd = ino;
                    0
                }
                Err(e) => e,
            },
            Ok(_) => ENOTDIR,
            Err(e) => e,
        }),
        nr::FCHDIR => Ok(match node_of(p, fd) {
            Ok(ino) if p.fs.node(ino).is_dir() => match may(p, ino, MAY_EXEC) {
                Ok(()) => {
                    p.cwd = ino;
                    0
                }
                Err(e) => e,
            },
            Ok(_) => ENOTDIR,
            Err(e) => e,
        }),
        nr::GETCWD => {
            let mut path = p.fs.path_of(p.cwd);
            path.push(0);
            Ok(if path.len() as u64 > a[1] {
                ERANGE
            } else {
                write_or_fault(p, a[0], &path, path.len() as i64)
            })
        }
        nr::FCHMOD => Ok(match node_of(p, fd) {
            Ok(ino) => set_perm(p, ino, a[1] as u32),
            Err(e) => e,
        }),
        nr::FCHMODAT => Ok(match lookup_at(p, a[0] as i32, a[1], 0) {
            Ok(Some(ino)) => set_perm(p, ino, a[2] as u32),
            Ok(None) => EBADF,
            Err(e) => e,
        }),
        nr::FCHOWN => Ok(match node_of(p, fd) {
            Ok(ino) => set_owner(p, ino, a[1], a[2]),
            Err(e) => e,
        }),
        nr::FCHOWNAT => Ok(match lookup_at(p, a[0] as i32, a[1], a[4]) {
            Ok(Some(ino)) => set_owner(p, ino, a[2], a[3]),
            Ok(None) => EBADF,
            Err(e) => e,
        }),
        nr::UTIMENSAT => Ok(utimensat(p, a[0] as i32, a[1], a[2], a[3])),
        nr::TRUNCATE => image_wait(match lookup_at(p, AT_FDCWD, a[0], 0) {
            Ok(Some(ino)) if p.fs.node(ino).is_dir() => EISDIR,
            Ok(Some(ino)) => match may(p, ino, MAY_WRITE) {
                Ok(()) => truncate_path(p, host, ino, a[1]),
                Err(e) => e,
            },
            Ok(None) => EBADF,
            Err(e) => e,
        }),
        nr::FTRUNCATE => Ok(match p.fds.get(fd) {
            Some(d) if !d.borrow().writable() => EINVAL,
            Some(_) => match node_of(p, fd) {
                Ok(ino) => truncate(p, ino, a[1]),
                Err(_) => EINVAL,
            },
            None => EBADF,
        }),
        nr::FALLOCATE => Ok(fallocate(p, fd, a[1], a[2] as i64, a[3] as i64)),
        nr::FLOCK => flock(p, fd, a[1]),
        nr::FCNTL => fcntl(p, fd, a[1], a[2]),
        nr::DUP => Ok(match p.fds.get(fd) {
            Some(d) => p.fds.alloc(d, false, 0).map_or(EMFILE, i64::from),
            None => EBADF,
        }),
        nr::DUP3 => {
            let new = a[1] as i32;
            Ok(match p.fds.get(fd) {
                _ if fd == new => EINVAL,
                Some(_) if a[2] as u32 & !O_CLOEXEC != 0 => EINVAL,
                Some(d) => {
                    let cloexec = a[2] as u32 & O_CLOEXEC != 0;
                    if p.fds.get(new).is_some() {
                        close_fd(p, new);
                    }
                    if p.fds.put(new, d, cloexec) {
                        i64::from(new)
                    } else {
                        EBADF
                    }
                }
                None => EBADF,
            })
        }
        nr::UMASK => {
            let old = p.umask;
            p.umask = a[0] as u32 & 0o777;
            Ok(i64::from(old))
        }
        nr::SYNC | nr::FSYNC | nr::FDATASYNC => Ok(0),
        nr::PIPE2 => Ok(pipe2(p, a[0], a[1] as u32)),
        nr::STATFS => Ok(match lookup_at(p, AT_FDCWD, a[0], 0) {
            Ok(Some(ino)) => {
                let st = statfs(p, Some(ino), &Target::Node(ino));
                write_or_fault(p, a[1], &st, 0)
            }
            Ok(None) => EBADF,
            Err(e) => e,
        }),
        nr::FSTATFS => Ok(match p.fds.get(fd) {
            Some(d) => {
                let target = d.borrow().target.clone();
                let tty = matches!(target, Target::Host(n) if host.is_tty(n));
                let ino = match target {
                    Target::Node(ino) => Some(ino),
                    _ => None,
                };
                let st = if tty {
                    statfs_of(0x1cd1)
                } else {
                    statfs(p, ino, &target)
                };
                write_or_fault(p, a[1], &st, 0)
            }
            None => EBADF,
        }),
        _ => return None,
    };
    Some(match r {
        Ok(v) => SyscallResult::Return(v),
        Err(stop) => stop,
    })
}

/// A guest path argument.
fn guest_path(p: &Process, addr: u64) -> Result<Vec<u8>, i64> {
    if addr == 0 {
        return Err(EFAULT);
    }
    p.mem.read_cstr(addr, PATH_MAX).map_err(|_| EFAULT)
}

/// The directory a relative path starts from: the working directory for
/// `AT_FDCWD`, otherwise the directory open on `dirfd`.
fn start_dir(p: &Process, dirfd: i32) -> Result<Ino, i64> {
    if dirfd == AT_FDCWD {
        return Ok(p.cwd);
    }
    let ino = node_of(p, dirfd)?;
    if p.fs.node(ino).is_dir() {
        Ok(ino)
    } else {
        Err(ENOTDIR)
    }
}

/// The inode of an open descriptor; `EBADF` if it has none (host streams).
fn node_of(p: &Process, fd: i32) -> Result<Ino, i64> {
    match p.fds.get(fd).ok_or(EBADF)?.borrow().target {
        Target::Node(ino) => Ok(ino),
        _ => Err(EBADF),
    }
}

/// Resolves `dirfd` + the path at `path_addr`. `Ok(None)` means
/// `AT_EMPTY_PATH` with an empty path on a descriptor without an inode (the
/// caller then works on the descriptor itself).
fn lookup_at(p: &Process, dirfd: i32, path_addr: u64, flags: u64) -> Result<Option<Ino>, i64> {
    let path = guest_path(p, path_addr)?;
    if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return Err(ENOENT);
        }
        if dirfd == AT_FDCWD {
            return Ok(Some(p.cwd));
        }
        return match p.fds.get(dirfd).ok_or(EBADF)?.borrow().target {
            Target::Node(ino) => Ok(Some(ino)),
            _ => Ok(None),
        };
    }
    let start = start_dir(p, dirfd)?;
    let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
    p.fs.lookup(start, &path, follow).map(Some)
}

/// The directory and name a creating or removing call works on.
fn parent_at(p: &Process, dirfd: i32, path_addr: u64) -> Result<(Ino, Vec<u8>), i64> {
    let path = guest_path(p, path_addr)?;
    let start = start_dir(p, dirfd)?;
    p.fs.lookup_parent(start, &path)
}

fn openat(
    p: &mut Process,
    host: &mut dyn Host,
    dirfd: i32,
    path_addr: u64,
    flags: u32,
    mode: u32,
) -> i64 {
    let path = match guest_path(p, path_addr) {
        Ok(path) => path,
        Err(e) => return e,
    };
    let start = match start_dir(p, dirfd) {
        Ok(dir) => dir,
        Err(e) => return e,
    };
    let follow = flags & O_NOFOLLOW == 0;
    let access = flags & O_ACCMODE;
    let mut created = false;
    let ino = match p.fs.lookup(start, &path, follow) {
        Ok(ino) => {
            if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
                return EEXIST;
            }
            ino
        }
        Err(ENOENT) if flags & O_CREAT != 0 => {
            let (dir, name) = match p.fs.lookup_parent(start, &path) {
                Ok(found) => found,
                Err(e) => return e,
            };
            if path.ends_with(b"/") {
                return EISDIR;
            }
            if let Err(e) = may_create(p, dir) {
                return e;
            }
            let perm = mode & 0o7777 & !p.umask;
            match p.fs.create(dir, &name, NodeKind::File(Rc::default()), perm) {
                Ok(ino) => {
                    ino_created(p, dir, &name, ino);
                    created = true;
                    ino
                }
                Err(e) => return e,
            }
        }
        Err(e) => return e,
    };
    // The permission bits, checked against the access asked for (a file
    // just created may be opened however it was asked).
    if flags & O_PATH == 0 && !created {
        let mut mask = match access {
            0 => MAY_READ,
            O_WRONLY => MAY_WRITE,
            _ => MAY_READ | MAY_WRITE,
        };
        if flags & O_TRUNC != 0 {
            mask |= MAY_WRITE;
        }
        if let Err(e) = may(p, ino, mask) {
            return e;
        }
    }
    // A file of /proc shows what it describes as it is now.
    let ino = match crate::procfs::contents(p, host, ino) {
        Some(Ok(text)) => {
            let who = std::mem::take(&mut p.fs.who);
            let fresh = p.fs.create_unnamed(NodeKind::File(Rc::new(text)), 0o444);
            p.fs.who = who;
            fresh
        }
        Some(Err(e)) => return e,
        None => ino,
    };
    // A file still in the image is read now (unless emptied anyway): the
    // descriptor then sees ordinary contents.
    if flags & O_PATH == 0
        && matches!(p.fs.node(ino).kind, NodeKind::Stored { .. })
        && !(flags & O_TRUNC != 0 && access != 0)
        && let Err(e) = p.fs.read_in(ino, host)
    {
        return e;
    }

    let mut target = Target::Node(ino);
    if flags & O_PATH == 0 {
        let kind = p.fs.node(ino).kind.clone();
        match kind {
            NodeKind::Symlink(_) => return ELOOP, // O_NOFOLLOW on a link
            NodeKind::Dir { .. } if access != 0 || flags & O_TRUNC != 0 => return EISDIR,
            NodeKind::Dir { .. } => {}
            NodeKind::Device(Device::Tty) => match controlling_terminal(p, host) {
                Some(Terminal::Host) => target = Target::Host(1),
                Some(Terminal::Pty(pty)) => {
                    let (index, node) = {
                        let t = pty.borrow();
                        (t.index, t.node)
                    };
                    match crate::pty::open_slave(p, index, node) {
                        Ok(end) => target = Target::Pty(Rc::new(end)),
                        Err(e) => return e,
                    }
                }
                None => return ENXIO,
            },
            NodeKind::Device(Device::Ptmx) => match crate::pty::open_master(p, ino) {
                Ok(end) => target = Target::Pty(Rc::new(end)),
                Err(e) => return e,
            },
            NodeKind::Device(Device::PtySlave(n)) => match crate::pty::open_slave(p, n, ino) {
                Ok(end) => {
                    // A session leader without a terminal takes this one.
                    let free = end.pty.borrow().session.is_none();
                    if flags & O_NOCTTY == 0
                        && free
                        && p.sid == p.pid
                        && controlling_terminal(p, host).is_none()
                    {
                        let mut t = end.pty.borrow_mut();
                        t.session = Some(p.sid);
                        t.pgrp = p.pgid;
                    }
                    target = Target::Pty(Rc::new(end));
                }
                Err(e) => return e,
            },
            // A socket's path is for connect, not open.
            NodeKind::Socket => return ENXIO,
            _ if flags & O_DIRECTORY != 0 => return ENOTDIR,
            _ => {}
        }
        if flags & O_TRUNC != 0
            && access != 0
            && matches!(kind, NodeKind::File(_) | NodeKind::Stored { .. })
        {
            truncate(p, ino, 0);
        }
    } else if flags & O_DIRECTORY != 0 && !p.fs.node(ino).is_dir() {
        return ENOTDIR;
    }

    let mut description = Description::new(
        target,
        flags & !(O_CLOEXEC | O_CREAT | O_EXCL | O_TRUNC | O_NOCTTY),
    );
    if !p.inotify.is_empty()
        && let Ok((dir, name)) = p.fs.lookup_parent(start, &path)
    {
        description.name = Some((dir, name));
    }
    let name = description.name.clone();
    let description = Rc::new(RefCell::new(description));
    match p.fds.alloc(description, flags & O_CLOEXEC != 0, 0) {
        Some(fd) => {
            if flags & O_PATH == 0 {
                fs_event(p, ino, name.as_ref(), ino_events::IN_OPEN);
            }
            i64::from(fd)
        }
        None => EMFILE,
    }
}

/// Reads up to `len` bytes from `fd` into guest memory, at the description's
/// offset or at `at` (`pread64`).
fn read(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    buf: u64,
    len: u64,
    at: Option<u64>,
) -> Result<i64, SyscallResult> {
    let data = read_fd(p, host, fd, (len as usize).min(1 << 20), at)?;
    Ok(write_or_fault(p, buf, &data, data.len() as i64))
}

fn write(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    buf: u64,
    len: u64,
    at: Option<u64>,
) -> Result<i64, SyscallResult> {
    let data = read_guest(p, buf, len)?;
    write_all(p, host, fd, &data, at)
}

/// Writes all of `data`: a blocking write to a pipe waits for room as many
/// times as needed (the call is retried with `p.write_progress` bytes
/// already written).
fn write_all(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    data: &[u8],
    at: Option<u64>,
) -> Result<i64, SyscallResult> {
    let done = p.write_progress.min(data.len());
    match write_fd(p, host, fd, &data[done..], at) {
        PIPE_FULL => Err(SyscallResult::Block(BlockReason::Retry)),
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

/// `readv`/`writev`: an array of `iovcnt` `{ base, len }` pairs at `iov`.
fn vectored(
    p: &mut Process,
    host: &mut dyn Host,
    write: bool,
    fd: i32,
    iov: u64,
    iovcnt: u64,
) -> Result<i64, SyscallResult> {
    vectored_at(p, host, write, fd, iov, iovcnt, None)
}

/// `readv`/`writev` at the file position, or at offset `at`.
fn vectored_at(
    p: &mut Process,
    host: &mut dyn Host,
    write: bool,
    fd: i32,
    iov: u64,
    iovcnt: u64,
    at: Option<u64>,
) -> Result<i64, SyscallResult> {
    let mut iovecs = Vec::new();
    for i in 0..iovcnt.min(1024) {
        let pair = read_guest(p, iov + i * 16, 16)?;
        let base = u64::from_le_bytes(pair[..8].try_into().unwrap());
        let len = u64::from_le_bytes(pair[8..].try_into().unwrap());
        iovecs.push((base, len));
    }
    if write {
        let mut data = Vec::new();
        for &(base, len) in &iovecs {
            data.extend(read_guest(p, base, len)?);
        }
        return write_all(p, host, fd, &data, at);
    }
    let total: u64 = iovecs.iter().map(|&(_, len)| len).sum();
    let data = read_fd(p, host, fd, total.min(1 << 20) as usize, at)?;
    let mut done = 0;
    for &(base, len) in &iovecs {
        let n = (len as usize).min(data.len() - done);
        if p.mem.write(base, &data[done..done + n]).is_err() {
            return Ok(EFAULT);
        }
        done += n;
        if done == data.len() {
            break;
        }
    }
    Ok(data.len() as i64)
}

/// Reads up to `max` bytes from `fd`.
fn read_fd(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    max: usize,
    at: Option<u64>,
) -> Result<Vec<u8>, SyscallResult> {
    let description = p.fds.get(fd).ok_or(EBADF)?;
    let mut d = description.borrow_mut();
    if !d.readable() {
        return Err(EBADF.into());
    }
    match d.target {
        Target::Host(host_fd) => {
            if at.is_some() {
                return Err(ESPIPE.into());
            }
            let nonblock = d.flags & O_NONBLOCK != 0;
            drop(d);
            read_host(p, host, host_fd, max, nonblock)
        }
        _ if at.is_some() && !matches!(d.target, Target::Node(_)) => Err(ESPIPE.into()),
        Target::Pipe(ref end) => pipe_read(end, max, d.flags & O_NONBLOCK != 0, false),
        Target::Socket(ref s) => {
            let (s, nonblock) = (Rc::clone(s), d.flags & O_NONBLOCK != 0);
            drop(d);
            crate::socket::read(host, &s, max, nonblock)
        }
        Target::EventFd(ref e) => {
            events::eventfd_read(&mut e.borrow_mut(), max, d.flags & O_NONBLOCK != 0)
        }
        Target::TimerFd(ref t) => {
            let t = Rc::clone(t);
            let nonblock = d.flags & O_NONBLOCK != 0;
            drop(d);
            events::timerfd_read(p, host, &mut t.borrow_mut(), max, nonblock)
        }
        Target::SignalFd(ref s) => {
            let s = Rc::clone(s);
            let nonblock = d.flags & O_NONBLOCK != 0;
            drop(d);
            events::signalfd_read(p, &s.borrow(), max, nonblock)
        }
        Target::Epoll(_) => Err(EINVAL.into()),
        Target::Inotify(ref i) => {
            let (i, nonblock) = (Rc::clone(i), d.flags & O_NONBLOCK != 0);
            drop(d);
            crate::inotify::read(&i, max, nonblock)
        }
        Target::Pty(ref end) => {
            let (end, nonblock) = (Rc::clone(end), d.flags & O_NONBLOCK != 0);
            drop(d);
            pty_read(p, &end, max, nonblock)
        }
        Target::Node(ino) => {
            let offset = at.unwrap_or(d.offset);
            let data = match &p.fs.node(ino).kind {
                NodeKind::File(contents) => {
                    let from = (offset as usize).min(contents.len());
                    let to = (from + max).min(contents.len());
                    contents[from..to].to_vec()
                }
                NodeKind::Dir { .. } => return Err(EISDIR.into()),
                NodeKind::Symlink(_) => return Err(EBADF.into()),
                NodeKind::Device(Device::Null) => Vec::new(),
                NodeKind::Device(Device::Zero) => vec![0; max],
                NodeKind::Device(Device::Random) => {
                    let mut buf = vec![0; max.min(1 << 16)];
                    host.random(&mut buf);
                    buf
                }
                // Opened as a terminal: an `O_PATH` descriptor reads none.
                NodeKind::Device(Device::Tty | Device::Ptmx | Device::PtySlave(_)) => Vec::new(),
                NodeKind::Socket => return Err(ENXIO.into()),
                // Read in when opened: only an `O_PATH` descriptor sees one.
                NodeKind::Stored { .. } => return Err(EBADF.into()),
            };
            if at.is_none() && matches!(p.fs.node(ino).kind, NodeKind::File(_)) {
                d.offset += data.len() as u64;
            }
            let name = d.name.clone();
            drop(d);
            if !p.inotify.is_empty() {
                fs_event(p, ino, name.as_ref(), ino_events::IN_ACCESS);
            }
            Ok(data)
        }
    }
}

/// Reads one of the host's streams. On a terminal, raw keystrokes go
/// through the line discipline first.
fn read_host(
    p: &mut Process,
    host: &mut dyn Host,
    host_fd: i32,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    let would_block = if nonblock {
        SyscallResult::Return(EAGAIN)
    } else {
        SyscallResult::Block(BlockReason::HostInput)
    };
    let mut buf = vec![0u8; max];
    if host.is_tty(host_fd) {
        // A background process of the terminal's session must not read it.
        job_check(p, p.tty_sid, p.tty_pgrp, signal::SIGTTIN)?;
        loop {
            if let Some(n) = p.tty.read(&mut buf) {
                buf.truncate(n);
                return Ok(buf);
            }
            let mut raw = [0u8; 4096];
            match host.read(0, &mut raw) {
                WOULD_BLOCK => return Err(would_block),
                0 => return Ok(Vec::new()), // the host closed the input
                n if n < 0 => return Err(n.into()),
                n => {
                    let mut echo = Vec::new();
                    let signal = p.tty.input(&raw[..n as usize], &mut echo);
                    if !echo.is_empty() {
                        host.write(1, &echo);
                    }
                    if let Some(signal) = signal {
                        // Ctrl-C and friends go to the foreground process
                        // group; the read waits for more input (or is
                        // interrupted, if the signal is for the reader).
                        p.signal_group(p.tty_pgrp, SigInfo::kernel(signal.number() as u8));
                        return Err(SyscallResult::Block(BlockReason::HostInput));
                    }
                }
            }
        }
    }
    match host.read(host_fd, &mut buf) {
        WOULD_BLOCK => Err(would_block),
        n if n < 0 => Err(n.into()),
        n => {
            buf.truncate(n as usize);
            Ok(buf)
        }
    }
}

/// Writes `data` to `fd`, at the description's offset or at `at`
/// (`pwrite64`). Returns the byte count or an error.
fn write_fd(p: &mut Process, host: &mut dyn Host, fd: i32, data: &[u8], at: Option<u64>) -> i64 {
    let Some(description) = p.fds.get(fd) else {
        return EBADF;
    };
    let mut d = description.borrow_mut();
    if !d.writable() {
        return EBADF;
    }
    match d.target {
        Target::Host(host_fd) => {
            if at.is_some() {
                return ESPIPE;
            }
            drop(d);
            // Writing to a terminal's input side shows on the screen.
            let out_fd = if host_fd == 0 { 1 } else { host_fd };
            if host.is_tty(out_fd) {
                if p.tty.tostop() {
                    match job_check(p, p.tty_sid, p.tty_pgrp, signal::SIGTTOU) {
                        Ok(()) => {}
                        Err(SyscallResult::Return(e)) => return e,
                        Err(_) => return PIPE_FULL,
                    }
                }
                let r = host.write(out_fd, &p.tty.output(data));
                if r < 0 { r } else { data.len() as i64 }
            } else {
                host.write(out_fd, data)
            }
        }
        _ if at.is_some() && !matches!(d.target, Target::Node(_)) => ESPIPE,
        Target::Pipe(ref end) => {
            let (end, nonblock) = (Rc::clone(end), d.flags & O_NONBLOCK != 0);
            drop(d);
            pipe_write(p, &end, data, nonblock, true)
        }
        Target::Socket(ref s) => {
            let (s, nonblock) = (Rc::clone(s), d.flags & O_NONBLOCK != 0);
            drop(d);
            crate::socket::write(p, host, &s, data, nonblock)
        }
        Target::EventFd(ref e) => match events::eventfd_write(&mut e.borrow_mut(), data) {
            Some(r) => r,
            None if d.flags & O_NONBLOCK != 0 => EAGAIN,
            None => PIPE_FULL,
        },
        Target::TimerFd(_) | Target::SignalFd(_) | Target::Epoll(_) | Target::Inotify(_) => EINVAL,
        Target::Pty(ref end) => {
            let end = Rc::clone(end);
            let nonblock = d.flags & O_NONBLOCK != 0;
            drop(d);
            pty_write(p, &end, data, nonblock)
        }
        Target::Node(ino) => {
            let append = d.flags & O_APPEND != 0;
            let now = p.fs.now;
            let limit = p.task.limit(crate::task::RLIMIT_FSIZE);
            let root = p.fs.who.uid == 0;
            let node = p.fs.node_mut(ino);
            let written = match &mut node.kind {
                NodeKind::File(contents) => {
                    let contents = Rc::make_mut(contents);
                    let offset = match at {
                        Some(off) => off as usize,
                        None if append => contents.len(),
                        None => d.offset as usize,
                    };
                    // RLIMIT_FSIZE: what fits is written; nothing fits,
                    // SIGXFSZ and EFBIG.
                    let room = limit.saturating_sub(offset as u64);
                    if room == 0 && !data.is_empty() {
                        drop(d);
                        p.task.limit_hit = Some(crate::process::Limit::FileSize);
                        p.signal_self(SigInfo::kernel(signal::SIGXFSZ));
                        return EFBIG;
                    }
                    let data = &data[..data.len().min(room.min(usize::MAX as u64) as usize)];
                    let end = offset + data.len();
                    if end > contents.len() {
                        contents.resize(end, 0);
                    }
                    contents[offset..end].copy_from_slice(data);
                    node.mtime = now;
                    node.ctime = now;
                    // A write by anyone but root drops the set-user-ID
                    // bit, and the set-group-ID bit of a group-executable
                    // file.
                    if !root {
                        node.perm &= !S_ISUID;
                        if node.perm & 0o010 != 0 {
                            node.perm &= !S_ISGID;
                        }
                    }
                    if at.is_none() {
                        d.offset = end as u64;
                    }
                    data.len() as i64
                }
                NodeKind::Device(_) => return data.len() as i64,
                NodeKind::Socket => return ENXIO,
                NodeKind::Dir { .. } => return EISDIR,
                NodeKind::Symlink(_) | NodeKind::Stored { .. } => return EBADF,
            };
            let name = d.name.clone();
            drop(d);
            if written > 0 && !p.inotify.is_empty() {
                fs_event(p, ino, name.as_ref(), ino_events::IN_MODIFY);
            }
            written
        }
    }
}

/// Reads up to `max` bytes from a pipe (or a socket's receive side):
/// waits (or `EAGAIN`) while it is empty and has writers, end of file once
/// it has none. `peek` leaves the bytes in place.
pub(crate) fn pipe_read(
    end: &pipe::End,
    max: usize,
    nonblock: bool,
    peek: bool,
) -> Result<Vec<u8>, SyscallResult> {
    let mut b = end.buffer.borrow_mut();
    if b.data.is_empty() {
        return if b.writers == 0 {
            Ok(Vec::new()) // end of file
        } else if nonblock {
            Err(EAGAIN.into())
        } else {
            Err(SyscallResult::Block(BlockReason::Retry))
        };
    }
    let n = max.min(b.data.len());
    if peek {
        return Ok(b.data.iter().take(n).copied().collect());
    }
    b.generation += 1;
    b.consumed += n as u64;
    Ok(b.data.drain(..n).collect())
}

/// Writes to a pipe (or a socket's send side). Without readers: `EPIPE`,
/// and `SIGPIPE` if `sigpipe`. A blocking write that does not fit returns
/// [`PIPE_FULL`] after writing what fits (counted in `write_progress`).
pub(crate) fn pipe_write(
    p: &mut Process,
    end: &pipe::End,
    data: &[u8],
    nonblock: bool,
    sigpipe: bool,
) -> i64 {
    let mut b = end.buffer.borrow_mut();
    if b.readers == 0 {
        drop(b);
        if sigpipe {
            p.signal_self(SigInfo::sender(SIGPIPE, SI_USER, p.pid));
        }
        return EPIPE;
    }
    let room = pipe::CAPACITY - b.data.len();
    if room == 0 {
        return if nonblock { EAGAIN } else { PIPE_FULL };
    }
    let n = room.min(data.len());
    b.data.extend(&data[..n]);
    b.generation += 1;
    if !nonblock && n < data.len() {
        // Wait for the reader, then write the rest.
        p.write_progress += n;
        return PIPE_FULL;
    }
    n as i64
}

fn lseek(p: &mut Process, fd: i32, offset: i64, whence: u64) -> i64 {
    let Some(description) = p.fds.get(fd) else {
        return EBADF;
    };
    let mut d = description.borrow_mut();
    let Target::Node(ino) = d.target else {
        return ESPIPE;
    };
    let node = p.fs.node(ino);
    let size = match &node.kind {
        NodeKind::File(contents) => contents.len() as i64,
        NodeKind::Dir { .. } => 0,
        _ => return 0,
    };
    let base = match whence {
        0 => 0,                               // SEEK_SET
        1 => d.offset as i64,                 // SEEK_CUR
        2 => size,                            // SEEK_END
        3 if offset < size => 0,              // SEEK_DATA: data everywhere
        4 if offset <= size => size - offset, // SEEK_HOLE: only at the end
        3 | 4 => return ENXIO,
        _ => return EINVAL,
    };
    let Some(new) = base.checked_add(offset).filter(|&n| n >= 0) else {
        return EINVAL;
    };
    d.offset = new as u64;
    if node.is_dir() {
        d.dir_pos = new as usize; // rewinddir/seekdir
    }
    new
}

/// `getdents64`: directory entries as `struct linux_dirent64` records.
fn getdents64(p: &mut Process, fd: i32, buf: u64, count: u64) -> i64 {
    let Some(description) = p.fds.get(fd) else {
        return EBADF;
    };
    let mut d = description.borrow_mut();
    let Target::Node(dir) = d.target else {
        return ENOTDIR;
    };
    let Ok(list) = p.fs.list(dir) else {
        return ENOTDIR;
    };
    let mut all = vec![(b".".to_vec(), dir), (b"..".to_vec(), p.fs.parent(dir))];
    all.extend(list);

    let mut out = Vec::new();
    while let Some((name, ino)) = all.get(d.dir_pos) {
        let reclen = (19 + name.len() + 1).next_multiple_of(8);
        if (out.len() + reclen) as u64 > count {
            if out.is_empty() {
                return EINVAL;
            }
            break;
        }
        let start = out.len();
        out.resize(start + reclen, 0);
        let rec = &mut out[start..];
        rec[0..8].copy_from_slice(&(*ino as u64).to_le_bytes());
        rec[8..16].copy_from_slice(&((d.dir_pos + 1) as i64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = p.fs.node(*ino).dirent_type();
        rec[19..19 + name.len()].copy_from_slice(name);
        d.dir_pos += 1;
    }
    write_or_fault(p, buf, &out, out.len() as i64)
}

fn ioctl(p: &mut Process, host: &mut dyn Host, fd: i32, request: u64, arg: u64) -> i64 {
    let Some(description) = p.fds.get(fd) else {
        return EBADF;
    };
    if request == FIONBIO {
        let on = match read_guest(p, arg, 4) {
            Ok(b) => u32::from_le_bytes(b.try_into().unwrap()) != 0,
            Err(e) => return e,
        };
        let mut d = description.borrow_mut();
        d.flags = if on {
            d.flags | O_NONBLOCK
        } else {
            d.flags & !O_NONBLOCK
        };
        return 0;
    }
    let queued = match &description.borrow().target {
        Target::Pipe(end) if !end.write => Some(end.buffer.borrow().data.len()),
        Target::Socket(s) => Some(s.borrow().queued()),
        Target::Inotify(i) => Some(i.borrow().queued()),
        _ => None,
    };
    if let Some(n) = queued {
        return if request == FIONREAD {
            write_or_fault(p, arg, &(n as u32).to_le_bytes(), 0)
        } else {
            ENOTTY
        };
    }
    let target = description.borrow().target.clone();
    let (term, master) = match target {
        Target::Host(host_fd) if host.is_tty(host_fd) => (Terminal::Host, false),
        Target::Pty(end) => (Terminal::Pty(Rc::clone(&end.pty)), end.master),
        _ => return ENOTTY,
    };
    match terminal_ioctl(p, host, &term, master, request, arg) {
        Ok(v) => v,
        Err(e) => e,
    }
}

/// A terminal: the host's, or a pseudo-terminal.
pub(crate) enum Terminal {
    Host,
    Pty(Rc<RefCell<crate::pty::Pty>>),
}

impl Terminal {
    /// The session it is the controlling terminal of, and its foreground
    /// process group.
    fn owner(&self, p: &Process) -> (Option<Pid>, Pid) {
        match self {
            Terminal::Host => (p.tty_sid, p.tty_pgrp),
            Terminal::Pty(t) => {
                let t = t.borrow();
                (t.session, t.pgrp)
            }
        }
    }

    fn set_owner(&self, p: &mut Process, session: Option<Pid>, pgrp: Pid) {
        match self {
            Terminal::Host => (p.tty_sid, p.tty_pgrp) = (session, pgrp),
            Terminal::Pty(t) => {
                let mut t = t.borrow_mut();
                (t.session, t.pgrp) = (session, pgrp);
            }
        }
    }

    fn with_tty<R>(&self, p: &mut Process, f: impl FnOnce(&mut crate::tty::Tty) -> R) -> R {
        match self {
            Terminal::Host => f(&mut p.tty),
            Terminal::Pty(t) => f(&mut t.borrow_mut().tty),
        }
    }
}

/// The controlling terminal of the caller's session, if it has one.
pub(crate) fn controlling_terminal(p: &Process, host: &mut dyn Host) -> Option<Terminal> {
    if p.tty_sid == Some(p.sid) && (host.is_tty(0) || host.is_tty(1)) {
        return Some(Terminal::Host);
    }
    p.ptys
        .live()
        .find(|t| {
            let t = t.borrow();
            t.session == Some(p.sid) && !t.hung_up
        })
        .map(Terminal::Pty)
}

/// Job control when a process uses a terminal: a process of the
/// terminal's session outside its foreground group gets `sig` (`SIGTTIN`
/// to read, `SIGTTOU` to write with `TOSTOP` or change the settings) sent
/// to its group, and waits (the call runs again once it is continued). A
/// reader that ignores or blocks `SIGTTIN`, or is in an orphaned group,
/// gets `EIO`; a writer that ignores or blocks `SIGTTOU` goes ahead.
pub(crate) fn job_check(
    p: &mut Process,
    session: Option<Pid>,
    pgrp: Pid,
    sig: u8,
) -> Result<(), SyscallResult> {
    if session != Some(p.sid) || p.pgid == pgrp {
        return Ok(());
    }
    let blocked = p.sig.mask & signal::bit(sig) != 0;
    let ignored = p.sig.actions[usize::from(sig - 1)].handler == signal::SIG_IGN;
    if sig == signal::SIGTTOU && (blocked || ignored) {
        return Ok(());
    }
    if blocked || ignored || p.pgrp_orphaned(p.pgid, None) {
        return Err(EIO.into());
    }
    p.signal_group(p.pgid, SigInfo::kernel(sig));
    Err(SyscallResult::Block(BlockReason::Retry))
}

/// The ioctls of terminals, host and pseudo, both sides.
fn terminal_ioctl(
    p: &mut Process,
    host: &mut dyn Host,
    term: &Terminal,
    master: bool,
    request: u64,
    arg: u64,
) -> Result<i64, i64> {
    const TIOCSCTTY: u64 = 0x540e;
    const TIOCOUTQ: u64 = 0x5411;
    const TIOCPKT: u64 = 0x5420;
    const TIOCNOTTY: u64 = 0x5422;
    const TIOCGSID: u64 = 0x5429;
    const TIOCGPTN: u64 = 0x8004_5430;
    const TIOCSPTLCK: u64 = 0x4004_5431;
    const TIOCGPTLCK: u64 = 0x8004_5439;
    const TIOCGPTPEER: u64 = 0x5441;
    let (session, pgrp) = term.owner(p);
    let ours = session == Some(p.sid);
    // Changing the settings from the background: SIGTTOU.
    let change = |p: &mut Process| -> Result<(), i64> {
        if master {
            return Ok(());
        }
        match job_check(p, session, pgrp, signal::SIGTTOU) {
            Ok(()) => Ok(()),
            Err(SyscallResult::Return(e)) => Err(e),
            // Stopped: the call runs again when continued, and gets EINTR
            // if a handler runs first, as Linux's ERESTARTSYS does.
            Err(_) => Err(crate::syscall::RESTART),
        }
    };
    let int = |p: &mut Process| -> Result<u32, i64> {
        Ok(u32::from_le_bytes(
            read_guest(p, arg, 4)?.try_into().unwrap(),
        ))
    };
    let pty = match term {
        Terminal::Pty(t) => Some(Rc::clone(t)),
        Terminal::Host => None,
    };
    Ok(match request {
        TCGETS => {
            let t = term.with_tty(p, |t| t.termios());
            write_or_fault(p, arg, &t, 0)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let t = read_guest(p, arg, TERMIOS_SIZE as u64)?;
            change(p)?;
            term.with_tty(p, |tty| {
                tty.set_termios(t.as_slice().try_into().unwrap());
                if request == TCSETSF {
                    tty.flush_input();
                }
            });
            0
        }
        TCFLSH => {
            change(p)?;
            if arg != 1 {
                term.with_tty(p, |t| t.flush_input()); // TCIFLUSH or TCIOFLUSH
            }
            if arg != 0
                && let Some(t) = &pty
            {
                t.borrow_mut().to_master.clear();
            }
            0
        }
        TCXONC => 0,
        TIOCGWINSZ => {
            let ws = match &pty {
                Some(t) => t.borrow().winsize,
                None => {
                    let (rows, cols) = host.window_size();
                    [rows, cols, 0, 0]
                }
            };
            write_or_fault(p, arg, &ws.map(u16::to_le_bytes).concat(), 0)
        }
        TIOCSWINSZ => {
            let b = read_guest(p, arg, 8)?;
            let ws: [u16; 4] =
                std::array::from_fn(|i| u16::from_le_bytes([b[i * 2], b[i * 2 + 1]]));
            if let Some(t) = &pty {
                let changed = {
                    let mut t = t.borrow_mut();
                    std::mem::replace(&mut t.winsize, ws) != ws
                };
                if changed && pgrp != 0 {
                    p.signal_group(pgrp, SigInfo::kernel(signal::SIGWINCH));
                }
            }
            0
        }
        FIONREAD => {
            let n = match &pty {
                Some(t) if master => t.borrow().to_master.len(),
                _ => term.with_tty(p, |t| t.available()),
            };
            write_or_fault(p, arg, &(n as u32).to_le_bytes(), 0)
        }
        TIOCOUTQ => {
            let n = match &pty {
                Some(t) if !master => t.borrow().to_master.len(),
                _ => 0,
            };
            write_or_fault(p, arg, &(n as u32).to_le_bytes(), 0)
        }
        TIOCGPGRP => {
            if !master && !ours {
                return Err(ENOTTY);
            }
            write_or_fault(p, arg, &pgrp.to_le_bytes(), 0)
        }
        TIOCSPGRP => {
            if !ours {
                return Err(ENOTTY);
            }
            change(p)?;
            let new = int(p)? as i32;
            if new < 0 {
                return Err(EINVAL);
            }
            let new = new as Pid;
            if !p.processes().any(|(_, _, g, sid)| g == new && sid == p.sid) {
                return Err(EPERM);
            }
            term.set_owner(p, session, new);
            0
        }
        TIOCGSID => {
            if !ours {
                return Err(ENOTTY);
            }
            write_or_fault(p, arg, &p.sid.to_le_bytes(), 0)
        }
        TIOCSCTTY => {
            if master {
                return Err(EINVAL);
            }
            if p.sid != p.pid {
                return Err(EPERM);
            }
            if ours {
                return Ok(0);
            }
            if controlling_terminal(p, host).is_some() {
                return Err(EPERM);
            }
            if session.is_some() && !(arg == 1 && p.task.cred.privileged()) {
                return Err(EPERM);
            }
            term.set_owner(p, Some(p.sid), p.pgid);
            0
        }
        TIOCNOTTY => {
            if !ours {
                return Err(ENOTTY);
            }
            if p.sid == p.pid {
                term.set_owner(p, None, 0);
                if pgrp != 0 {
                    p.signal_group(pgrp, SigInfo::kernel(signal::SIGHUP));
                    p.signal_group(pgrp, SigInfo::kernel(signal::SIGCONT));
                }
            }
            0
        }
        TIOCGPTN if master => {
            let index = pty.as_ref().expect("a master").borrow().index;
            write_or_fault(p, arg, &index.to_le_bytes(), 0)
        }
        TIOCSPTLCK if master => {
            let lock = int(p)? != 0;
            pty.as_ref().expect("a master").borrow_mut().locked = lock;
            0
        }
        TIOCGPTLCK if master => {
            let locked = u32::from(pty.as_ref().expect("a master").borrow().locked);
            write_or_fault(p, arg, &locked.to_le_bytes(), 0)
        }
        TIOCGPTPEER if master => {
            let (index, node) = {
                let t = pty.as_ref().expect("a master").borrow();
                (t.index, t.node)
            };
            let flags = arg as u32;
            let end = crate::pty::open_slave(p, index, node)?;
            let d = Description::new(Target::Pty(Rc::new(end)), flags & !(O_CLOEXEC | O_NOCTTY));
            p.fds
                .alloc(Rc::new(RefCell::new(d)), flags & O_CLOEXEC != 0, 0)
                .map_or(EMFILE, i64::from)
        }
        TIOCPKT if master => {
            if int(p)? != 0 {
                return Err(EINVAL);
            }
            0
        }
        _ => ENOTTY,
    })
}

/// Reads one side of a pseudo-terminal.
fn pty_read(
    p: &mut Process,
    end: &crate::pty::End,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    let wait = || {
        if nonblock {
            SyscallResult::Return(EAGAIN)
        } else {
            SyscallResult::Block(BlockReason::Retry)
        }
    };
    if end.master {
        let mut t = end.pty.borrow_mut();
        if t.to_master.is_empty() {
            return if t.slave_opened && t.slaves == 0 {
                Err(EIO.into())
            } else {
                Err(wait())
            };
        }
        let n = max.min(t.to_master.len());
        t.generation += 1;
        return Ok(t.to_master.drain(..n).collect());
    }
    let (session, pgrp, hung_up) = {
        let t = end.pty.borrow();
        (t.session, t.pgrp, t.hung_up)
    };
    if hung_up {
        return Ok(Vec::new());
    }
    job_check(p, session, pgrp, signal::SIGTTIN)?;
    let mut buf = vec![0u8; max];
    let mut t = end.pty.borrow_mut();
    match t.tty.read(&mut buf) {
        Some(n) => {
            buf.truncate(n);
            t.generation += 1;
            Ok(buf)
        }
        None => Err(wait()),
    }
}

/// Writes one side of a pseudo-terminal: to the master, keys the slave
/// reads; to the slave, output the master reads.
fn pty_write(p: &mut Process, end: &crate::pty::End, data: &[u8], nonblock: bool) -> i64 {
    if end.master {
        let (signal, pgrp) = {
            let mut t = end.pty.borrow_mut();
            (t.type_keys(data), t.pgrp)
        };
        if let Some(sig) = signal
            && pgrp != 0
        {
            p.signal_group(pgrp, SigInfo::kernel(sig.number() as u8));
        }
        return data.len() as i64;
    }
    let (session, pgrp, hung_up, tostop) = {
        let t = end.pty.borrow();
        (t.session, t.pgrp, t.hung_up, t.tty.tostop())
    };
    if hung_up {
        return EIO;
    }
    if tostop {
        match job_check(p, session, pgrp, signal::SIGTTOU) {
            Ok(()) => {}
            Err(SyscallResult::Return(e)) => return e,
            Err(_) => return PIPE_FULL,
        }
    }
    let mut t = end.pty.borrow_mut();
    if t.to_master.len() >= crate::pty::CAPACITY {
        return if nonblock { EAGAIN } else { PIPE_FULL };
    }
    let out = t.tty.output(data);
    t.to_master.extend(out);
    t.generation += 1;
    data.len() as i64
}

fn fcntl(p: &mut Process, fd: i32, cmd: u64, arg: u64) -> Result<i64, SyscallResult> {
    let Some(description) = p.fds.get(fd) else {
        return Ok(EBADF);
    };
    Ok(match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            if arg as usize >= p.fds.limit {
                EINVAL
            } else {
                p.fds
                    .alloc(description, cmd == F_DUPFD_CLOEXEC, arg as usize)
                    .map_or(EMFILE, i64::from)
            }
        }
        F_GETFD => i64::from(p.fds.cloexec(fd) == Some(true)),
        F_SETFD => {
            p.fds.set_cloexec(fd, arg & FD_CLOEXEC != 0);
            0
        }
        F_GETFL => i64::from(description.borrow().flags),
        F_SETFL => {
            let mut d = description.borrow_mut();
            d.flags = (d.flags & !SETFL_MASK) | (arg as u32 & SETFL_MASK);
            0
        }
        F_GETLK | F_SETLK | F_SETLKW | 36..=38 => {
            return crate::locks::fcntl(p, description, cmd, arg);
        }
        _ => EINVAL,
    })
}

fn rename(p: &mut Process, olddirfd: i32, old: u64, newdirfd: i32, new: u64, flags: u64) -> i64 {
    if flags & !RENAME_NOREPLACE != 0 {
        return EINVAL; // RENAME_EXCHANGE, RENAME_WHITEOUT
    }
    let from = parent_at(p, olddirfd, old);
    let to = parent_at(p, newdirfd, new);
    let ((od, on), (nd, nn)) = match (from, to) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    rename_entry(p, od, &on, nd, &nn, flags & RENAME_NOREPLACE != 0)
}

/// Moves entry `on` of directory `od` to `nn` in `nd`, with the checks and
/// `inotify` events of `rename`.
pub(crate) fn rename_entry(
    p: &mut Process,
    od: Ino,
    on: &[u8],
    nd: Ino,
    nn: &[u8],
    noreplace: bool,
) -> i64 {
    let moved = match p.fs.lookup(od, on, false) {
        Ok(ino) => ino,
        Err(e) => return e,
    };
    if let Err(e) = may_delete(p, od, moved) {
        return e;
    }
    let replaced = p.fs.lookup(nd, nn, false).ok();
    let checked = match replaced {
        Some(victim) => may_delete(p, nd, victim),
        None => may_create(p, nd),
    };
    if let Err(e) = checked {
        return e;
    }
    // A directory moving to another parent rewrites its `..`.
    if p.fs.node(moved).is_dir()
        && od != nd
        && let Err(e) = may(p, moved, MAY_WRITE)
    {
        return e;
    }
    if let Err(e) = p.fs.rename(od, on, nd, nn, noreplace) {
        return e;
    }
    if !p.inotify.is_empty() {
        let dir = if p.fs.node(moved).is_dir() {
            ino_events::IN_ISDIR
        } else {
            0
        };
        let cookie = p.inotify.cookie();
        notify_dir(p, od, on, ino_events::IN_MOVED_FROM | dir, cookie);
        notify_dir(p, nd, nn, ino_events::IN_MOVED_TO | dir, cookie);
        if dir != 0 && p.is_machine() {
            p.host_dir_moved(od, on, nd, nn, moved);
        }
        notify(p, moved, None, ino_events::IN_MOVE_SELF, 0);
        if let Some(victim) = replaced
            && p.fs.node(victim).nlink == 0
        {
            ino_events::deleted(p, victim);
        }
    }
    0
}

fn symlinkat(p: &mut Process, target: u64, dirfd: i32, path: u64) -> i64 {
    let target = match guest_path(p, target) {
        Ok(t) if !t.is_empty() => t,
        Ok(_) => return ENOENT,
        Err(e) => return e,
    };
    match parent_at(p, dirfd, path) {
        Ok((dir, name)) => {
            if let Err(e) = may_create(p, dir) {
                return e;
            }
            match p.fs.create(dir, &name, NodeKind::Symlink(target), 0o777) {
                Ok(ino) => {
                    ino_created(p, dir, &name, ino);
                    0
                }
                Err(e) => e,
            }
        }
        Err(e) => e,
    }
}

fn linkat(p: &mut Process, olddirfd: i32, old: u64, newdirfd: i32, new: u64, flags: u64) -> i64 {
    let follow = if flags & AT_SYMLINK_FOLLOW != 0 {
        0
    } else {
        AT_SYMLINK_NOFOLLOW
    };
    let target = match lookup_at(p, olddirfd, old, follow | (flags & AT_EMPTY_PATH)) {
        Ok(Some(ino)) => ino,
        Ok(None) => return EBADF,
        Err(e) => return e,
    };
    match parent_at(p, newdirfd, new) {
        Ok((dir, name)) => {
            if let Err(e) = may_create(p, dir) {
                return e;
            }
            match p.fs.link(dir, &name, target) {
                Ok(()) => {
                    notify(p, target, None, ino_events::IN_ATTRIB, 0);
                    notify_dir(p, dir, &name, ino_events::IN_CREATE, 0);
                    0
                }
                Err(e) => e,
            }
        }
        Err(e) => e,
    }
}

fn readlinkat(p: &mut Process, dirfd: i32, path: u64, buf: u64, size: u64) -> i64 {
    if size == 0 {
        return EINVAL;
    }
    if let Ok(name) = p.mem.read_cstr(path, PATH_MAX)
        && let Some(target) = proc_link(p, &name)
    {
        let n = target.len().min(size as usize);
        return write_or_fault(p, buf, &target[..n], n as i64);
    }
    let ino = match lookup_at(p, dirfd, path, AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) {
        Ok(Some(ino)) => ino,
        Ok(None) => return EINVAL,
        Err(e) => return e,
    };
    let NodeKind::Symlink(target) = &p.fs.node(ino).kind else {
        return EINVAL;
    };
    if size == 0 {
        return EINVAL;
    }
    let n = target.len().min(size as usize);
    let target = target[..n].to_vec();
    write_or_fault(p, buf, &target, n as i64)
}

/// The links of `/proc/self` (or `/proc/PID` of the caller): `exe` and
/// `fd/N`.
fn proc_link(p: &Process, path: &[u8]) -> Option<Vec<u8>> {
    let rest = path.strip_prefix(b"/proc/")?;
    let slash = rest.iter().position(|&c| c == b'/')?;
    let (who, what) = (&rest[..slash], &rest[slash + 1..]);
    if who != b"self" && who != p.pid.to_string().as_bytes() {
        return None;
    }
    if what == b"exe" {
        return Some(p.exe.clone());
    }
    let fd: i32 = std::str::from_utf8(what.strip_prefix(b"fd/")?)
        .ok()?
        .parse()
        .ok()?;
    let description = p.fds.get(fd)?;
    let target = description.borrow().target.clone();
    Some(match target {
        Target::Node(ino) => p.fs.path_of_node(ino),
        Target::Host(n) => format!("/dev/pts/{n}").into_bytes(),
        Target::Pipe(end) => format!(
            "pipe:[{}]",
            std::rc::Rc::as_ptr(&end.buffer) as usize % 100_000
        )
        .into_bytes(),
        Target::Socket(s) => {
            format!("socket:[{}]", std::rc::Rc::as_ptr(&s) as usize % 100_000).into_bytes()
        }
        Target::EventFd(_) => b"anon_inode:[eventfd]".to_vec(),
        Target::TimerFd(_) => b"anon_inode:[timerfd]".to_vec(),
        Target::SignalFd(_) => b"anon_inode:[signalfd]".to_vec(),
        Target::Epoll(_) => b"anon_inode:[eventpoll]".to_vec(),
        Target::Inotify(_) => b"anon_inode:inotify".to_vec(),
        Target::Pty(end) => p.fs.path_of_node(end.ino),
    })
}

/// `chmod`: the owner or root only. Someone else's set-group-ID bit
/// cannot be set for a group one is not in.
pub(crate) fn set_perm(p: &mut Process, ino: Ino, mode: u32) -> i64 {
    if let Err(e) = owner_or_root(p, ino) {
        return e;
    }
    let now = p.fs.now;
    let who = p.fs.who.clone();
    let node = p.fs.node_mut(ino);
    let mut mode = mode & 0o7777;
    if who.uid != 0 && !who.in_group(node.gid) {
        mode &= !S_ISGID;
    }
    node.perm = mode;
    node.ctime = now;
    fs_event(p, ino, None, ino_events::IN_ATTRIB);
    0
}

/// `chown`: root may give a file to anyone; its owner may give it to one
/// of their groups. The set-user-ID bit goes, and the set-group-ID bit of
/// a group-executable file.
fn set_owner(p: &mut Process, ino: Ino, uid: u64, gid: u64) -> i64 {
    let (uid, gid) = (uid as u32, gid as u32);
    let who = p.fs.who.clone();
    let node = p.fs.node(ino);
    let root = who.uid == 0;
    if uid != u32::MAX && uid != node.uid && !root {
        return EPERM;
    }
    if gid != u32::MAX && gid != node.gid && !root && !(who.uid == node.uid && who.in_group(gid)) {
        return EPERM;
    }
    if !root && who.uid != node.uid && (uid != u32::MAX || gid != u32::MAX) {
        return EPERM;
    }
    let now = p.fs.now;
    let node = p.fs.node_mut(ino);
    if uid != u32::MAX {
        node.uid = uid;
    }
    if gid != u32::MAX {
        node.gid = gid;
    }
    if (uid != u32::MAX || gid != u32::MAX) && !node.is_dir() {
        node.perm &= !S_ISUID;
        if node.perm & 0o010 != 0 {
            node.perm &= !S_ISGID;
        }
    }
    node.ctime = now;
    fs_event(p, ino, None, ino_events::IN_ATTRIB);
    0
}

/// `truncate(path)`: a file still in the image is read first, unless
/// emptied.
fn truncate_path(p: &mut Process, host: &mut dyn Host, ino: Ino, len: u64) -> i64 {
    if len > 0
        && let Err(e) = p.fs.read_in(ino, host)
    {
        return e;
    }
    truncate(p, ino, len)
}

/// A system call result of `PENDING` (files of the image on their way)
/// waits and runs the call again.
fn image_wait(result: i64) -> Result<i64, SyscallResult> {
    if result == crate::image::PENDING {
        Err(SyscallResult::Block(BlockReason::Retry))
    } else {
        Ok(result)
    }
}

fn truncate(p: &mut Process, ino: Ino, len: u64) -> i64 {
    if len > p.task.limit(crate::task::RLIMIT_FSIZE) {
        p.task.limit_hit = Some(crate::process::Limit::FileSize);
        p.signal_self(SigInfo::kernel(signal::SIGXFSZ));
        return EFBIG;
    }
    fs_event(p, ino, None, ino_events::IN_MODIFY);
    let now = p.fs.now;
    let node = p.fs.node_mut(ino);
    if len == 0 && matches!(node.kind, NodeKind::Stored { .. }) {
        node.kind = NodeKind::File(Rc::default());
    }
    match &mut node.kind {
        NodeKind::File(contents) => {
            Rc::make_mut(contents).resize(len as usize, 0);
            node.mtime = now;
            node.ctime = now;
            0
        }
        NodeKind::Dir { .. } => EISDIR,
        _ => EINVAL,
    }
}

/// `fallocate(fd, mode, offset, len)`: makes room for `[offset, offset +
/// len)`. Files live in memory, so this only grows a file when it is
/// shorter (mode 0) and does nothing with `FALLOC_FL_KEEP_SIZE`; punching
/// holes and the other modes are `EOPNOTSUPP`, as on file systems without
/// them. Go's linker calls it before mapping its output.
fn fallocate(p: &mut Process, fd: i32, mode: u64, offset: i64, len: i64) -> i64 {
    const FALLOC_FL_KEEP_SIZE: u64 = 1;
    let Some(d) = p.fds.get(fd) else {
        return EBADF;
    };
    if offset < 0 || len <= 0 {
        return EINVAL;
    }
    if !d.borrow().writable() {
        return EBADF;
    }
    let ino = match d.borrow().target {
        Target::Node(ino) => ino,
        Target::Pipe(_) => return ESPIPE,
        _ => return ENODEV,
    };
    let NodeKind::File(contents) = &p.fs.node(ino).kind else {
        return ENODEV;
    };
    let end = offset.saturating_add(len) as u64;
    match mode {
        0 if end > contents.len() as u64 => truncate(p, ino, end),
        0 | FALLOC_FL_KEEP_SIZE => 0,
        _ => EOPNOTSUPP,
    }
}

/// `flock(fd, operation)`: advisory locks on a file, shared (`LOCK_SH`) or
/// exclusive (`LOCK_EX`), held by the open file description, as on Linux:
/// descriptors from `dup` and `fork` share it, and it goes when the last of
/// them is closed. A lock that conflicts waits, or fails with
/// `EWOULDBLOCK` with `LOCK_NB`.
fn flock(p: &mut Process, fd: i32, op: u64) -> Result<i64, SyscallResult> {
    const LOCK_SH: u64 = 1;
    const LOCK_EX: u64 = 2;
    const LOCK_NB: u64 = 4;
    const LOCK_UN: u64 = 8;
    let Some(d) = p.fds.get(fd) else {
        return Ok(EBADF);
    };
    let Target::Node(ino) = d.borrow().target else {
        // Only files are shared between processes here: other descriptors
        // can be locked, but nothing else could contend for them.
        return Ok(0);
    };
    let holders = p.flocks.entry(ino).or_default();
    // Closed descriptions release their locks.
    holders.retain(|(h, _)| h.strong_count() > 0);
    let mine = |h: &std::rc::Weak<RefCell<Description>>| h.ptr_eq(&Rc::downgrade(&d));
    let exclusive = match op & !LOCK_NB {
        LOCK_UN => {
            holders.retain(|(h, _)| !mine(h));
            return Ok(0);
        }
        LOCK_SH => false,
        LOCK_EX => true,
        _ => return Ok(EINVAL),
    };
    let conflict = holders.iter().any(|(h, ex)| !mine(h) && (exclusive || *ex));
    if conflict {
        return if op & LOCK_NB != 0 {
            Ok(EAGAIN)
        } else {
            Err(SyscallResult::Block(BlockReason::Retry))
        };
    }
    holders.retain(|(h, _)| !mine(h));
    holders.push((Rc::downgrade(&d), exclusive));
    Ok(0)
}

/// `utimensat(dirfd, path, times, flags)`: a null `path` means `dirfd`
/// itself; null `times` means now.
fn utimensat(p: &mut Process, dirfd: i32, path: u64, times: u64, flags: u64) -> i64 {
    const UTIME_NOW: i64 = (1 << 30) - 1;
    const UTIME_OMIT: i64 = (1 << 30) - 2;
    let ino = if path == 0 {
        match node_of(p, dirfd) {
            Ok(ino) => ino,
            Err(e) => return e,
        }
    } else {
        match lookup_at(p, dirfd, path, flags) {
            Ok(Some(ino)) => ino,
            Ok(None) => return 0,
            Err(e) => return e,
        }
    };
    let now = p.fs.now;
    let raw_times = if times == 0 {
        None
    } else {
        match read_guest(p, times, 32) {
            Ok(raw) => Some(raw),
            Err(e) => return e,
        }
    };
    // Setting a time needs ownership; setting "now" also write access.
    let nsec = |i: usize| {
        raw_times
            .as_ref()
            .map(|r| i64::from_le_bytes(r[i * 16 + 8..i * 16 + 16].try_into().unwrap()))
    };
    let only_now = [0, 1]
        .iter()
        .all(|&i| matches!(nsec(i), None | Some(UTIME_NOW) | Some(UTIME_OMIT)));
    if owner_or_root(p, ino).is_err() {
        if !only_now {
            return EPERM;
        }
        if let Err(e) = may(p, ino, MAY_WRITE) {
            return e;
        }
    }
    let pair = if times == 0 {
        [Some(now), Some(now)]
    } else {
        let Ok(raw) = read_guest(p, times, 32) else {
            return EFAULT;
        };
        let ts = |i: usize| {
            let sec = i64::from_le_bytes(raw[i * 16..i * 16 + 8].try_into().unwrap());
            let nsec = i64::from_le_bytes(raw[i * 16 + 8..i * 16 + 16].try_into().unwrap());
            match nsec {
                UTIME_OMIT => None,
                UTIME_NOW => Some(now),
                _ => Some(Timespec { sec, nsec }),
            }
        };
        [ts(0), ts(1)]
    };
    let node = p.fs.node_mut(ino);
    if let Some(t) = pair[0] {
        node.atime = t;
    }
    if let Some(t) = pair[1] {
        node.mtime = t;
    }
    node.ctime = now;
    fs_event(p, ino, None, ino_events::IN_ATTRIB);
    0
}

/// `makedev(major, minor)` as Linux encodes it in `st_rdev`.
fn makedev(major: u32, minor: u32) -> u64 {
    (u64::from(major & 0xfff) << 8)
        | u64::from(minor & 0xff)
        | (u64::from(minor & !0xff) << 12)
        | (u64::from(major & !0xfff) << 32)
}

/// `struct stat` (asm-generic, 128 bytes) of an inode.
fn stat_node(p: &Process, ino: Ino) -> [u8; 128] {
    let node = p.fs.node(ino);
    let rdev = match node.kind {
        NodeKind::Device(d) => {
            let (major, minor) = d.numbers();
            makedev(major, minor)
        }
        _ => 0,
    };
    let size = node.size();
    stat_bytes(StatFields {
        ino: ino as u64,
        mode: node.mode(),
        nlink: node.nlink,
        uid: node.uid,
        gid: node.gid,
        rdev,
        size,
        blocks: size.div_ceil(512),
        times: [node.atime, node.mtime, node.ctime],
    })
}

struct StatFields {
    ino: u64,
    mode: u32,
    nlink: u32,
    uid: u32,
    gid: u32,
    rdev: u64,
    size: u64,
    blocks: u64,
    times: [Timespec; 3],
}

fn stat_bytes(f: StatFields) -> [u8; 128] {
    let mut st = [0u8; 128];
    st[0..8].copy_from_slice(&1u64.to_le_bytes()); // st_dev
    st[8..16].copy_from_slice(&f.ino.to_le_bytes());
    st[16..20].copy_from_slice(&f.mode.to_le_bytes());
    st[20..24].copy_from_slice(&f.nlink.to_le_bytes());
    st[24..28].copy_from_slice(&f.uid.to_le_bytes());
    st[28..32].copy_from_slice(&f.gid.to_le_bytes());
    st[32..40].copy_from_slice(&f.rdev.to_le_bytes());
    st[48..56].copy_from_slice(&f.size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes()); // st_blksize
    st[64..72].copy_from_slice(&f.blocks.to_le_bytes());
    for (i, t) in f.times.iter().enumerate() {
        let at = 72 + i * 16;
        st[at..at + 8].copy_from_slice(&t.sec.to_le_bytes());
        st[at + 8..at + 16].copy_from_slice(&(t.nsec as u64).to_le_bytes());
    }
    st
}

/// `struct stat` of an open descriptor.
fn stat_fd(p: &Process, host: &mut dyn Host, fd: i32) -> Result<[u8; 128], i64> {
    let target = p.fds.get(fd).ok_or(EBADF)?.borrow().target.clone();
    match target {
        Target::Node(ino) => Ok(stat_node(p, ino)),
        Target::Pty(end) => Ok(stat_node(p, end.ino)),
        Target::Pipe(_) => Ok(stat_bytes(StatFields {
            ino: 0,
            mode: S_IFIFO | 0o600,
            nlink: 1,
            uid: p.task.cred.euid,
            gid: p.task.cred.egid,
            rdev: 0,
            size: 0,
            blocks: 0,
            times: [p.fs.now; 3],
        })),
        Target::Socket(_)
        | Target::EventFd(_)
        | Target::TimerFd(_)
        | Target::SignalFd(_)
        | Target::Epoll(_)
        | Target::Inotify(_) => {
            let socket = matches!(target, Target::Socket(_));
            Ok(stat_bytes(StatFields {
                ino: 0,
                // Event descriptors are anonymous inodes: no file type.
                mode: if socket { S_IFSOCK | 0o777 } else { 0o600 },
                nlink: 1,
                uid: p.task.cred.euid,
                gid: p.task.cred.egid,
                rdev: 0,
                size: 0,
                blocks: 0,
                times: [p.fs.now; 3],
            }))
        }
        Target::Host(host_fd) => {
            let tty = host.is_tty(host_fd);
            let (mode, rdev) = if tty {
                (S_IFCHR | 0o620, makedev(136, 0)) // /dev/pts/0
            } else {
                (S_IFIFO | 0o600, 0)
            };
            Ok(stat_bytes(StatFields {
                ino: 0,
                mode,
                nlink: 1,
                uid: p.task.cred.euid,
                gid: p.task.cred.egid,
                rdev,
                size: 0,
                blocks: 0,
                times: [p.fs.now; 3],
            }))
        }
    }
}

/// `statx(dirfd, path, flags, mask, buf)`, from the same data as `stat`.
fn statx(p: &mut Process, host: &mut dyn Host, dirfd: i32, path: u64, flags: u64, buf: u64) -> i64 {
    let st = match lookup_at(p, dirfd, path, flags) {
        Ok(Some(ino)) => stat_node(p, ino),
        Ok(None) => match stat_fd(p, host, dirfd) {
            Ok(st) => st,
            Err(e) => return e,
        },
        Err(e) => return e,
    };
    let u32_at = |o: usize| u32::from_le_bytes(st[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(st[o..o + 8].try_into().unwrap());
    let mut x = [0u8; 256];
    x[0..4].copy_from_slice(&0x7ffu32.to_le_bytes()); // STATX_BASIC_STATS
    x[4..8].copy_from_slice(&4096u32.to_le_bytes());
    x[16..20].copy_from_slice(&u32_at(20).to_le_bytes()); // nlink
    x[20..24].copy_from_slice(&u32_at(24).to_le_bytes()); // uid
    x[24..28].copy_from_slice(&u32_at(28).to_le_bytes()); // gid
    x[28..30].copy_from_slice(&(u32_at(16) as u16).to_le_bytes()); // mode
    x[32..40].copy_from_slice(&u64_at(8).to_le_bytes()); // ino
    x[40..48].copy_from_slice(&u64_at(48).to_le_bytes()); // size
    x[48..56].copy_from_slice(&u64_at(64).to_le_bytes()); // blocks
    // atime, (btime = mtime), ctime, mtime as statx_timestamp.
    for (dst, src) in [(64, 72), (80, 88), (96, 104), (112, 88)] {
        x[dst..dst + 8].copy_from_slice(&st[src..src + 8]);
        x[dst + 8..dst + 12].copy_from_slice(&st[src + 8..src + 12]);
    }
    let rdev = u64_at(32);
    x[128..132].copy_from_slice(&(((rdev >> 8) & 0xfff) as u32).to_le_bytes());
    x[132..136].copy_from_slice(&((rdev & 0xff) as u32).to_le_bytes());
    write_or_fault(p, buf, &x, 0)
}

/// `struct statfs` for what `target` (an inode `ino`, or a pipe, socket
/// or anonymous descriptor) lives on: `/proc` is procfs, `/dev/pts` devpts,
/// the rest of the tree a tmpfs whose size is the host's memory budget.
fn statfs(p: &Process, ino: Option<Ino>, target: &Target) -> [u8; 120] {
    let kind = match (target, ino) {
        (_, Some(ino)) => {
            let path = if p.fs.node(ino).is_dir() {
                p.fs.path_of(ino)
            } else {
                p.fs.path_of_node(ino)
            };
            if path == b"/proc" || path.starts_with(b"/proc/") {
                0x9fa0
            } else if path == b"/dev/pts" || path.starts_with(b"/dev/pts/") {
                0x1cd1
            } else {
                0x0102_1994
            }
        }
        (Target::Pipe(_), _) => 0x5049_5045,
        (Target::Socket(_), _) => 0x534f_434b,
        (Target::Pty(_), _) => 0x1cd1,
        _ => 0x0904_1934,
    };
    statfs_of(kind)
}

fn statfs_of(kind: u64) -> [u8; 120] {
    let mut s = [0u8; 120];
    s[0..8].copy_from_slice(&kind.to_le_bytes()); // f_type
    s[8..16].copy_from_slice(&4096u64.to_le_bytes()); // f_bsize
    for (at, v) in [
        (16, 1u64 << 20),
        (24, 1 << 19),
        (32, 1 << 19),
        (40, 1 << 20),
        (48, 1 << 19),
    ] {
        s[at..at + 8].copy_from_slice(&v.to_le_bytes()); // blocks, bfree, bavail, files, ffree
    }
    s[64..72].copy_from_slice(&255u64.to_le_bytes()); // f_namelen
    s[72..80].copy_from_slice(&4096u64.to_le_bytes()); // f_frsize
    s
}

/// What `fd` refers to, for `mmap`.
pub(crate) fn mmap_source(p: &Process, fd: i32) -> Result<MmapSource, i64> {
    let description = p.fds.get(fd).ok_or(EBADF)?.clone();
    let d = description.borrow();
    let Target::Node(ino) = d.target else {
        return Err(ENODEV);
    };
    if !d.readable() {
        return Err(EACCES);
    }
    match &p.fs.node(ino).kind {
        NodeKind::File(data) => Ok(MmapSource::File {
            ino,
            data: data.clone(),
            writable: d.writable(),
        }),
        // Mapping /dev/zero gives zeroed memory.
        NodeKind::Device(Device::Zero) => Ok(MmapSource::Zero),
        _ => Err(ENODEV),
    }
}

/// What an `mmap` of a descriptor maps.
pub(crate) enum MmapSource {
    File {
        ino: Ino,
        data: Rc<Vec<u8>>,
        /// Opened for writing: shared writable mappings are allowed.
        writable: bool,
    },
    Zero,
}

/// `pipe2(fds, flags)`: a pipe's read end at `fds[0]`, write end at `fds[1]`.
fn pipe2(p: &mut Process, fds: u64, flags: u32) -> i64 {
    if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
        return EINVAL;
    }
    let (read_end, write_end) = pipe::new();
    let status = flags & O_NONBLOCK;
    let cloexec = flags & O_CLOEXEC != 0;
    let r = Rc::new(RefCell::new(Description::new(
        Target::Pipe(Rc::new(read_end)),
        status,
    )));
    let w = Rc::new(RefCell::new(Description::new(
        Target::Pipe(Rc::new(write_end)),
        O_WRONLY | status,
    )));
    let Some(rfd) = p.fds.alloc(r, cloexec, 0) else {
        return EMFILE;
    };
    let Some(wfd) = p.fds.alloc(w, cloexec, 0) else {
        p.fds.close(rfd);
        return EMFILE;
    };
    let pair = [rfd.to_le_bytes(), wfd.to_le_bytes()].concat();
    if p.mem.write(fds, &pair).is_err() {
        p.fds.close(rfd);
        p.fds.close(wfd);
        return EFAULT;
    }
    0
}

/// Whether the terminal has input a `read` would return now, pulling
/// keystrokes from the host to find out.
pub(crate) fn tty_ready(p: &mut Process, host: &mut dyn Host) -> Result<bool, SyscallResult> {
    loop {
        if p.tty.available() > 0 {
            return Ok(true);
        }
        let mut raw = [0u8; 4096];
        match host.read(0, &mut raw) {
            WOULD_BLOCK => return Ok(false),
            0 => return Ok(true), // end of input: a read returns 0
            n if n < 0 => return Err(n.into()),
            n => {
                let mut echo = Vec::new();
                let signal = p.tty.input(&raw[..n as usize], &mut echo);
                if !echo.is_empty() {
                    host.write(1, &echo);
                }
                if let Some(signal) = signal {
                    p.signal_group(p.tty_pgrp, SigInfo::kernel(signal.number() as u8));
                    return Ok(false);
                }
            }
        }
    }
}

/// Moves keystrokes the host has into the terminal, so Ctrl-C reaches the
/// foreground processes even when none of them is reading. Only for hosts
/// whose terminal `read` returns [`WOULD_BLOCK`] instead of waiting.
pub(crate) fn pump_tty(p: &mut Process, host: &mut dyn Host) {
    loop {
        let mut raw = [0u8; 4096];
        let n = host.read(0, &mut raw);
        if n == WOULD_BLOCK || n <= 0 {
            return;
        }
        let mut echo = Vec::new();
        let signal = p.tty.input(&raw[..n as usize], &mut echo);
        if !echo.is_empty() {
            host.write(1, &echo);
        }
        if let Some(signal) = signal {
            p.signal_group(p.tty_pgrp, SigInfo::kernel(signal.number() as u8));
        }
    }
}

// ---- Permissions -------------------------------------------------------------

/// `EACCES` unless the caller may access `ino` as `mask` asks.
pub(crate) fn may(p: &Process, ino: Ino, mask: u32) -> Result<(), i64> {
    if p.fs.node(ino).permitted(&p.fs.who, mask) {
        Ok(())
    } else {
        Err(EACCES)
    }
}

/// Adding a name to `dir` needs write and search permission on it.
pub(crate) fn may_create(p: &Process, dir: Ino) -> Result<(), i64> {
    may(p, dir, MAY_WRITE | MAY_EXEC)
}

/// Removing `victim`'s name from `dir`: write and search permission, and
/// in a sticky directory (`/tmp`), owning the file or the directory.
pub(crate) fn may_delete(p: &Process, dir: Ino, victim: Ino) -> Result<(), i64> {
    may_create(p, dir)?;
    let (d, v, who) = (p.fs.node(dir), p.fs.node(victim), &p.fs.who);
    if d.perm & S_ISVTX != 0 && who.uid != 0 && who.uid != v.uid && who.uid != d.uid {
        return Err(EPERM);
    }
    Ok(())
}

/// `EPERM` unless the caller owns `ino` or is root.
fn owner_or_root(p: &Process, ino: Ino) -> Result<(), i64> {
    let who = &p.fs.who;
    if who.uid == 0 || who.uid == p.fs.node(ino).uid {
        Ok(())
    } else {
        Err(EPERM)
    }
}

/// `faccessat(dirfd, path, mode, flags)`: checks with the real user and
/// group ids, or the effective ones with `AT_EACCESS`.
fn faccessat(p: &mut Process, dirfd: i32, path: u64, mode: u64, flags: u64) -> i64 {
    const AT_EACCESS: u64 = 0x200;
    if mode & !7 != 0 || flags & !(AT_EACCESS | AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return EINVAL;
    }
    let effective = std::mem::take(&mut p.fs.who);
    p.fs.who = if flags & AT_EACCESS != 0 {
        effective.clone()
    } else {
        p.task.cred.real()
    };
    let r = match lookup_at(p, dirfd, path, flags) {
        Ok(Some(ino)) => {
            let mask = mode as u32;
            if mask == 0 || p.fs.node(ino).permitted(&p.fs.who, mask) {
                0
            } else {
                EACCES
            }
        }
        Ok(None) => 0,
        Err(e) => e,
    };
    p.fs.who = effective;
    r
}

/// `unlinkat`: removes `dir/name` (a directory with `rmdir`).
pub(crate) fn unlink(p: &mut Process, dir: Ino, name: &[u8], rmdir: bool) -> i64 {
    let victim = match p.fs.lookup(dir, name, false) {
        Ok(ino) => ino,
        Err(e) => return e,
    };
    if let Err(e) = may_delete(p, dir, victim) {
        return e;
    }
    if let Err(e) = p.fs.unlink(dir, name, rmdir) {
        return e;
    }
    if !p.inotify.is_empty() {
        let is_dir = p.fs.node(victim).is_dir();
        if !is_dir {
            notify(p, victim, None, ino_events::IN_ATTRIB, 0);
        }
        if p.fs.node(victim).nlink == 0 {
            ino_events::deleted(p, victim);
        }
        let flag = if is_dir { ino_events::IN_ISDIR } else { 0 };
        notify_dir(p, dir, name, ino_events::IN_DELETE | flag, 0);
    }
    0
}

// ---- inotify events --------------------------------------------------------

/// `name` was made in `dir`.
pub(crate) fn ino_created(p: &mut Process, dir: Ino, name: &[u8], ino: Ino) {
    if p.inotify.is_empty() {
        return;
    }
    let is_dir = p.fs.node(ino).is_dir();
    let flag = if is_dir { ino_events::IN_ISDIR } else { 0 };
    notify_dir(p, dir, name, ino_events::IN_CREATE | flag, 0);
    if is_dir && p.is_machine() {
        p.host_dir_appeared(dir, name, ino);
    }
}

/// An event about entry `name` of `dir`, for watches on `dir`.
fn notify_dir(p: &mut Process, dir: Ino, name: &[u8], mask: u32, cookie: u32) {
    // Reported to the directory as its own watch with a name: a watch on
    // the directory, not on the entry.
    let none = usize::MAX;
    notify(p, none, Some((dir, name)), mask, cookie);
}

/// An event about `ino`, for watches on it and on the directory it was
/// reached through (`name`, or any directory holding it).
pub(crate) fn fs_event(p: &mut Process, ino: Ino, name: Option<&(Ino, Vec<u8>)>, mask: u32) {
    if p.inotify.is_empty() {
        return;
    }
    let found = match name {
        Some(n) => Some(n.clone()),
        None => p.fs.name_of(ino),
    };
    let flag = if p.fs.node(ino).is_dir() {
        ino_events::IN_ISDIR
    } else {
        0
    };
    match found {
        Some((dir, name)) => notify(p, ino, Some((dir, &name)), mask | flag, 0),
        None => notify(p, ino, None, mask | flag, 0),
    }
}

// ---- Closing ----------------------------------------------------------------

/// `close(fd)`: the process's POSIX record locks on the file go; when it
/// was the description's last descriptor, `inotify` hears of the close.
pub(crate) fn close_fd(p: &mut Process, fd: i32) -> i64 {
    let Some(d) = p.fds.get(fd) else {
        return EBADF;
    };
    let (target, writable, name) = {
        let d = d.borrow();
        (d.target.clone(), d.writable(), d.name.clone())
    };
    // The table's reference and this one: nothing else holds it.
    let last = Rc::strong_count(&d) == 2;
    drop(d);
    p.fds.close(fd);
    if let Target::Node(ino) = target {
        if p.locks.holds(p.pid, ino) {
            p.locks.release(p.pid, ino);
        }
        if last && !p.inotify.is_empty() {
            let mask = if writable {
                ino_events::IN_CLOSE_WRITE
            } else {
                ino_events::IN_CLOSE_NOWRITE
            };
            fs_event(p, ino, name.as_ref(), mask);
        }
    }
    0
}

/// Closes every descriptor of the running process (it exits).
pub(crate) fn close_all(p: &mut Process) {
    for fd in p.fds.open_fds() {
        close_fd(p, fd);
    }
    p.fds = FdTable::default();
}

// ---- Positioned vectors ---------------------------------------------------------

/// `preadv`/`pwritev(fd, iov, iovcnt, offset)` and the `v2` calls with
/// `flags`: offset −1 (v2 only) means the file position; `RWF_APPEND`
/// writes at the end. Other flags are hints, but unknown ones are
/// `EOPNOTSUPP`.
fn positioned(
    p: &mut Process,
    host: &mut dyn Host,
    write: bool,
    fd: i32,
    a: [u64; 6],
    flags: u64,
) -> Result<i64, SyscallResult> {
    const RWF_APPEND: u64 = 0x10;
    const KNOWN: u64 = 0x1 | 0x2 | 0x4 | 0x8 | RWF_APPEND | 0x20;
    if flags & !KNOWN != 0 {
        return Ok(EOPNOTSUPP);
    }
    let offset = a[3] as i64;
    let v2 = flags != 0 || a[5] != 0 || offset == -1;
    let at = match offset {
        -1 if v2 => None,
        o if o < 0 => return Ok(EINVAL),
        o => Some(o as u64),
    };
    let at = if write && flags & RWF_APPEND != 0 {
        match node_of(p, fd).map(|ino| p.fs.node(ino).size()) {
            Ok(size) => Some(size),
            Err(_) => at,
        }
    } else {
        at
    };
    vectored_at(p, host, write, fd, a[1], a[2], at)
}

/// [`write_fd`] for the other modules.
pub(crate) fn write_to(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    data: &[u8],
    at: Option<u64>,
) -> i64 {
    write_fd(p, host, fd, data, at)
}

/// [`read_fd`] at the position, for the other modules.
pub(crate) fn read_from(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    max: usize,
) -> Result<Vec<u8>, SyscallResult> {
    read_fd(p, host, fd, max, None)
}
