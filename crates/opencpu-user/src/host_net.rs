//! The network calls of [`Host`](crate::Host) on this machine's sockets
//! (`std::net`), for hosts that have a network: the CLI and tests.
//!
//! Every call returns at once. A TCP connection is opened by a helper
//! thread (the standard library only connects by waiting), and data moves
//! on non-blocking sockets. The guest's view of the network is qemu's
//! user-mode one: 10.0.2.2 is this machine (its loopback), and DNS queries
//! to 10.0.2.3:53 go to the resolver this machine uses (the first
//! `nameserver` of `/etc/resolv.conf`), so the guest needs no address of
//! its own for either.

use std::collections::{HashMap, HashSet};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use crate::host::NetStatus;

const EAGAIN: i64 = -11;
const EBADF: i64 = -9;

/// The address the guest uses for this machine.
const HOST_ALIAS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
/// The address the guest uses for its DNS resolver.
const DNS_ALIAS: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 3), 53));
/// How long a connection may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

enum Entry {
    Connecting(Receiver<std::io::Result<TcpStream>>),
    Tcp(TcpStream),
    /// A connection that could not open: its error, until reported.
    Failed(i64),
    Udp(UdpSocket),
}

/// This machine's network, for a [`Host`](crate::Host).
#[derive(Default)]
pub struct HostNet {
    entries: HashMap<u64, Entry>,
    next: u64,
    resolver: Option<SocketAddr>,
    /// Connections whose last write found no room: waiting for the network
    /// includes waiting for them to drain.
    full: HashSet<u64>,
}

impl HostNet {
    /// A network whose DNS queries go to the first `nameserver` of this
    /// machine's `/etc/resolv.conf`.
    pub fn new() -> HostNet {
        HostNet {
            resolver: system_resolver(),
            ..HostNet::default()
        }
    }

    /// Sends the guest's DNS queries to `resolver` instead.
    pub fn with_resolver(resolver: Option<SocketAddr>) -> HostNet {
        HostNet {
            resolver,
            ..HostNet::default()
        }
    }

    /// Whether a connection is still opening: a host waiting for the
    /// network should then look again soon, since a helper thread, not a
    /// socket, will say when it is done.
    pub fn connecting(&self) -> bool {
        self.entries
            .values()
            .any(|e| matches!(e, Entry::Connecting(_)))
    }

    /// The sockets a host waiting for the network should wait on, each
    /// with whether to wait for room to write as well as for data.
    #[cfg(unix)]
    pub fn fds(&self) -> Vec<(std::os::fd::RawFd, bool)> {
        use std::os::fd::AsRawFd;
        self.entries
            .iter()
            .filter_map(|(h, e)| {
                let fd = match e {
                    Entry::Tcp(s) => s.as_raw_fd(),
                    Entry::Udp(s) => s.as_raw_fd(),
                    _ => return None,
                };
                Some((fd, self.full.contains(h)))
            })
            .collect()
    }

    fn add(&mut self, entry: Entry) -> u64 {
        self.next += 1;
        self.entries.insert(self.next, entry);
        self.next
    }

    /// Where a guest address really is.
    fn outside(&self, addr: SocketAddr) -> SocketAddr {
        if addr == DNS_ALIAS
            && let Some(r) = self.resolver
        {
            return r;
        }
        match addr.ip() {
            IpAddr::V4(ip) if ip == HOST_ALIAS => {
                SocketAddr::new(Ipv4Addr::LOCALHOST.into(), addr.port())
            }
            _ => addr,
        }
    }

    /// How the guest sees an address it received from.
    fn inside(&self, addr: SocketAddr) -> SocketAddr {
        if Some(addr) == self.resolver {
            return DNS_ALIAS;
        }
        if addr.ip().is_loopback() {
            return SocketAddr::new(HOST_ALIAS.into(), addr.port());
        }
        addr
    }

    /// [`Host::tcp_connect`](crate::Host::tcp_connect): a helper thread
    /// opens the connection, so this returns at once.
    pub fn tcp_connect(&mut self, addr: SocketAddr) -> Result<u64, i64> {
        let to = self.outside(addr);
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(TcpStream::connect_timeout(&to, CONNECT_TIMEOUT));
        });
        Ok(self.add(Entry::Connecting(rx)))
    }

    /// [`Host::udp_open`](crate::Host::udp_open).
    pub fn udp_open(&mut self) -> Result<u64, i64> {
        let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| errno(&e))?;
        s.set_nonblocking(true).map_err(|e| errno(&e))?;
        Ok(self.add(Entry::Udp(s)))
    }

    /// Moves a finished connection out of `Connecting`.
    fn settle(&mut self, handle: u64) {
        let Some(Entry::Connecting(rx)) = self.entries.get(&handle) else {
            return;
        };
        let next = match rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Entry::Failed(-5),
            Ok(Err(e)) => Entry::Failed(errno(&e)),
            Ok(Ok(s)) => match s.set_nonblocking(true) {
                Ok(()) => {
                    let _ = s.set_nodelay(true);
                    Entry::Tcp(s)
                }
                Err(e) => Entry::Failed(errno(&e)),
            },
        };
        self.entries.insert(handle, next);
    }

    /// [`Host::net_send`](crate::Host::net_send).
    pub fn net_send(&mut self, handle: u64, data: &[u8], to: Option<SocketAddr>) -> i64 {
        self.settle(handle);
        let to = to.map(|a| self.outside(a));
        let result = match self.entries.get_mut(&handle) {
            Some(Entry::Tcp(s)) => s.write(data),
            Some(Entry::Udp(s)) => match to {
                Some(to) => s.send_to(data, to),
                None => return -89, // EDESTADDRREQ
            },
            Some(Entry::Connecting(_)) => return EAGAIN,
            Some(Entry::Failed(e)) => return *e,
            None => return EBADF,
        };
        match result {
            Ok(n) => {
                self.full.remove(&handle);
                n as i64
            }
            Err(e) => {
                if e.kind() == ErrorKind::WouldBlock {
                    self.full.insert(handle);
                }
                errno(&e)
            }
        }
    }

    /// [`Host::net_recv`](crate::Host::net_recv).
    pub fn net_recv(
        &mut self,
        handle: u64,
        buf: &mut [u8],
        peek: bool,
    ) -> (i64, Option<SocketAddr>) {
        self.settle(handle);
        let result = match self.entries.get_mut(&handle) {
            Some(Entry::Tcp(s)) if peek => s.peek(buf).map(|n| (n, None)),
            Some(Entry::Tcp(s)) => s.read(buf).map(|n| (n, None)),
            Some(Entry::Udp(s)) if peek => s.peek_from(buf).map(|(n, a)| (n, Some(a))),
            Some(Entry::Udp(s)) => s.recv_from(buf).map(|(n, a)| (n, Some(a))),
            Some(Entry::Connecting(_)) => return (EAGAIN, None),
            Some(Entry::Failed(e)) => return (*e, None),
            None => return (EBADF, None),
        };
        match result {
            Ok((n, from)) => (n as i64, from.map(|a| self.inside(a))),
            Err(e) => (errno(&e), None),
        }
    }

    /// [`Host::net_poll`](crate::Host::net_poll). Data waiting is seen by
    /// peeking a byte.
    pub fn net_poll(&mut self, handle: u64) -> NetStatus {
        self.settle(handle);
        match self.entries.get_mut(&handle) {
            Some(Entry::Tcp(s)) => {
                let mut b = [0u8; 1];
                let (readable, hup) = match s.peek(&mut b) {
                    Ok(0) => (true, true),
                    Ok(_) => (true, false),
                    Err(e) if e.kind() == ErrorKind::WouldBlock => (false, false),
                    Err(_) => (true, true),
                };
                NetStatus {
                    connected: true,
                    readable,
                    writable: true,
                    hup,
                    error: 0,
                }
            }
            Some(Entry::Udp(s)) => {
                let mut b = [0u8; 1];
                NetStatus {
                    connected: true,
                    readable: !matches!(s.peek_from(&mut b), Err(ref e) if e.kind() == ErrorKind::WouldBlock),
                    writable: true,
                    hup: false,
                    error: 0,
                }
            }
            Some(Entry::Failed(e)) => {
                let error = *e;
                NetStatus {
                    readable: true,
                    writable: true,
                    hup: true,
                    error,
                    ..NetStatus::default()
                }
            }
            Some(Entry::Connecting(_)) | None => NetStatus::default(),
        }
    }

    /// [`Host::net_shutdown`](crate::Host::net_shutdown).
    pub fn net_shutdown(&mut self, handle: u64, how: i32) {
        if let Some(Entry::Tcp(s)) = self.entries.get(&handle) {
            let _ = s.shutdown(match how {
                0 => Shutdown::Read,
                1 => Shutdown::Write,
                _ => Shutdown::Both,
            });
        }
    }

    /// [`Host::net_close`](crate::Host::net_close).
    pub fn net_close(&mut self, handle: u64) {
        // A connection still opening closes when its thread's result is
        // dropped.
        self.entries.remove(&handle);
        self.full.remove(&handle);
    }
}

/// The first `nameserver` of `/etc/resolv.conf`.
fn system_resolver() -> Option<SocketAddr> {
    let conf = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    conf.lines().find_map(|line| {
        let ip: IpAddr = line.strip_prefix("nameserver")?.trim().parse().ok()?;
        Some(SocketAddr::new(ip, 53))
    })
}

/// A host I/O error as a negated Linux `errno`, from its kind, since hosts
/// number their errors differently.
fn errno(e: &std::io::Error) -> i64 {
    match e.kind() {
        ErrorKind::WouldBlock => EAGAIN,
        ErrorKind::ConnectionRefused => -111,
        ErrorKind::ConnectionReset => -104,
        ErrorKind::ConnectionAborted => -103,
        ErrorKind::NotConnected => -107,
        ErrorKind::BrokenPipe => -32,
        ErrorKind::TimedOut => -110,
        ErrorKind::HostUnreachable => -113,
        ErrorKind::NetworkUnreachable => -101,
        ErrorKind::AddrNotAvailable => -99,
        ErrorKind::AddrInUse => -98,
        ErrorKind::PermissionDenied => -13,
        ErrorKind::InvalidInput => -22,
        _ => -5, // EIO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Waits for a handle to have data, as a host's wait loop would.
    fn wait_readable(net: &mut HostNet, handle: u64) {
        for _ in 0..500 {
            if net.net_poll(handle).readable {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no data");
    }

    #[test]
    fn dns_queries_go_to_the_resolver() {
        // A stand-in resolver that answers each query with "answer".
        let resolver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = resolver.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut buf = [0; 512];
            let (_, from) = resolver.recv_from(&mut buf).unwrap();
            resolver.send_to(b"answer", from).unwrap();
        });
        let mut net = HostNet::with_resolver(Some(addr));
        let h = net.udp_open().unwrap();
        assert_eq!(net.net_send(h, b"query", Some(DNS_ALIAS)), 5);
        wait_readable(&mut net, h);
        let mut buf = [0; 16];
        // The answer comes from the address the guest asked.
        assert_eq!(net.net_recv(h, &mut buf, false), (6, Some(DNS_ALIAS)));
        assert_eq!(&buf[..6], b"answer");
        net.net_close(h);
    }

    #[test]
    fn the_host_alias_is_loopback() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut net = HostNet::default();
        let h = net
            .tcp_connect(SocketAddr::new(HOST_ALIAS.into(), port))
            .unwrap();
        let (mut conn, _) = listener.accept().unwrap();
        conn.write_all(b"hi").unwrap();
        wait_readable(&mut net, h);
        assert!(net.net_poll(h).connected);
        let mut buf = [0; 4];
        assert_eq!(net.net_recv(h, &mut buf, false).0, 2);
        assert_eq!(net.net_send(h, b"yo", None), 2);

        // Nothing listens on a closed port: the error comes once opened.
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let h = net.tcp_connect(closed).unwrap();
        for _ in 0..500 {
            if net.net_poll(h).error != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(net.net_poll(h).error, -111);
    }
}
