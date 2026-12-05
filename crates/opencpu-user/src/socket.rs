//! Sockets: Unix stream and datagram sockets (bound to paths, to names in
//! the abstract namespace, or unnamed pairs), TCP and UDP over loopback
//! (`127.0.0.0/8` and `::1`) inside the guest, and TCP and UDP to other
//! addresses through the host's network.
//!
//! A socket is shared by the open file descriptions that refer to it
//! (`dup`, `fork`), like a pipe. Names live in [`Names`], one table for
//! every process: Unix paths are also files of type socket in the file
//! system, abstract names and ports are only in the table, and a name is
//! free again once its socket is gone.
//!
//! A stream connection is two pipe buffers, one per direction, as a
//! `socketpair` was before. `connect` completes at once: the connection
//! waits in the listener's queue until `accept` takes it. Descriptors sent
//! with `SCM_RIGHTS` travel next to the bytes they were sent with, and a
//! read that reaches them stops there, as on Linux, so each message keeps
//! its descriptors.
//!
//! Datagrams wait in the receiver's queue with the sender's address.
//!
//! The guest sees qemu's user-mode network: its address is 10.0.2.15, the
//! host machine is 10.0.2.2 and the DNS resolver 10.0.2.3. Traffic to any
//! address that is not the guest's own goes to the host's network calls
//! ([`Host::tcp_connect`] and the others), each socket holding a handle of
//! the host's; a host without a network answers `ENETUNREACH`. Waiting on
//! such a socket retries, like waiting on a pipe, and the host waits on its
//! network when every thread waits.
//!
//! Where it differs from Linux: a listener's backlog is not
//! enforced; UDP to a closed port is dropped without an ICMP error; closed
//! TCP connections leave no `TIME_WAIT`; `SOCK_SEQPACKET` and raw sockets
//! are not supported; the guest cannot listen on the host's network, and
//! `FIONREAD` reports nothing buffered on a host connection.
//!
//! The host can also open connections into the guest
//! ([`Process::inbound_connect`]): to publish a guest server's port on the
//! machine, or to let a browser tab reach it. They arrive from 127.0.0.1,
//! as if from a program in the guest.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::rc::{Rc, Weak};

use opencpu_interp::Memory;

use crate::errno::*;
use crate::fd::{Description, O_CLOEXEC, O_NONBLOCK, Shared, Target};
use crate::files::{PIPE_FULL, pipe_read, pipe_write};
use crate::fs::{Ino, NodeKind};
use crate::host::{Host, NetStatus};
use crate::pipe;
use crate::process::{Process, UID};
use crate::signal::{SI_USER, SIGPIPE, SigInfo};
use crate::syscall::{BlockReason, SyscallResult, read_guest, write_if_nonnull, write_or_fault};

const AF_UNSPEC: u16 = 0;
const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
const SOCK_TYPE_MASK: u64 = 0xf;
const SOCK_NONBLOCK: u64 = O_NONBLOCK as u64;
const SOCK_CLOEXEC: u64 = O_CLOEXEC as u64;
const IPPROTO_TCP: u64 = 6;
const IPPROTO_UDP: u64 = 17;

const MSG_PEEK: u64 = 0x2;
const MSG_CTRUNC: u32 = 0x8;
const MSG_TRUNC: u64 = 0x20;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;

const SOL_SOCKET: u64 = 1;
const SO_TYPE: u64 = 3;
const SO_ERROR: u64 = 4;
const SO_SNDBUF: u64 = 7;
const SO_RCVBUF: u64 = 8;
const SO_LINGER: u64 = 13;
const SO_REUSEPORT: u64 = 15;
const SO_PEERCRED: u64 = 17;
const SO_RCVTIMEO: u64 = 20;
const SO_SNDTIMEO: u64 = 21;
const SO_ACCEPTCONN: u64 = 30;
const SO_PROTOCOL: u64 = 38;
const SO_DOMAIN: u64 = 39;
const SCM_RIGHTS: u32 = 1;
const SCM_CREDENTIALS: u32 = 2;
const IPPROTO_IP: u64 = 0;
const IPPROTO_IPV6: u64 = 41;
const IPV6_V6ONLY: u64 = 26;

const ENOTSOCK: i64 = -88;
const EDESTADDRREQ: i64 = -89;
const EMSGSIZE: i64 = -90;
const EPROTOTYPE: i64 = -91;
const ENOPROTOOPT: i64 = -92;
const EPROTONOSUPPORT: i64 = -93;
const ESOCKTNOSUPPORT: i64 = -94;
const EOPNOTSUPP: i64 = -95;
const EAFNOSUPPORT: i64 = -97;
const EADDRINUSE: i64 = -98;
const EADDRNOTAVAIL: i64 = -99;
const EISCONN: i64 = -106;
const EALREADY: i64 = -114;
const ENOTCONN: i64 = -107;
const ECONNREFUSED: i64 = -111;
const EINPROGRESS: i64 = -115;

/// The default send and receive buffer size Linux reports.
const BUFFER_SIZE: u32 = 212_992;
/// Datagrams a socket holds before senders wait (Unix) or lose them (UDP).
const INBOX_MESSAGES: usize = 256;
/// Largest datagram: UDP's limit over IPv4, and Unix's default buffer.
pub(crate) const MAX_UDP: usize = 65_507;
/// Ephemeral ports, Linux's default range.
const EPHEMERAL: std::ops::RangeInclusive<u16> = 32768..=60999;
/// The guest's address on the network (qemu's user-mode one).
const GUEST_IP: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 15);

pub(crate) type SocketRef = Rc<RefCell<Socket>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Domain {
    Unix,
    Inet,
    Inet6,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Stream,
    Dgram,
}

/// A socket address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Addr {
    /// An unbound Unix socket.
    Unnamed,
    /// A Unix socket's path, as bound (relative or absolute).
    Path(Vec<u8>),
    /// A name in the abstract namespace (without the leading NUL).
    Abstract(Vec<u8>),
    Inet(SocketAddr),
}

/// Who created a socket: what `SO_PEERCRED` reports to its peer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cred {
    pid: u32,
    uid: u32,
}

/// Descriptors sent with the bytes at `offset` in a stream, `len` of them.
#[derive(Debug)]
struct Rights {
    offset: u64,
    len: usize,
    fds: Vec<Shared>,
}

/// One direction of a stream connection: the pipe buffer and the
/// descriptors in flight in it.
#[derive(Debug)]
pub(crate) struct Channel {
    pub end: pipe::End,
    rights: Rc<RefCell<VecDeque<Rights>>>,
}

/// A stream connection's two directions; `shutdown` drops one or both.
#[derive(Debug)]
pub(crate) struct Stream {
    pub rx: Option<Channel>,
    pub tx: Option<Channel>,
}

/// A TCP connection or UDP socket of the host's, by its handle.
#[derive(Debug)]
struct Remote {
    handle: u64,
    /// `connect` has reported the connection open: Linux answers 0 to
    /// the first `connect` after the connection opened, `EISCONN` after.
    confirmed: bool,
    /// Where the handle goes once the socket is gone, for the next
    /// [`Process::step`] to close it (dropping has no host to call).
    closed: Rc<RefCell<Vec<u64>>>,
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.closed.borrow_mut().push(self.handle);
    }
}

#[derive(Debug)]
struct Datagram {
    from: Addr,
    data: Vec<u8>,
    fds: Vec<Shared>,
}

/// A socket.
#[derive(Debug)]
pub(crate) struct Socket {
    pub domain: Domain,
    pub kind: Kind,
    /// The name it is bound to, if any.
    local: Option<Addr>,
    /// A stream's peer once connected, a datagram socket's default
    /// destination.
    peer: Option<Addr>,
    pub stream: Option<Stream>,
    /// Connections waiting for `accept`, once listening.
    listen: Option<VecDeque<SocketRef>>,
    inbox: VecDeque<Datagram>,
    /// Counts changes of the queues, for edge-triggered `epoll`.
    pub generation: u64,
    /// Options set with `setsockopt`, by level and name.
    options: HashMap<(u64, u64), Vec<u8>>,
    cred: Cred,
    peer_cred: Option<Cred>,
    /// The other socket of an unnamed datagram pair (`socketpair`), its
    /// destination.
    pair: Option<Weak<RefCell<Socket>>>,
    /// Its connection (TCP) or socket (UDP) on the host's network.
    remote: Option<Remote>,
}

impl Socket {
    fn new(domain: Domain, kind: Kind, cred: Cred) -> Socket {
        Socket {
            domain,
            kind,
            local: None,
            peer: None,
            stream: None,
            listen: None,
            inbox: VecDeque::new(),
            generation: 0,
            options: HashMap::new(),
            cred,
            peer_cred: None,
            pair: None,
            remote: None,
        }
    }

    /// The handle of its connection or socket on the host's network.
    pub fn remote(&self) -> Option<u64> {
        self.remote.as_ref().map(|r| r.handle)
    }

    pub fn is_listening(&self) -> bool {
        self.listen.is_some()
    }

    /// Connections waiting for `accept`.
    pub fn pending(&self) -> usize {
        self.listen.as_ref().map_or(0, VecDeque::len)
    }

    /// Datagrams waiting.
    pub fn datagrams(&self) -> usize {
        self.inbox.len()
    }

    /// Bytes `FIONREAD` reports: what a stream has buffered, or the size of
    /// the next datagram.
    pub fn queued(&self) -> usize {
        match self.kind {
            Kind::Stream => self
                .stream
                .as_ref()
                .and_then(|s| s.rx.as_ref())
                .map_or(0, |rx| rx.end.buffer.borrow().data.len()),
            Kind::Dgram => self.inbox.front().map_or(0, |d| d.data.len()),
        }
    }

    fn option_int(&self, level: u64, name: u64) -> Option<i32> {
        let v = self.options.get(&(level, name))?;
        Some(i32::from_le_bytes(v.get(..4)?.try_into().ok()?))
    }

    fn v6only(&self) -> bool {
        self.option_int(IPPROTO_IPV6, IPV6_V6ONLY)
            .is_some_and(|v| v != 0)
    }

    fn inet_local(&self) -> Option<SocketAddr> {
        match self.local {
            Some(Addr::Inet(a)) => Some(a),
            _ => None,
        }
    }
}

/// The names sockets are bound to, for every process.
#[derive(Debug, Default)]
pub(crate) struct Names {
    paths: HashMap<Ino, Weak<RefCell<Socket>>>,
    abstract_names: HashMap<Vec<u8>, Weak<RefCell<Socket>>>,
    ports: HashMap<(Kind, u16), Vec<Weak<RefCell<Socket>>>>,
    next_port: u16,
    next_autobind: u32,
    /// Host handles of sockets that are gone, to close.
    pub closed: Rc<RefCell<Vec<u64>>>,
    /// Connections from outside the guest ([`Process::inbound_connect`]):
    /// the outside end of each, by id.
    inbound: HashMap<u64, Stream>,
    next_inbound: u64,
}

impl Names {
    /// The live sockets bound to `port`.
    fn on_port(&mut self, kind: Kind, port: u16) -> Vec<SocketRef> {
        let Some(list) = self.ports.get_mut(&(kind, port)) else {
            return Vec::new();
        };
        list.retain(|w| w.strong_count() > 0);
        list.iter().filter_map(Weak::upgrade).collect()
    }

    /// Whether binding `addr` would clash with a socket already bound.
    fn port_taken(&mut self, kind: Kind, addr: &SocketAddr, reuseport: bool) -> bool {
        self.on_port(kind, addr.port()).iter().any(|s| {
            let s = s.borrow();
            let Some(other) = s.inet_local() else {
                return false;
            };
            let both_reuse = reuseport && s.option_int(SOL_SOCKET, SO_REUSEPORT).unwrap_or(0) != 0;
            overlap(other.ip(), addr.ip()) && !both_reuse
        })
    }

    fn ephemeral(&mut self, kind: Kind, ip: IpAddr) -> Result<u16, i64> {
        let span = u32::from(EPHEMERAL.end() - EPHEMERAL.start()) + 1;
        for _ in 0..span {
            if !EPHEMERAL.contains(&self.next_port) {
                self.next_port = *EPHEMERAL.start();
            }
            let port = self.next_port;
            self.next_port = self.next_port.wrapping_add(1);
            if !self.port_taken(kind, &SocketAddr::new(ip, port), false) {
                return Ok(port);
            }
        }
        Err(EADDRINUSE)
    }

    fn register(&mut self, kind: Kind, port: u16, s: &SocketRef) {
        self.ports
            .entry((kind, port))
            .or_default()
            .push(Rc::downgrade(s));
    }
}

/// Whether two bound addresses claim the same traffic.
fn overlap(a: IpAddr, b: IpAddr) -> bool {
    a.is_unspecified() || b.is_unspecified() || canonical(a) == canonical(b)
}

/// An address with IPv4-mapped IPv6 addresses turned into IPv4.
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    }
}

/// Whether `ip` is the guest itself: loopback, its own address, or
/// "any" (which means the machine itself as a destination, as on Linux).
fn is_local(ip: IpAddr) -> bool {
    let ip = canonical(ip);
    ip.is_loopback() || ip.is_unspecified() || ip == IpAddr::V4(GUEST_IP)
}

/// `ip` as a socket of `domain` sees it (IPv4 as mapped IPv6 in IPv6).
fn in_domain(ip: IpAddr, domain: Domain) -> IpAddr {
    match (domain, canonical(ip)) {
        (Domain::Inet6, IpAddr::V4(v4)) => IpAddr::V6(v4.to_ipv6_mapped()),
        (_, ip) => ip,
    }
}

/// Whether a socket bound to `local` receives traffic for `dest`.
fn accepts(s: &Socket, local: SocketAddr, dest: SocketAddr) -> bool {
    if local.port() != dest.port() {
        return false;
    }
    let (bound, dest_ip) = (canonical(local.ip()), canonical(dest.ip()));
    match (s.domain, dest_ip) {
        (Domain::Inet, IpAddr::V6(_)) => false,
        (Domain::Inet6, IpAddr::V4(_)) if s.v6only() => false,
        _ => local.ip().is_unspecified() || bound == dest_ip,
    }
}

// ---- Descriptors and addresses --------------------------------------

fn creds(p: &Process) -> Cred {
    Cred {
        pid: p.pid,
        uid: UID as u32,
    }
}

fn description(s: SocketRef, flags: u64) -> Shared {
    Rc::new(RefCell::new(Description::new(
        Target::Socket(s),
        (flags & SOCK_NONBLOCK) as u32 | 2, // O_RDWR
    )))
}

/// The socket `fd` refers to, and whether it is non-blocking.
fn socket_of(p: &Process, fd: i32) -> Result<(SocketRef, bool), i64> {
    let description = p.fds.get(fd).ok_or(EBADF)?;
    let d = description.borrow();
    match &d.target {
        Target::Socket(s) => Ok((Rc::clone(s), d.flags & O_NONBLOCK != 0)),
        _ => Err(ENOTSOCK),
    }
}

/// Reads a `sockaddr` of `len` bytes for a socket of `domain`.
fn read_addr(p: &mut Process, addr: u64, len: u64, domain: Domain) -> Result<Addr, i64> {
    if (len as i32) < 0 || len > 128 {
        return Err(EINVAL);
    }
    let b = read_guest(p, addr, len)?;
    if b.len() < 2 {
        return Err(EINVAL);
    }
    let family = u16::from_le_bytes([b[0], b[1]]);
    match domain {
        Domain::Unix => {
            if family != AF_UNIX {
                return Err(EINVAL);
            }
            let path = &b[2..];
            if path.is_empty() {
                Ok(Addr::Unnamed)
            } else if path[0] == 0 {
                Ok(Addr::Abstract(path[1..].to_vec()))
            } else {
                let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                Ok(Addr::Path(path[..end].to_vec()))
            }
        }
        Domain::Inet => {
            if family == AF_UNSPEC && b.len() >= 2 {
                return Ok(Addr::Unnamed);
            }
            if b.len() < 16 {
                return Err(EINVAL);
            }
            if family != AF_INET {
                return Err(EAFNOSUPPORT);
            }
            let port = u16::from_be_bytes([b[2], b[3]]);
            let ip = Ipv4Addr::new(b[4], b[5], b[6], b[7]);
            Ok(Addr::Inet(SocketAddr::V4(SocketAddrV4::new(ip, port))))
        }
        Domain::Inet6 => {
            if family == AF_UNSPEC {
                return Ok(Addr::Unnamed);
            }
            if b.len() < 24 {
                return Err(EINVAL);
            }
            if family != AF_INET6 {
                return Err(EAFNOSUPPORT);
            }
            let port = u16::from_be_bytes([b[2], b[3]]);
            let ip: [u8; 16] = b[8..24].try_into().unwrap();
            Ok(Addr::Inet(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(ip),
                port,
                0,
                0,
            ))))
        }
    }
}

/// The `sockaddr` bytes of an address.
fn addr_bytes(a: &Addr, domain: Domain) -> Vec<u8> {
    let mut b = Vec::new();
    match a {
        Addr::Unnamed if domain == Domain::Unix => b.extend(AF_UNIX.to_le_bytes()),
        Addr::Unnamed => {
            let any = match domain {
                Domain::Inet6 => SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0),
                _ => SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0),
            };
            return addr_bytes(&Addr::Inet(any), domain);
        }
        Addr::Path(path) => {
            b.extend(AF_UNIX.to_le_bytes());
            b.extend(path);
            b.push(0);
        }
        Addr::Abstract(name) => {
            b.extend(AF_UNIX.to_le_bytes());
            b.push(0);
            b.extend(name);
        }
        Addr::Inet(sa) => match (domain, sa) {
            (Domain::Inet6, _) | (_, SocketAddr::V6(_)) => {
                b.extend(AF_INET6.to_le_bytes());
                b.extend(sa.port().to_be_bytes());
                b.extend(0u32.to_le_bytes());
                let ip = match in_domain(sa.ip(), Domain::Inet6) {
                    IpAddr::V6(v6) => v6,
                    IpAddr::V4(v4) => v4.to_ipv6_mapped(),
                };
                b.extend(ip.octets());
                b.extend(0u32.to_le_bytes());
            }
            (_, SocketAddr::V4(v4)) => {
                b.extend(AF_INET.to_le_bytes());
                b.extend(v4.port().to_be_bytes());
                b.extend(v4.ip().octets());
                b.extend([0u8; 8]);
            }
        },
    }
    b
}

/// Writes an address to `addr`, which has room for `*len` bytes, and sets
/// `*len` to its full size (what Linux does with a short buffer).
fn write_addr(p: &mut Process, addr: u64, len: u64, bytes: &[u8]) -> Result<(), i64> {
    if addr == 0 || len == 0 {
        return Ok(());
    }
    let room = read_guest(p, len, 4)?;
    let room = i32::from_le_bytes(room.try_into().unwrap());
    if room < 0 {
        return Err(EINVAL);
    }
    let n = (room as usize).min(bytes.len());
    p.mem.write(addr, &bytes[..n]).map_err(|_| EFAULT)?;
    p.mem
        .write(len, &(bytes.len() as u32).to_le_bytes())
        .map_err(|_| EFAULT)
}

/// The Unix socket bound to `addr`.
fn unix_target(p: &mut Process, addr: &Addr) -> Result<SocketRef, i64> {
    let weak = match addr {
        Addr::Path(path) => {
            let ino = p.fs.lookup(p.cwd, path, true)?;
            if !matches!(p.fs.node(ino).kind, NodeKind::Socket) {
                return Err(ECONNREFUSED);
            }
            p.names.paths.get(&ino).cloned()
        }
        Addr::Abstract(name) => p.names.abstract_names.get(name).cloned(),
        _ => return Err(EINVAL),
    };
    weak.and_then(|w| w.upgrade()).ok_or(ECONNREFUSED)
}

/// A destination on this machine as an address sockets are bound to:
/// 0.0.0.0 and :: mean the machine itself, as on Linux.
fn local_dest(sa: SocketAddr) -> SocketAddr {
    match sa.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), sa.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(Ipv6Addr::LOCALHOST.into(), sa.port())
        }
        _ => sa,
    }
}

/// An address on the host's network as the host takes it (IPv4-mapped
/// IPv6 addresses as IPv4).
fn outside(sa: SocketAddr) -> SocketAddr {
    SocketAddr::new(canonical(sa.ip()), sa.port())
}

/// A new handle's holder, closed through `p.names` when dropped.
fn remote(p: &Process, handle: u64) -> Remote {
    Remote {
        handle,
        confirmed: false,
        closed: Rc::clone(&p.names.closed),
    }
}

/// What the host says of a socket's connection, if it has one.
fn remote_status(host: &mut dyn Host, s: &SocketRef) -> Option<NetStatus> {
    let handle = s.borrow().remote()?;
    Some(host.net_poll(handle))
}

/// Writes to a host connection the way `pipe_write` writes to a pipe: a
/// blocking write that only partly fits records its progress and returns
/// `PIPE_FULL` to be retried for the rest.
fn remote_write(
    p: &mut Process,
    host: &mut dyn Host,
    handle: u64,
    data: &[u8],
    nonblock: bool,
    sigpipe: bool,
) -> i64 {
    match host.net_send(handle, data, None) {
        EAGAIN if nonblock => EAGAIN,
        EAGAIN => PIPE_FULL,
        EPIPE => {
            if sigpipe {
                p.signal_self(SigInfo::sender(SIGPIPE, SI_USER, p.pid));
            }
            EPIPE
        }
        n if n < 0 => n,
        n if !nonblock && (n as usize) < data.len() => {
            p.write_progress += n as usize;
            PIPE_FULL
        }
        n => n,
    }
}

/// Gives an unbound internet socket an ephemeral port on `ip`.
fn autobind(p: &mut Process, s: &SocketRef, ip: IpAddr) -> Result<SocketAddr, i64> {
    if let Some(a) = s.borrow().inet_local() {
        return Ok(a);
    }
    let (kind, domain) = {
        let s = s.borrow();
        (s.kind, s.domain)
    };
    let ip = in_domain(ip, domain);
    let port = p.names.ephemeral(kind, ip)?;
    let a = SocketAddr::new(ip, port);
    s.borrow_mut().local = Some(Addr::Inet(a));
    p.names.register(kind, port, s);
    Ok(a)
}

// ---- Creating, naming, connecting -----------------------------------

/// `socket(domain, type, protocol)`.
pub(crate) fn socket(p: &mut Process, domain: u64, kind: u64, protocol: u64) -> i64 {
    let domain = match domain as u16 {
        AF_UNIX => Domain::Unix,
        AF_INET => Domain::Inet,
        AF_INET6 => Domain::Inet6,
        _ => return EAFNOSUPPORT,
    };
    let Ok(kind_and_flags) = sock_kind(kind) else {
        return EINVAL;
    };
    let Some(k) = kind_and_flags else {
        return ESOCKTNOSUPPORT;
    };
    let protocol_ok = match (domain, k) {
        (Domain::Unix, _) => protocol == 0 || protocol == u64::from(AF_UNIX),
        (_, Kind::Stream) => protocol == 0 || protocol == IPPROTO_TCP,
        (_, Kind::Dgram) => protocol == 0 || protocol == IPPROTO_UDP,
    };
    if !protocol_ok {
        return EPROTONOSUPPORT;
    }
    let d = description(
        Rc::new(RefCell::new(Socket::new(domain, k, creds(p)))),
        kind,
    );
    p.fds
        .alloc(d, kind & SOCK_CLOEXEC != 0, 0)
        .map_or(EMFILE, i64::from)
}

/// The kind in a `type` argument, `None` for an unsupported one, or an
/// error for unknown flags.
fn sock_kind(kind: u64) -> Result<Option<Kind>, ()> {
    if kind & !(SOCK_TYPE_MASK | SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(());
    }
    Ok(match kind & SOCK_TYPE_MASK {
        SOCK_STREAM => Some(Kind::Stream),
        SOCK_DGRAM => Some(Kind::Dgram),
        _ => None,
    })
}

/// `socketpair(domain, type, protocol, sv)`.
pub(crate) fn socketpair(p: &mut Process, domain: u64, kind: u64, sv: u64) -> i64 {
    if domain != u64::from(AF_UNIX) {
        return if domain == u64::from(AF_INET) || domain == u64::from(AF_INET6) {
            EOPNOTSUPP
        } else {
            EAFNOSUPPORT
        };
    }
    let k = match sock_kind(kind) {
        Err(()) => return EINVAL,
        Ok(None) => return EOPNOTSUPP,
        Ok(Some(k)) => k,
    };
    let cred = creds(p);
    let (mut a, mut b) = (
        Socket::new(Domain::Unix, k, cred),
        Socket::new(Domain::Unix, k, cred),
    );
    a.peer_cred = Some(cred);
    b.peer_cred = Some(cred);
    a.peer = Some(Addr::Unnamed);
    b.peer = Some(Addr::Unnamed);
    if k == Kind::Stream {
        let (sa, sb) = connected_streams();
        a.stream = Some(sa);
        b.stream = Some(sb);
    }
    let cloexec = kind & SOCK_CLOEXEC != 0;
    let (a, b) = (Rc::new(RefCell::new(a)), Rc::new(RefCell::new(b)));
    if k == Kind::Dgram {
        // Each one's default destination is the other.
        a.borrow_mut().pair = Some(Rc::downgrade(&b));
        b.borrow_mut().pair = Some(Rc::downgrade(&a));
    }
    let (da, db) = (description(a, kind), description(b, kind));
    let Some(fa) = p.fds.alloc(da, cloexec, 0) else {
        return EMFILE;
    };
    let Some(fb) = p.fds.alloc(db, cloexec, 0) else {
        p.fds.close(fa);
        return EMFILE;
    };
    let pair = [fa.to_le_bytes(), fb.to_le_bytes()].concat();
    if p.mem.write(sv, &pair).is_err() {
        p.fds.close(fa);
        p.fds.close(fb);
        return EFAULT;
    }
    0
}

/// The two ends of a new stream connection.
fn connected_streams() -> (Stream, Stream) {
    let (a_rx, b_tx) = pipe::new();
    let (b_rx, a_tx) = pipe::new();
    let (to_a, to_b) = (Rc::default(), Rc::default());
    (
        Stream {
            rx: Some(Channel {
                end: a_rx,
                rights: Rc::clone(&to_a),
            }),
            tx: Some(Channel {
                end: a_tx,
                rights: Rc::clone(&to_b),
            }),
        },
        Stream {
            rx: Some(Channel {
                end: b_rx,
                rights: to_b,
            }),
            tx: Some(Channel {
                end: b_tx,
                rights: to_a,
            }),
        },
    )
}

/// The other socket of an unnamed datagram pair.
fn pair_peer(s: &SocketRef) -> Option<SocketRef> {
    s.borrow().pair.as_ref().and_then(Weak::upgrade)
}

/// `bind(fd, addr, len)`.
pub(crate) fn bind(p: &mut Process, fd: i32, addr: u64, len: u64) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let (domain, kind) = {
        let b = s.borrow();
        (b.domain, b.kind)
    };
    let a = match read_addr(p, addr, len, domain) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if s.borrow().local.is_some() {
        return EINVAL;
    }
    match a {
        Addr::Unnamed if domain == Domain::Unix => {
            // Autobind: a fresh name in the abstract namespace.
            let name = loop {
                p.names.next_autobind = (p.names.next_autobind + 1) & 0xfffff;
                let name = format!("{:05x}", p.names.next_autobind).into_bytes();
                if !p
                    .names
                    .abstract_names
                    .get(&name)
                    .is_some_and(|w| w.strong_count() > 0)
                {
                    break name;
                }
            };
            p.names
                .abstract_names
                .insert(name.clone(), Rc::downgrade(&s));
            s.borrow_mut().local = Some(Addr::Abstract(name));
            0
        }
        Addr::Unnamed => EAFNOSUPPORT,
        Addr::Path(path) => {
            let (dir, name) = match p.fs.lookup_parent(p.cwd, &path) {
                Ok(x) => x,
                Err(e) => return e,
            };
            let perm = 0o777 & !p.umask;
            let ino = match p.fs.create(dir, &name, NodeKind::Socket, perm) {
                Ok(ino) => ino,
                Err(e) if e == EEXIST => return EADDRINUSE,
                Err(e) => return e,
            };
            let node = p.fs.node_mut(ino);
            node.uid = UID as u32;
            node.gid = UID as u32;
            p.names.paths.insert(ino, Rc::downgrade(&s));
            s.borrow_mut().local = Some(Addr::Path(path));
            0
        }
        Addr::Abstract(name) => {
            if p.names
                .abstract_names
                .get(&name)
                .is_some_and(|w| w.strong_count() > 0)
            {
                return EADDRINUSE;
            }
            p.names
                .abstract_names
                .insert(name.clone(), Rc::downgrade(&s));
            s.borrow_mut().local = Some(Addr::Abstract(name));
            0
        }
        Addr::Inet(sa) => {
            if !is_local(sa.ip()) {
                return EADDRNOTAVAIL;
            }
            let reuseport = s.borrow().option_int(SOL_SOCKET, SO_REUSEPORT).unwrap_or(0) != 0;
            let port = if sa.port() == 0 {
                match p.names.ephemeral(kind, sa.ip()) {
                    Ok(port) => port,
                    Err(e) => return e,
                }
            } else if p.names.port_taken(kind, &sa, reuseport) {
                return EADDRINUSE;
            } else {
                sa.port()
            };
            s.borrow_mut().local = Some(Addr::Inet(SocketAddr::new(sa.ip(), port)));
            p.names.register(kind, port, &s);
            0
        }
    }
}

/// `listen(fd, backlog)`. The backlog is not enforced.
pub(crate) fn listen(p: &mut Process, fd: i32) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let (domain, kind, bound, connected) = {
        let b = s.borrow();
        (
            b.domain,
            b.kind,
            b.local.is_some(),
            b.stream.is_some() || b.remote.is_some(),
        )
    };
    if kind != Kind::Stream {
        return EOPNOTSUPP;
    }
    if connected {
        return EINVAL;
    }
    if !bound {
        if domain == Domain::Unix {
            return EINVAL;
        }
        let any = match domain {
            Domain::Inet6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        if let Err(e) = autobind(p, &s, any) {
            return e;
        }
    }
    let cred = creds(p);
    let mut b = s.borrow_mut();
    b.cred = cred;
    b.listen.get_or_insert_with(VecDeque::new);
    0
}

/// `connect(fd, addr, len)`.
pub(crate) fn connect(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    addr: u64,
    len: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    let (domain, kind) = {
        let b = s.borrow();
        (b.domain, b.kind)
    };
    if kind == Kind::Stream && s.borrow().remote.is_some() {
        // Again, while (or after) a host connection opens.
        return connect_pending(host, &s, nonblock);
    }
    let a = read_addr(p, addr, len, domain)?;
    Ok(match kind {
        Kind::Dgram => connect_dgram(p, &s, a),
        Kind::Stream => {
            {
                let b = s.borrow();
                if b.stream.is_some() {
                    return Ok(EISCONN);
                }
                if b.listen.is_some() {
                    return Ok(EINVAL);
                }
            }
            if let Addr::Inet(sa) = a
                && !is_local(sa.ip())
            {
                return connect_remote(p, host, &s, sa, nonblock);
            }
            match connect_stream(p, &s, a) {
                // A TCP connection is never complete when a non-blocking
                // connect returns, even over loopback.
                Ok(()) if nonblock && domain != Domain::Unix => EINPROGRESS,
                Ok(()) => 0,
                Err(e) => e,
            }
        }
    })
}

/// Opens a TCP connection on the host's network, from the guest's address.
fn connect_remote(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    dest: SocketAddr,
    nonblock: bool,
) -> Result<i64, SyscallResult> {
    if let Err(e) = autobind(p, s, GUEST_IP.into()) {
        return Ok(e);
    }
    let handle = match host.tcp_connect(outside(dest)) {
        Ok(h) => h,
        Err(e) => return Ok(e),
    };
    let mut b = s.borrow_mut();
    let domain = b.domain;
    b.remote = Some(remote(p, handle));
    b.peer = Some(Addr::Inet(SocketAddr::new(
        in_domain(dest.ip(), domain),
        dest.port(),
    )));
    b.generation += 1;
    drop(b);
    if nonblock {
        return Ok(EINPROGRESS);
    }
    connect_pending(host, s, false)
}

/// `connect` on a socket whose host connection was started: a blocking
/// one waits for it to open; after a non-blocking one, `EALREADY` while
/// it opens, then 0 once and `EISCONN` after, as on Linux. A connection
/// that failed reports its error once and leaves the socket unconnected.
fn connect_pending(
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
) -> Result<i64, SyscallResult> {
    let status = remote_status(host, s).expect("a host connection");
    let mut b = s.borrow_mut();
    if status.error != 0 {
        b.remote = None;
        b.peer = None;
        b.generation += 1;
        return Ok(status.error);
    }
    let r = b.remote.as_mut().expect("checked above");
    if status.connected {
        return Ok(if std::mem::replace(&mut r.confirmed, true) {
            EISCONN
        } else {
            0
        });
    }
    if nonblock {
        return Ok(EALREADY);
    }
    Err(SyscallResult::Block(BlockReason::Retry))
}

fn connect_dgram(p: &mut Process, s: &SocketRef, a: Addr) -> i64 {
    let domain = s.borrow().domain;
    match a {
        Addr::Unnamed => {
            // AF_UNSPEC dissolves the association.
            s.borrow_mut().peer = None;
            0
        }
        Addr::Path(_) | Addr::Abstract(_) => match unix_target(p, &a) {
            Ok(t) if t.borrow().kind != Kind::Dgram => EPROTOTYPE,
            Ok(_) => {
                s.borrow_mut().peer = Some(a);
                0
            }
            Err(e) => e,
        },
        Addr::Inet(sa) => {
            let dest = if is_local(sa.ip()) {
                local_dest(sa)
            } else {
                sa
            };
            let from = if is_local(dest.ip()) {
                dest.ip()
            } else {
                GUEST_IP.into()
            };
            if let Err(e) = autobind(p, s, from) {
                return e;
            }
            s.borrow_mut().peer = Some(Addr::Inet(SocketAddr::new(
                in_domain(dest.ip(), domain),
                dest.port(),
            )));
            0
        }
    }
}

/// Connects a stream socket: a new connection waits in the listener's
/// queue.
fn connect_stream(p: &mut Process, s: &SocketRef, a: Addr) -> Result<(), i64> {
    let domain = s.borrow().domain;
    let (listener, server_local, client_peer) = match &a {
        Addr::Unnamed => return Err(EINVAL),
        Addr::Path(_) | Addr::Abstract(_) => {
            let t = unix_target(p, &a)?;
            if t.borrow().kind != Kind::Stream {
                return Err(EPROTOTYPE);
            }
            let local = t.borrow().local.clone();
            (t, local, a.clone())
        }
        Addr::Inet(sa) => {
            let dest = local_dest(*sa);
            let listener = p
                .names
                .on_port(Kind::Stream, dest.port())
                .into_iter()
                .find(|l| {
                    let l = l.borrow();
                    l.listen.is_some() && l.inet_local().is_some_and(|la| accepts(&l, la, dest))
                })
                .ok_or(ECONNREFUSED)?;
            autobind(p, s, dest.ip())?;
            let ldomain = listener.borrow().domain;
            let server_local =
                Addr::Inet(SocketAddr::new(in_domain(dest.ip(), ldomain), dest.port()));
            let client_peer =
                Addr::Inet(SocketAddr::new(in_domain(dest.ip(), domain), dest.port()));
            (listener, Some(server_local), client_peer)
        }
    };
    if listener.borrow().listen.is_none() {
        return Err(ECONNREFUSED);
    }
    let (client_end, server_end) = connected_streams();
    let ldomain = listener.borrow().domain;
    let client_local = s.borrow().local.clone().unwrap_or(Addr::Unnamed);
    let server_peer = match &client_local {
        Addr::Inet(sa) => Addr::Inet(SocketAddr::new(in_domain(sa.ip(), ldomain), sa.port())),
        other => other.clone(),
    };
    let mut server = Socket::new(ldomain, Kind::Stream, listener.borrow().cred);
    server.local = server_local;
    server.peer = Some(server_peer);
    server.peer_cred = Some(s.borrow().cred);
    server.stream = Some(server_end);
    {
        let mut c = s.borrow_mut();
        c.stream = Some(client_end);
        c.peer = Some(client_peer);
        c.peer_cred = Some(listener.borrow().cred);
        c.generation += 1;
    }
    let mut l = listener.borrow_mut();
    l.listen
        .as_mut()
        .expect("checked above")
        .push_back(Rc::new(RefCell::new(server)));
    l.generation += 1;
    Ok(())
}

/// `accept4(fd, addr, len, flags)` (`accept` with no flags).
pub(crate) fn accept(
    p: &mut Process,
    fd: i32,
    addr: u64,
    len: u64,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    if flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Ok(EINVAL);
    }
    let conn = {
        let mut b = s.borrow_mut();
        let Some(queue) = b.listen.as_mut() else {
            return Ok(EINVAL);
        };
        match queue.pop_front() {
            Some(c) => {
                b.generation += 1;
                c
            }
            None if nonblock => return Ok(EAGAIN),
            None => return Err(SyscallResult::Block(BlockReason::Retry)),
        }
    };
    let (peer, domain) = {
        let c = conn.borrow();
        (c.peer.clone().unwrap_or(Addr::Unnamed), c.domain)
    };
    let d = description(conn, flags);
    let Some(new) = p.fds.alloc(d, flags & SOCK_CLOEXEC != 0, 0) else {
        return Ok(EMFILE);
    };
    if let Err(e) = write_addr(p, addr, len, &addr_bytes(&peer, domain)) {
        p.fds.close(new);
        return Ok(e);
    }
    Ok(i64::from(new))
}

// ---- Sending and receiving ------------------------------------------

/// What one receive returned.
struct Received {
    data: Vec<u8>,
    /// The datagram's whole length (more than `data` when cut short).
    full: usize,
    from: Option<Addr>,
    fds: Vec<Shared>,
    truncated: bool,
}

/// Sends `data` (and descriptors) on `s`, to `dest` or its peer.
#[allow(clippy::too_many_arguments)]
fn send(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
    data: &[u8],
    dest: Option<Addr>,
    fds: Vec<Shared>,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
    let (kind, domain) = {
        let b = s.borrow();
        (b.kind, b.domain)
    };
    if !fds.is_empty() && domain != Domain::Unix {
        return Ok(EINVAL);
    }
    match kind {
        Kind::Stream => send_stream(p, host, s, nonblock, data, fds, flags),
        Kind::Dgram => send_dgram(p, host, s, nonblock, data, dest, fds),
    }
}

fn send_stream(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
    data: &[u8],
    fds: Vec<Shared>,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let sigpipe = flags & MSG_NOSIGNAL == 0;
    let remote_handle = s.borrow().remote();
    if let Some(handle) = remote_handle {
        let done = p.write_progress.min(data.len());
        s.borrow_mut().generation += 1;
        return match remote_write(p, host, handle, &data[done..], nonblock, sigpipe) {
            PIPE_FULL => Err(SyscallResult::Block(BlockReason::Retry)),
            n if n < 0 => {
                p.write_progress = 0;
                Ok(if done > 0 { done as i64 } else { n })
            }
            n => {
                p.write_progress = 0;
                Ok(done as i64 + n)
            }
        };
    }
    let b = s.borrow();
    let pipe_err = |p: &mut Process| {
        if sigpipe {
            p.signal_self(SigInfo::sender(SIGPIPE, SI_USER, p.pid));
        }
        Ok(EPIPE)
    };
    let Some(stream) = &b.stream else {
        if b.domain == Domain::Unix {
            return Ok(ENOTCONN);
        }
        drop(b);
        return pipe_err(p);
    };
    let Some(tx) = &stream.tx else {
        drop(b);
        return pipe_err(p);
    };
    let done = p.write_progress.min(data.len());
    let start = {
        let buf = tx.end.buffer.borrow();
        buf.consumed + buf.data.len() as u64
    };
    match pipe_write(p, &tx.end, &data[done..], nonblock, sigpipe) {
        PIPE_FULL => {
            if done == 0 && !fds.is_empty() {
                // The descriptors go with the first part.
                tx.rights.borrow_mut().push_back(Rights {
                    offset: start,
                    len: data.len(),
                    fds,
                });
            }
            Err(SyscallResult::Block(BlockReason::Retry))
        }
        n if n < 0 => {
            p.write_progress = 0;
            Ok(if done > 0 { done as i64 } else { n })
        }
        n => {
            if done == 0 && !fds.is_empty() {
                tx.rights.borrow_mut().push_back(Rights {
                    offset: start,
                    len: n as usize,
                    fds,
                });
            }
            p.write_progress = 0;
            Ok(done as i64 + n)
        }
    }
}

fn send_dgram(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
    data: &[u8],
    dest: Option<Addr>,
    fds: Vec<Shared>,
) -> Result<i64, SyscallResult> {
    let (domain, peer) = {
        let b = s.borrow();
        (b.domain, b.peer.clone())
    };
    let dest = match dest.or(peer) {
        Some(Addr::Unnamed) | None if domain == Domain::Unix => match pair_peer(s) {
            Some(t) => return deliver_unix(s, &t, nonblock, data, fds),
            None => return Ok(ENOTCONN),
        },
        Some(Addr::Unnamed) | None => return Ok(EDESTADDRREQ),
        Some(d) => d,
    };
    match dest {
        Addr::Inet(sa) => {
            if data.len() > MAX_UDP {
                return Ok(EMSGSIZE);
            }
            if !is_local(sa.ip()) {
                return send_remote(p, host, s, nonblock, data, sa);
            }
            let dest = local_dest(sa);
            let from = match autobind(p, s, dest.ip()) {
                Ok(a) => a,
                Err(e) => return Ok(e),
            };
            let receiver = p
                .names
                .on_port(Kind::Dgram, dest.port())
                .into_iter()
                .find(|r| {
                    let r = r.borrow();
                    r.inet_local().is_some_and(|la| accepts(&r, la, dest))
                });
            if let Some(r) = receiver {
                let mut r = r.borrow_mut();
                let rdomain = r.domain;
                let from = SocketAddr::new(in_domain(from.ip(), rdomain), from.port());
                // A connected receiver takes datagrams from its peer only.
                let wanted = match &r.peer {
                    Some(Addr::Inet(pa)) => *pa == from,
                    _ => true,
                };
                if wanted && r.inbox.len() < INBOX_MESSAGES {
                    r.inbox.push_back(Datagram {
                        from: Addr::Inet(from),
                        data: data.to_vec(),
                        fds,
                    });
                    r.generation += 1;
                }
            }
            Ok(data.len() as i64)
        }
        unix => {
            let t = match unix_target(p, &unix) {
                Ok(t) => t,
                Err(e) => return Ok(e),
            };
            deliver_unix(s, &t, nonblock, data, fds)
        }
    }
}

/// Sends a datagram on the host's network, from the guest's address
/// through the socket's host UDP socket (opened on first use).
fn send_remote(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
    data: &[u8],
    dest: SocketAddr,
) -> Result<i64, SyscallResult> {
    if let Err(e) = autobind(p, s, GUEST_IP.into()) {
        return Ok(e);
    }
    let existing = s.borrow().remote();
    let handle = match existing {
        Some(h) => h,
        None => match host.udp_open() {
            Ok(h) => {
                s.borrow_mut().remote = Some(remote(p, h));
                h
            }
            Err(e) => return Ok(e),
        },
    };
    match host.net_send(handle, data, Some(outside(dest))) {
        EAGAIN if !nonblock => Err(SyscallResult::Block(BlockReason::Retry)),
        n => Ok(n),
    }
}

fn deliver_unix(
    s: &SocketRef,
    t: &SocketRef,
    nonblock: bool,
    data: &[u8],
    fds: Vec<Shared>,
) -> Result<i64, SyscallResult> {
    if data.len() > BUFFER_SIZE as usize {
        return Ok(EMSGSIZE);
    }
    let from = s.borrow().local.clone().unwrap_or(Addr::Unnamed);
    if t.borrow().kind != Kind::Dgram {
        return Ok(EPROTOTYPE);
    }
    if !Rc::ptr_eq(s, t) {
        // A connected receiver takes datagrams from its peer only.
        if let Some(peer) = &t.borrow().peer
            && *peer != Addr::Unnamed
            && *peer != from
        {
            return Ok(EPERM);
        }
    }
    let mut r = t.borrow_mut();
    if r.inbox.len() >= INBOX_MESSAGES {
        return if nonblock {
            Ok(EAGAIN)
        } else {
            Err(SyscallResult::Block(BlockReason::Retry))
        };
    }
    r.inbox.push_back(Datagram {
        from,
        data: data.to_vec(),
        fds,
    });
    r.generation += 1;
    Ok(data.len() as i64)
}

/// Receives up to `max` bytes from `s`.
fn recv(
    host: &mut dyn Host,
    s: &SocketRef,
    nonblock: bool,
    max: usize,
    flags: u64,
) -> Result<Received, SyscallResult> {
    let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
    let peek = flags & MSG_PEEK != 0;
    let kind = s.borrow().kind;
    let wait = || {
        Err(if nonblock {
            EAGAIN.into()
        } else {
            SyscallResult::Block(BlockReason::Retry)
        })
    };
    match kind {
        Kind::Stream if s.borrow().remote.is_some() => {
            let handle = s.borrow().remote().expect("checked above");
            let mut data = vec![0; max];
            let (n, _) = host.net_recv(handle, &mut data, peek);
            // Each try counts as a change, so that edge-triggered `epoll`
            // reports data that arrives after a read found none.
            s.borrow_mut().generation += 1;
            match n {
                EAGAIN => wait(),
                n if n < 0 => Err(n.into()),
                n => {
                    data.truncate(n as usize);
                    Ok(Received {
                        full: data.len(),
                        data,
                        from: None,
                        fds: Vec::new(),
                        truncated: false,
                    })
                }
            }
        }
        Kind::Stream => {
            let b = s.borrow();
            let Some(stream) = &b.stream else {
                return Err(ENOTCONN.into());
            };
            let from = if b.domain == Domain::Unix {
                Some(b.peer.clone().unwrap_or(Addr::Unnamed))
            } else {
                None
            };
            let Some(rx) = &stream.rx else {
                return Ok(Received {
                    data: Vec::new(),
                    full: 0,
                    from,
                    fds: Vec::new(),
                    truncated: false,
                });
            };
            // Stop at descriptors: a message that carries them is read
            // alone, with them.
            let consumed = rx.end.buffer.borrow().consumed;
            let mut rights = rx.rights.borrow_mut();
            // Drop the records of messages read to the end.
            while rights
                .front()
                .is_some_and(|r| r.offset + r.len as u64 <= consumed)
            {
                rights.pop_front();
            }
            let (limit, carries) = match rights.front() {
                Some(r) if r.offset <= consumed => {
                    (max.min(r.len - (consumed - r.offset) as usize), true)
                }
                Some(r) => (max.min((r.offset - consumed) as usize), false),
                None => (max, false),
            };
            let data = pipe_read(&rx.end, limit, nonblock, peek)?;
            let mut fds = Vec::new();
            if carries && !peek && !data.is_empty() {
                let r = rights.front_mut().expect("checked above");
                fds = std::mem::take(&mut r.fds);
                if consumed + data.len() as u64 >= r.offset + r.len as u64 {
                    rights.pop_front();
                }
            }
            Ok(Received {
                full: data.len(),
                data,
                from,
                fds,
                truncated: false,
            })
        }
        Kind::Dgram => {
            let (empty, remote_handle) = {
                let b = s.borrow();
                (b.inbox.is_empty(), b.remote())
            };
            if empty && let Some(handle) = remote_handle {
                return recv_remote(host, s, handle, max, peek).or_else(|e| match e {
                    EAGAIN => wait(),
                    e => Err(e.into()),
                });
            }
            let mut b = s.borrow_mut();
            let Some(front) = b.inbox.front() else {
                return wait();
            };
            let full = front.data.len();
            let n = max.min(full);
            let data = front.data[..n].to_vec();
            let from = Some(front.from.clone());
            let fds = if peek {
                Vec::new()
            } else {
                b.generation += 1;
                b.inbox.pop_front().expect("checked above").fds
            };
            Ok(Received {
                data,
                full,
                from,
                fds,
                truncated: n < full,
            })
        }
    }
}

/// Receives a datagram from the host's network. A connected socket takes
/// datagrams from its peer only: others are dropped.
fn recv_remote(
    host: &mut dyn Host,
    s: &SocketRef,
    handle: u64,
    max: usize,
    peek: bool,
) -> Result<Received, i64> {
    let (domain, peer) = {
        let mut b = s.borrow_mut();
        b.generation += 1;
        (b.domain, b.peer.clone())
    };
    let mut buf = vec![0; MAX_UDP + 1];
    loop {
        let (n, from) = host.net_recv(handle, &mut buf, peek);
        if n < 0 {
            return Err(n);
        }
        let from = from.map_or(Addr::Unnamed, |a| {
            Addr::Inet(SocketAddr::new(in_domain(a.ip(), domain), a.port()))
        });
        if let Some(Addr::Inet(_)) = peer
            && Some(&from) != peer.as_ref()
        {
            if peek {
                // Drop it so the peek can see past it.
                host.net_recv(handle, &mut buf, false);
            }
            continue;
        }
        let full = n as usize;
        let data = buf[..full.min(max)].to_vec();
        return Ok(Received {
            truncated: data.len() < full,
            data,
            full,
            from: Some(from),
            fds: Vec::new(),
        });
    }
}

/// `read` on a socket.
pub(crate) fn read(
    host: &mut dyn Host,
    s: &SocketRef,
    max: usize,
    nonblock: bool,
) -> Result<Vec<u8>, SyscallResult> {
    Ok(recv(host, s, nonblock, max, 0)?.data)
}

/// `write` on a socket. For a stream, the caller has already left out
/// what an earlier, blocked attempt wrote (`write_progress`), as for a
/// pipe.
pub(crate) fn write(
    p: &mut Process,
    host: &mut dyn Host,
    s: &SocketRef,
    data: &[u8],
    nonblock: bool,
) -> i64 {
    if s.borrow().kind == Kind::Dgram {
        return match send_dgram(p, host, s, nonblock, data, None, Vec::new()) {
            Ok(n) => n,
            Err(_) => PIPE_FULL,
        };
    }
    let remote_handle = s.borrow().remote();
    if let Some(handle) = remote_handle {
        s.borrow_mut().generation += 1;
        return remote_write(p, host, handle, data, nonblock, true);
    }
    let b = s.borrow();
    let tx = match &b.stream {
        Some(stream) => stream.tx.as_ref(),
        None if b.domain == Domain::Unix => return ENOTCONN,
        None => None,
    };
    match tx {
        Some(tx) => pipe_write(p, &tx.end, data, nonblock, true),
        None => {
            drop(b);
            p.signal_self(SigInfo::sender(SIGPIPE, SI_USER, p.pid));
            EPIPE
        }
    }
}

/// `sendto(fd, buf, len, flags, addr, addrlen)`.
pub(crate) fn sendto(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, a[0] as i32)?;
    let data = read_guest(p, a[1], a[2])?;
    let dest = if a[4] != 0 && s.borrow().kind == Kind::Dgram {
        Some(read_addr(p, a[4], a[5], s.borrow().domain)?)
    } else {
        None
    };
    send(p, host, &s, nonblock, &data, dest, Vec::new(), a[3])
}

/// `recvfrom(fd, buf, len, flags, addr, addrlen)`.
pub(crate) fn recvfrom(
    p: &mut Process,
    host: &mut dyn Host,
    a: [u64; 6],
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, a[0] as i32)?;
    let flags = a[3];
    let r = recv(host, &s, nonblock, (a[2] as usize).min(1 << 20), flags)?;
    let domain = s.borrow().domain;
    if let Some(from) = &r.from {
        write_addr(p, a[4], a[5], &addr_bytes(from, domain))?;
    } else if a[5] != 0 {
        let _ = p.mem.write(a[5], &0u32.to_le_bytes());
    }
    let n = write_or_fault(p, a[1], &r.data, r.data.len() as i64);
    if n >= 0 && flags & MSG_TRUNC != 0 && s.borrow().kind == Kind::Dgram {
        return Ok(r.full as i64);
    }
    Ok(n)
}

/// A `struct msghdr`'s fields.
struct MsgHdr {
    name: u64,
    namelen: u32,
    iov: Vec<(u64, u64)>,
    control: u64,
    controllen: u64,
}

fn read_msghdr(p: &mut Process, msg: u64) -> Result<MsgHdr, i64> {
    let b = read_guest(p, msg, 56)?;
    let word = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let iovlen = word(24);
    if iovlen > 1024 {
        return Err(EMSGSIZE);
    }
    let raw = read_guest(p, word(16), iovlen * 16)?;
    let iov = raw
        .chunks(16)
        .map(|c| {
            (
                u64::from_le_bytes(c[0..8].try_into().unwrap()),
                u64::from_le_bytes(c[8..16].try_into().unwrap()),
            )
        })
        .collect();
    Ok(MsgHdr {
        name: word(0),
        namelen: u32::from_le_bytes(b[8..12].try_into().unwrap()),
        iov,
        control: word(32),
        controllen: word(40),
    })
}

/// `sendmsg(fd, msg, flags)`, with `SCM_RIGHTS` on Unix sockets.
pub(crate) fn sendmsg(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    msg: u64,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    let m = read_msghdr(p, msg)?;
    let mut data = Vec::new();
    for (base, len) in &m.iov {
        data.extend(read_guest(p, *base, *len)?);
    }
    let domain = s.borrow().domain;
    let dest = if m.name != 0 && s.borrow().kind == Kind::Dgram {
        Some(read_addr(p, m.name, u64::from(m.namelen), domain)?)
    } else {
        None
    };
    // Control messages: cmsghdr { len: u64, level: i32, type: i32 }, data.
    let mut fds = Vec::new();
    if m.control != 0 && m.controllen > 0 {
        let c = read_guest(p, m.control, m.controllen.min(1 << 16))?;
        let mut at = 0;
        while at + 16 <= c.len() {
            let len = u64::from_le_bytes(c[at..at + 8].try_into().unwrap()) as usize;
            if len < 16 || at + len > c.len() {
                return Ok(EINVAL);
            }
            let level = u32::from_le_bytes(c[at + 8..at + 12].try_into().unwrap());
            let kind = u32::from_le_bytes(c[at + 12..at + 16].try_into().unwrap());
            match (u64::from(level), kind) {
                (SOL_SOCKET, SCM_RIGHTS) => {
                    for n in c[at + 16..at + len].as_chunks::<4>().0 {
                        let fd = i32::from_le_bytes(*n);
                        match p.fds.get(fd) {
                            Some(d) => fds.push(d),
                            None => return Ok(EBADF),
                        }
                    }
                }
                // Credentials are the sender's anyway.
                (SOL_SOCKET, SCM_CREDENTIALS) => {}
                _ => return Ok(EINVAL),
            }
            at += len.next_multiple_of(8);
        }
    }
    send(p, host, &s, nonblock, &data, dest, fds, flags)
}

/// `recvmsg(fd, msg, flags)`, giving received descriptors to this process.
pub(crate) fn recvmsg(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    msg: u64,
    flags: u64,
) -> Result<i64, SyscallResult> {
    let (s, nonblock) = socket_of(p, fd)?;
    let m = read_msghdr(p, msg)?;
    let room: u64 = m.iov.iter().map(|(_, len)| len).sum();
    let r = recv(host, &s, nonblock, (room as usize).min(1 << 20), flags)?;
    let mut done = 0;
    for (base, len) in &m.iov {
        if done >= r.data.len() {
            break;
        }
        let n = (*len as usize).min(r.data.len() - done);
        if p.mem.write(*base, &r.data[done..done + n]).is_err() {
            return Ok(EFAULT);
        }
        done += n;
    }
    let domain = s.borrow().domain;
    let mut msg_flags = 0u32;
    if r.truncated {
        msg_flags |= MSG_TRUNC as u32;
    }
    // The sender's address.
    let namelen = match (&r.from, m.name) {
        (Some(from), name) if name != 0 => {
            let bytes = addr_bytes(from, domain);
            let n = (m.namelen as usize).min(bytes.len());
            if p.mem.write(name, &bytes[..n]).is_err() {
                return Ok(EFAULT);
            }
            bytes.len() as u32
        }
        _ => 0,
    };
    // Descriptors: as many as fit in the control buffer, the others
    // closed, as Linux does.
    let mut controllen = 0u64;
    if !r.fds.is_empty() {
        let fit = if m.control == 0 || m.controllen < 16 {
            0
        } else {
            ((m.controllen - 16) / 4).min(r.fds.len() as u64) as usize
        };
        if fit < r.fds.len() {
            msg_flags |= MSG_CTRUNC;
        }
        let cloexec = flags & MSG_CMSG_CLOEXEC != 0;
        let mut numbers = Vec::new();
        for d in r.fds.into_iter().take(fit) {
            match p.fds.alloc(d, cloexec, 0) {
                Some(n) => numbers.push(n),
                None => {
                    msg_flags |= MSG_CTRUNC;
                    break;
                }
            }
        }
        if !numbers.is_empty() {
            let len = 16 + 4 * numbers.len() as u64;
            let mut c = Vec::new();
            c.extend(len.to_le_bytes());
            c.extend((SOL_SOCKET as u32).to_le_bytes());
            c.extend(SCM_RIGHTS.to_le_bytes());
            for n in &numbers {
                c.extend(n.to_le_bytes());
            }
            if p.mem.write(m.control, &c).is_err() {
                return Ok(EFAULT);
            }
            controllen = len.next_multiple_of(8).min(m.controllen);
        }
    }
    let mut out = Vec::new();
    out.extend(namelen.to_le_bytes());
    if p.mem.write(msg + 8, &out).is_err()
        || p.mem.write(msg + 40, &controllen.to_le_bytes()).is_err()
        || p.mem.write(msg + 48, &msg_flags.to_le_bytes()).is_err()
    {
        return Ok(EFAULT);
    }
    if flags & MSG_TRUNC != 0 && s.borrow().kind == Kind::Dgram {
        return Ok(r.full as i64);
    }
    Ok(r.data.len() as i64)
}

/// `shutdown(fd, how)`: `SHUT_RD`, `SHUT_WR` or `SHUT_RDWR`.
pub(crate) fn shutdown(p: &mut Process, host: &mut dyn Host, fd: i32, how: u64) -> i64 {
    let s = match socket_of(p, fd) {
        Ok((s, _)) => s,
        Err(e) => return e,
    };
    let mut b = s.borrow_mut();
    b.generation += 1;
    if b.kind == Kind::Stream
        && let Some(handle) = b.remote()
    {
        if how > 2 {
            return EINVAL;
        }
        host.net_shutdown(handle, how as i32);
        return 0;
    }
    let Some(stream) = &mut b.stream else {
        return ENOTCONN;
    };
    match how {
        0 => stream.rx = None,
        1 => stream.tx = None,
        2 => {
            stream.rx = None;
            stream.tx = None;
        }
        _ => return EINVAL,
    }
    0
}

// ---- Names and options ----------------------------------------------

/// `getsockname`/`getpeername`.
pub(crate) fn sockname(p: &mut Process, fd: i32, addr: u64, addrlen: u64, peer: bool) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let (a, domain) = {
        let b = s.borrow();
        let a = if peer {
            let connected = match b.kind {
                Kind::Stream => b.stream.is_some() || b.remote.is_some(),
                Kind::Dgram => b.peer.is_some() || pair_peer(&s).is_some(),
            };
            if !connected {
                return ENOTCONN;
            }
            b.peer.clone().unwrap_or(Addr::Unnamed)
        } else {
            b.local.clone().unwrap_or(Addr::Unnamed)
        };
        (a, b.domain)
    };
    match write_addr(p, addr, addrlen, &addr_bytes(&a, domain)) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// `getsockopt(fd, level, name, value, len)`.
pub(crate) fn getsockopt(
    p: &mut Process,
    host: &mut dyn Host,
    fd: i32,
    level: u64,
    name: u64,
    value: u64,
    len: u64,
) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    // A host connection that failed: its error, reported once (it then
    // leaves the socket unconnected, as on Linux).
    let mut error = 0;
    if (level, name) == (SOL_SOCKET, SO_ERROR)
        && s.borrow().kind == Kind::Stream
        && let Some(status) = remote_status(host, &s)
        && status.error != 0
    {
        let mut b = s.borrow_mut();
        b.remote = None;
        b.peer = None;
        b.generation += 1;
        error = -status.error as u32;
    }
    let v: Vec<u8> = {
        let b = s.borrow();
        let int = |v: u32| v.to_le_bytes().to_vec();
        match (level, name) {
            (SOL_SOCKET, SO_TYPE) => int(match b.kind {
                Kind::Stream => SOCK_STREAM as u32,
                Kind::Dgram => SOCK_DGRAM as u32,
            }),
            (SOL_SOCKET, SO_ERROR) => int(error),
            (SOL_SOCKET, SO_ACCEPTCONN) => int(u32::from(b.listen.is_some())),
            (SOL_SOCKET, SO_DOMAIN) => int(u32::from(match b.domain {
                Domain::Unix => AF_UNIX,
                Domain::Inet => AF_INET,
                Domain::Inet6 => AF_INET6,
            })),
            (SOL_SOCKET, SO_PROTOCOL) => int(match (b.domain, b.kind) {
                (Domain::Unix, _) => 0,
                (_, Kind::Stream) => IPPROTO_TCP as u32,
                (_, Kind::Dgram) => IPPROTO_UDP as u32,
            }),
            (SOL_SOCKET, SO_PEERCRED) => {
                // struct ucred; nobody (-1) before a connection.
                let (pid, uid) = b.peer_cred.map_or((0, u32::MAX), |c| (c.pid, c.uid));
                [pid, uid, uid]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect()
            }
            key => match b.options.get(&key) {
                Some(v) => v.clone(),
                None => match key {
                    (SOL_SOCKET, SO_SNDBUF | SO_RCVBUF) => int(BUFFER_SIZE),
                    (SOL_SOCKET, SO_LINGER) => vec![0; 8],
                    (SOL_SOCKET, SO_RCVTIMEO | SO_SNDTIMEO) => vec![0; 16],
                    _ if known_level(&b, level) => int(0),
                    _ => return ENOPROTOOPT,
                },
            },
        }
    };
    let room = match read_guest(p, len, 4) {
        Ok(b) => i32::from_le_bytes(b.try_into().unwrap()),
        Err(e) => return e,
    };
    if room < 0 {
        return EINVAL;
    }
    let n = (room as usize).min(v.len());
    if write_or_fault(p, value, &v[..n], 0) != 0 {
        return EFAULT;
    }
    write_if_nonnull(p, len, &(n as u32).to_le_bytes())
}

/// Whether options of `level` apply to this socket.
fn known_level(s: &Socket, level: u64) -> bool {
    match level {
        SOL_SOCKET => true,
        IPPROTO_TCP => s.domain != Domain::Unix && s.kind == Kind::Stream,
        IPPROTO_UDP => s.domain != Domain::Unix && s.kind == Kind::Dgram,
        IPPROTO_IP => s.domain != Domain::Unix,
        IPPROTO_IPV6 => s.domain == Domain::Inet6,
        _ => false,
    }
}

/// `setsockopt(fd, level, name, value, len)`: the value is kept and read
/// back by `getsockopt`. Only `SO_REUSEPORT` and `IPV6_V6ONLY` change how
/// sockets behave here; buffer sizes, timeouts, keepalive and Nagle have
/// nothing to act on.
pub(crate) fn setsockopt(
    p: &mut Process,
    fd: i32,
    level: u64,
    name: u64,
    value: u64,
    len: u64,
) -> i64 {
    let (s, _) = match socket_of(p, fd) {
        Ok(s) => s,
        Err(e) => return e,
    };
    if !known_level(&s.borrow(), level) {
        return ENOPROTOOPT;
    }
    if !(4..=64).contains(&len) {
        return EINVAL;
    }
    let mut v = match read_guest(p, value, len) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if level == SOL_SOCKET && matches!(name, SO_SNDBUF | SO_RCVBUF) {
        // Linux keeps twice the size asked for, for its bookkeeping.
        let asked = i32::from_le_bytes(v[..4].try_into().unwrap()).max(1024);
        v = (asked.saturating_mul(2) as u32).to_le_bytes().to_vec();
    }
    s.borrow_mut().options.insert((level, name), v);
    0
}

// ---- Connections from outside ---------------------------------------

impl Process {
    /// The TCP ports where a guest server accepts connections to
    /// 127.0.0.1 (bound to it or to every address), in order: what a host
    /// can publish with [`inbound_connect`](Self::inbound_connect).
    pub fn listening_ports(&mut self) -> Vec<u16> {
        let mut ports: Vec<u16> = self
            .names
            .ports
            .iter()
            .filter(|((kind, port), list)| {
                let dest = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), *port);
                *kind == Kind::Stream
                    && list.iter().filter_map(Weak::upgrade).any(|s| {
                        let s = s.borrow();
                        s.listen.is_some() && s.inet_local().is_some_and(|l| accepts(&s, l, dest))
                    })
            })
            .map(|((_, port), _)| *port)
            .collect();
        ports.sort_unstable();
        ports
    }

    /// Opens a TCP connection from outside the guest to the server
    /// listening on 127.0.0.1:`port`, which accepts it like any other (its
    /// peer is 127.0.0.1 and an ephemeral port). Returns the connection's
    /// id, or `-ECONNREFUSED` if no server listens there.
    pub fn inbound_connect(&mut self, port: u16) -> Result<u64, i64> {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let local = self.names.ephemeral(Kind::Stream, ip)?;
        let mut client = Socket::new(
            Domain::Inet,
            Kind::Stream,
            Cred {
                pid: 0,
                uid: UID as u32,
            },
        );
        client.local = Some(Addr::Inet(SocketAddr::new(ip, local)));
        let client = Rc::new(RefCell::new(client));
        connect_stream(self, &client, Addr::Inet(SocketAddr::new(ip, port)))?;
        let stream = client
            .borrow_mut()
            .stream
            .take()
            .expect("a connected stream");
        self.names.next_inbound += 1;
        let id = self.names.next_inbound;
        self.names.inbound.insert(id, stream);
        Ok(id)
    }

    /// Sends bytes to the guest on an inbound connection: how many it took
    /// (up to a socket buffer), `-EAGAIN` while its buffer is full,
    /// `-EPIPE` once the guest closed its end.
    pub fn inbound_write(&mut self, id: u64, data: &[u8]) -> i64 {
        let Some(tx) = self.names.inbound.get(&id).and_then(|s| s.tx.as_ref()) else {
            return EBADF;
        };
        let mut b = tx.end.buffer.borrow_mut();
        if b.readers == 0 {
            return EPIPE;
        }
        let n = (pipe::CAPACITY - b.data.len()).min(data.len());
        if n == 0 && !data.is_empty() {
            return EAGAIN;
        }
        b.data.extend(&data[..n]);
        b.generation += 1;
        n as i64
    }

    /// Receives what the guest sent on an inbound connection: the bytes
    /// read, 0 once the guest closed it (or shut down its writing), or
    /// `-EAGAIN` if nothing is waiting.
    pub fn inbound_read(&mut self, id: u64, buf: &mut [u8]) -> i64 {
        let Some(rx) = self.names.inbound.get(&id).and_then(|s| s.rx.as_ref()) else {
            return EBADF;
        };
        let mut b = rx.end.buffer.borrow_mut();
        if b.data.is_empty() {
            return if b.writers == 0 { 0 } else { EAGAIN };
        }
        let n = buf.len().min(b.data.len());
        for (dst, src) in buf.iter_mut().zip(b.data.drain(..n)) {
            *dst = src;
        }
        b.generation += 1;
        b.consumed += n as u64;
        n as i64
    }

    /// Ends what the outside sends on an inbound connection: the guest
    /// reads end of file, and can still answer.
    pub fn inbound_shutdown(&mut self, id: u64) {
        if let Some(s) = self.names.inbound.get_mut(&id) {
            s.tx = None;
        }
    }

    /// Closes an inbound connection.
    pub fn inbound_close(&mut self, id: u64) {
        self.names.inbound.remove(&id);
    }
}

impl Names {
    /// No socket is open and no connection from outside is held: nothing
    /// a snapshot would lose.
    pub(crate) fn is_idle(&self) -> bool {
        self.inbound.is_empty()
            && self.closed.borrow().is_empty()
            && self.paths.values().all(|w| w.strong_count() == 0)
            && self.abstract_names.values().all(|w| w.strong_count() == 0)
            && self
                .ports
                .values()
                .all(|l| l.iter().all(|w| w.strong_count() == 0))
    }
}
