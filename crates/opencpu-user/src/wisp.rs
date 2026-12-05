//! The network calls of [`Host`](crate::Host) over a Wisp proxy, for hosts
//! that cannot open sockets themselves: the browser.
//!
//! [Wisp](https://github.com/MercuryWorkshop/wisp-protocol) carries many
//! TCP and UDP streams over one WebSocket, each frame being one WebSocket
//! message: a type (`u8`), a stream id (`u32`, little-endian) and a
//! payload. The proxy opens the real connections. [`WispNet`] is the client
//! side without the WebSocket itself, which belongs to the host: it asks
//! for the link ([`WispNet::wants_link`]), takes the frames that arrive
//! ([`WispNet::receive`]) and sends the ones queued ([`WispNet::take_frames`]).
//! So every call returns at once, and the guest waits on the network like
//! on a pipe.
//!
//! The guest's view is qemu's user-mode network, as with
//! [`HostNet`](crate::HostNet): 10.0.2.2 is the proxy's machine (its
//! loopback) and DNS queries to 10.0.2.3:53 go to a public resolver
//! (1.1.1.1 unless [`WispNet::with_dns`] says otherwise), as UDP datagrams
//! the proxy forwards.
//!
//! Version 2 of the protocol is used when the proxy offers it, with its
//! stream open confirmation (a connection counts as established when the
//! proxy says it is, so refused connections fail `connect` as on Linux) and
//! one extension of OpenCPU's, half-close: an empty DATA frame ends one
//! direction of a stream (`shutdown(SHUT_WR)`, or the far end closing its
//! side), which Wisp alone cannot say. With a version 1 proxy, connections
//! count as established once requested and `shutdown(SHUT_WR)` is not
//! passed on.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};

use crate::host::NetStatus;

const CONNECT: u8 = 0x01;
const DATA: u8 = 0x02;
const CONTINUE: u8 = 0x03;
const CLOSE: u8 = 0x04;
const INFO: u8 = 0x05;

const STREAM_TCP: u8 = 0x01;
const STREAM_UDP: u8 = 0x02;

/// Wisp version 2 extensions: UDP streams, stream open confirmation.
const EXT_UDP: u8 = 0x01;
const EXT_CONFIRM: u8 = 0x05;
/// OpenCPU's extension: an empty DATA frame ends one direction of a TCP
/// stream.
pub const EXT_HALF_CLOSE: u8 = 0xf0;

/// Close reasons.
const CLOSE_VOLUNTARY: u8 = 0x02;
const CLOSE_INCOMPATIBLE: u8 = 0x04;

/// The largest payload one DATA frame carries.
const MAX_DATA: usize = 64 * 1024;

const EAGAIN: i64 = -11;
const EBADF: i64 = -9;
const EACCES: i64 = -13;
const EPIPE: i64 = -32;
const EMSGSIZE: i64 = -90;
const EDESTADDRREQ: i64 = -89;
const ENETUNREACH: i64 = -101;
const ECONNRESET: i64 = -104;
const ETIMEDOUT: i64 = -110;
const ECONNREFUSED: i64 = -111;
const EHOSTUNREACH: i64 = -113;

/// The address the guest uses for the proxy's machine.
const HOST_ALIAS: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 2);
/// The address the guest uses for its DNS resolver.
const DNS_ALIAS: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 3), 53));

/// The WebSocket to the proxy, as far as the client knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Link {
    /// Nothing has needed it yet, or it went down and nothing has needed
    /// it since.
    Idle,
    /// A stream is waiting for it: the host should open it.
    Wanted,
    /// Open, waiting for the proxy's INFO (version 2) or CONTINUE.
    Handshake,
    /// Streams can be used.
    Ready,
}

#[derive(Debug, Default)]
struct Tcp {
    id: u32,
    /// Data received, not yet read.
    rx: VecDeque<u8>,
    /// DATA frames the proxy can still take.
    credit: u32,
    /// The proxy has opened the connection.
    open: bool,
    /// The far end will send nothing more.
    eof: bool,
    /// Closed by the proxy, with this error (0: an orderly end).
    closed: Option<i64>,
    /// `shutdown` for writing: the empty DATA frame still to send, then
    /// nothing more.
    write_shut: bool,
    fin_pending: bool,
    read_shut: bool,
}

#[derive(Debug, Default)]
struct Udp {
    /// One stream per destination, by the guest's address for it.
    streams: HashMap<SocketAddr, u32>,
    inbox: VecDeque<(SocketAddr, Vec<u8>)>,
}

#[derive(Debug)]
enum Handle {
    Tcp(Tcp),
    Udp(Udp),
}

/// The guest's network through a Wisp proxy, for a [`Host`](crate::Host).
#[derive(Debug)]
pub struct WispNet {
    link: Link,
    /// Frames to send over the WebSocket.
    out: VecDeque<Vec<u8>>,
    /// Frames waiting for the handshake to end.
    held: Vec<Vec<u8>>,
    /// DATA frames each stream may send before the proxy's CONTINUE.
    buffer: u32,
    confirm: bool,
    half_close: bool,
    udp: bool,
    handles: HashMap<u64, Handle>,
    /// Stream ids to their handles (and a UDP stream's destination).
    streams: HashMap<u32, (u64, Option<SocketAddr>)>,
    next_stream: u32,
    next_handle: u64,
    dns: (String, u16),
}

impl Default for WispNet {
    fn default() -> WispNet {
        WispNet::new()
    }
}

impl WispNet {
    /// A network whose DNS queries go to 1.1.1.1.
    pub fn new() -> WispNet {
        WispNet::with_dns("1.1.1.1", 53)
    }

    /// Sends the guest's DNS queries (UDP to 10.0.2.3:53) to `host:port`,
    /// as the proxy resolves `host`.
    pub fn with_dns(host: &str, port: u16) -> WispNet {
        WispNet {
            link: Link::Idle,
            out: VecDeque::new(),
            held: Vec::new(),
            buffer: 0,
            confirm: false,
            half_close: false,
            udp: true,
            handles: HashMap::new(),
            streams: HashMap::new(),
            next_stream: 1,
            next_handle: 1,
            dns: (host.to_string(), port),
        }
    }

    // ---- The link, for the host ---------------------------------------

    /// Whether the host should open the WebSocket (with the subprotocol
    /// `wisp-v2`, which asks the proxy for version 2).
    pub fn wants_link(&self) -> bool {
        self.link == Link::Wanted
    }

    /// The WebSocket is open.
    pub fn link_opened(&mut self) {
        self.link = Link::Handshake;
    }

    /// The WebSocket closed or could not open: every stream fails, and the
    /// next one asks for a new link.
    pub fn link_closed(&mut self) {
        self.link = Link::Idle;
        self.out.clear();
        self.held.clear();
        self.streams.clear();
        for handle in self.handles.values_mut() {
            match handle {
                Handle::Tcp(t) if t.closed.is_none() => {
                    t.closed = Some(if t.open { ECONNRESET } else { ENETUNREACH });
                }
                Handle::Tcp(_) => {}
                Handle::Udp(u) => u.streams.clear(),
            }
        }
    }

    /// Frames to send over the WebSocket, in order.
    pub fn take_frames(&mut self) -> Vec<Vec<u8>> {
        self.out.drain(..).collect()
    }

    /// Whether frames are waiting to be sent.
    pub fn has_frames(&self) -> bool {
        !self.out.is_empty()
    }

    /// A frame from the proxy. Malformed frames are ignored.
    pub fn receive(&mut self, frame: &[u8]) {
        if frame.len() < 5 {
            return;
        }
        let kind = frame[0];
        let id = u32::from_le_bytes(frame[1..5].try_into().expect("4 bytes"));
        let payload = &frame[5..];
        if id == 0 {
            self.receive_control(kind, payload);
            return;
        }
        let Some(&(handle, dest)) = self.streams.get(&id) else {
            return;
        };
        match (kind, self.handles.get_mut(&handle)) {
            (DATA, Some(Handle::Tcp(t))) => {
                t.open = true;
                if payload.is_empty() {
                    if self.half_close {
                        t.eof = true;
                    }
                } else if !t.read_shut {
                    t.rx.extend(payload);
                }
            }
            (DATA, Some(Handle::Udp(u))) => {
                if let Some(from) = dest {
                    u.inbox.push_back((from, payload.to_vec()));
                }
            }
            (CONTINUE, Some(Handle::Tcp(t))) if payload.len() >= 4 => {
                t.open = true;
                t.credit = u32::from_le_bytes(payload[..4].try_into().expect("4 bytes"));
                if t.fin_pending && t.credit > 0 {
                    t.fin_pending = false;
                    t.credit -= 1;
                    self.out.push_back(frame_of(DATA, id, &[]));
                }
            }
            (CLOSE, Some(Handle::Tcp(t))) => {
                let reason = payload.first().copied().unwrap_or(0x01);
                t.closed = Some(close_errno(reason, t.open));
                t.eof = true;
                self.streams.remove(&id);
            }
            (CLOSE, Some(Handle::Udp(u))) => {
                if let Some(dest) = dest {
                    u.streams.remove(&dest);
                }
                self.streams.remove(&id);
            }
            _ => {}
        }
    }

    fn receive_control(&mut self, kind: u8, payload: &[u8]) {
        match (kind, self.link) {
            (INFO, Link::Handshake) => {
                // Version 2: read the proxy's extensions, answer with ours.
                let mut offered = Vec::new();
                let mut rest = payload.get(2..).unwrap_or_default();
                while rest.len() >= 5 {
                    let len = u32::from_le_bytes(rest[1..5].try_into().expect("4 bytes")) as usize;
                    offered.push(rest[0]);
                    rest = rest.get(5 + len..).unwrap_or_default();
                }
                if payload.first() != Some(&2) {
                    self.out
                        .push_back(frame_of(CLOSE, 0, &[CLOSE_INCOMPATIBLE]));
                    return;
                }
                self.confirm = offered.contains(&EXT_CONFIRM);
                self.half_close = offered.contains(&EXT_HALF_CLOSE);
                self.udp = offered.contains(&EXT_UDP);
                let mut info = vec![2, 0];
                for ext in [EXT_UDP, EXT_CONFIRM, EXT_HALF_CLOSE] {
                    if offered.contains(&ext) {
                        info.push(ext);
                        info.extend(0u32.to_le_bytes());
                    }
                }
                self.out.push_back(frame_of(INFO, 0, &info));
            }
            (CONTINUE, Link::Handshake) if payload.len() >= 4 => {
                // Accepted (version 2), or a version 1 proxy's greeting.
                self.buffer = u32::from_le_bytes(payload[..4].try_into().expect("4 bytes"));
                self.link = Link::Ready;
                for handle in self.handles.values_mut() {
                    if let Handle::Tcp(t) = handle
                        && t.closed.is_none()
                    {
                        t.credit = self.buffer;
                        t.open |= !self.confirm;
                    }
                }
                self.out.extend(self.held.drain(..));
            }
            (CLOSE, _) => {
                // The proxy refused the connection (authentication, an
                // incompatible extension).
                self.link_closed();
            }
            _ => {}
        }
    }

    /// Queues a frame, or holds it until the handshake ends.
    fn send_frame(&mut self, frame: Vec<u8>) {
        match self.link {
            Link::Ready => self.out.push_back(frame),
            Link::Idle => {
                self.link = Link::Wanted;
                self.held.push(frame);
            }
            Link::Wanted | Link::Handshake => self.held.push(frame),
        }
    }

    /// A new stream to `addr` (as the guest sees it) for `handle`.
    fn open_stream(&mut self, kind: u8, addr: SocketAddr, handle: u64) -> u32 {
        let id = self.next_stream;
        self.next_stream = self.next_stream.checked_add(1).unwrap_or(1);
        let (host, port) = self.outside(addr);
        let mut payload = vec![kind];
        payload.extend(port.to_le_bytes());
        payload.extend(host.as_bytes());
        self.send_frame(frame_of(CONNECT, id, &payload));
        let dest = (kind == STREAM_UDP).then_some(addr);
        self.streams.insert(id, (handle, dest));
        id
    }

    /// Where a guest address is, as the proxy names it.
    fn outside(&self, addr: SocketAddr) -> (String, u16) {
        if addr == DNS_ALIAS {
            return self.dns.clone();
        }
        match addr.ip() {
            IpAddr::V4(ip) if ip == HOST_ALIAS => ("127.0.0.1".into(), addr.port()),
            ip => (ip.to_string(), addr.port()),
        }
    }

    fn add(&mut self, handle: Handle) -> u64 {
        let h = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(h, handle);
        h
    }

    // ---- The calls of `Host` ------------------------------------------

    /// [`Host::tcp_connect`](crate::Host::tcp_connect).
    pub fn tcp_connect(&mut self, addr: SocketAddr) -> Result<u64, i64> {
        let handle = self.add(Handle::Tcp(Tcp::default()));
        let id = self.open_stream(STREAM_TCP, addr, handle);
        let (ready, buffer, confirm) = (self.link == Link::Ready, self.buffer, self.confirm);
        if let Some(Handle::Tcp(t)) = self.handles.get_mut(&handle) {
            t.id = id;
            if ready {
                t.credit = buffer;
                t.open = !confirm;
            }
        }
        Ok(handle)
    }

    /// [`Host::udp_open`](crate::Host::udp_open): streams open as
    /// datagrams go to new destinations.
    pub fn udp_open(&mut self) -> Result<u64, i64> {
        Ok(self.add(Handle::Udp(Udp::default())))
    }

    /// [`Host::net_send`](crate::Host::net_send).
    pub fn net_send(&mut self, handle: u64, data: &[u8], to: Option<SocketAddr>) -> i64 {
        match self.handles.get_mut(&handle) {
            Some(Handle::Tcp(t)) => {
                if let Some(e) = t.closed
                    && !t.open
                {
                    return e;
                }
                if t.closed.is_some() || t.write_shut {
                    return EPIPE;
                }
                if !t.open || t.credit == 0 {
                    return EAGAIN;
                }
                let n = data.len().min(MAX_DATA);
                t.credit -= 1;
                let id = t.id;
                self.out.push_back(frame_of(DATA, id, &data[..n]));
                n as i64
            }
            Some(Handle::Udp(_)) => {
                let Some(to) = to else {
                    return EDESTADDRREQ;
                };
                if data.len() > crate::socket::MAX_UDP {
                    return EMSGSIZE;
                }
                if self.link == Link::Ready && !self.udp {
                    return ENETUNREACH;
                }
                let existing = match self.handles.get(&handle) {
                    Some(Handle::Udp(u)) => u.streams.get(&to).copied(),
                    _ => None,
                };
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let id = self.open_stream(STREAM_UDP, to, handle);
                        if let Some(Handle::Udp(u)) = self.handles.get_mut(&handle) {
                            u.streams.insert(to, id);
                        }
                        id
                    }
                };
                self.send_frame(frame_of(DATA, id, data));
                data.len() as i64
            }
            None => EBADF,
        }
    }

    /// [`Host::net_recv`](crate::Host::net_recv).
    pub fn net_recv(
        &mut self,
        handle: u64,
        buf: &mut [u8],
        peek: bool,
    ) -> (i64, Option<SocketAddr>) {
        match self.handles.get_mut(&handle) {
            Some(Handle::Tcp(t)) => {
                if !t.rx.is_empty() {
                    let n = buf.len().min(t.rx.len());
                    for (dst, src) in buf.iter_mut().zip(t.rx.iter()) {
                        *dst = *src;
                    }
                    if !peek {
                        t.rx.drain(..n);
                    }
                    return (n as i64, None);
                }
                match t.closed {
                    Some(e) if e != 0 && (!t.open || !peek) => {
                        // A failure is reported once; reads end after it.
                        if t.open {
                            t.closed = Some(0);
                        }
                        (e, None)
                    }
                    Some(_) => (0, None),
                    None if t.eof || t.read_shut => (0, None),
                    None => (EAGAIN, None),
                }
            }
            Some(Handle::Udp(u)) => {
                let Some((from, data)) = (if peek {
                    u.inbox.front().cloned()
                } else {
                    u.inbox.pop_front()
                }) else {
                    return (EAGAIN, None);
                };
                let n = buf.len().min(data.len());
                buf[..n].copy_from_slice(&data[..n]);
                (data.len() as i64, Some(from))
            }
            None => (EBADF, None),
        }
    }

    /// [`Host::net_poll`](crate::Host::net_poll).
    pub fn net_poll(&mut self, handle: u64) -> NetStatus {
        match self.handles.get(&handle) {
            Some(Handle::Tcp(t)) if !t.open => match t.closed {
                Some(error) => NetStatus {
                    readable: true,
                    writable: true,
                    hup: true,
                    error,
                    ..NetStatus::default()
                },
                None => NetStatus::default(),
            },
            Some(Handle::Tcp(t)) => {
                let ended = t.eof || t.closed.is_some();
                NetStatus {
                    connected: true,
                    readable: !t.rx.is_empty() || ended || t.read_shut,
                    writable: t.credit > 0 || t.closed.is_some() || t.write_shut,
                    hup: ended,
                    error: 0,
                }
            }
            Some(Handle::Udp(u)) => NetStatus {
                connected: true,
                readable: !u.inbox.is_empty(),
                writable: true,
                hup: false,
                error: 0,
            },
            None => NetStatus::default(),
        }
    }

    /// [`Host::net_shutdown`](crate::Host::net_shutdown): ending the
    /// sending side needs the half-close extension.
    pub fn net_shutdown(&mut self, handle: u64, how: i32) {
        let half_close = self.half_close;
        let Some(Handle::Tcp(t)) = self.handles.get_mut(&handle) else {
            return;
        };
        if how != 1 {
            t.read_shut = true;
            t.rx.clear();
        }
        if how != 0 && !t.write_shut && t.closed.is_none() {
            t.write_shut = true;
            if half_close {
                if t.credit > 0 {
                    t.credit -= 1;
                    let id = t.id;
                    self.out.push_back(frame_of(DATA, id, &[]));
                } else {
                    t.fin_pending = true;
                }
            }
        }
    }

    /// [`Host::net_close`](crate::Host::net_close).
    pub fn net_close(&mut self, handle: u64) {
        let ids: Vec<u32> = match self.handles.remove(&handle) {
            Some(Handle::Tcp(t)) if t.closed.is_none() => vec![t.id],
            Some(Handle::Udp(u)) => u.streams.into_values().collect(),
            _ => Vec::new(),
        };
        for id in ids {
            self.streams.remove(&id);
            let frame = frame_of(CLOSE, id, &[CLOSE_VOLUNTARY]);
            if self.link == Link::Ready {
                self.out.push_back(frame);
            } else {
                // Never sent: drop the CONNECT and anything after it.
                self.held
                    .retain(|f| f.get(1..5) != Some(&id.to_le_bytes()[..]));
            }
        }
    }
}

/// A frame: type, stream id, payload.
pub fn frame_of(kind: u8, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(5 + payload.len());
    f.push(kind);
    f.extend(id.to_le_bytes());
    f.extend(payload);
    f
}

/// The error a CLOSE reason means: before the connection opened, why it
/// did not; after, 0 for an orderly end.
fn close_errno(reason: u8, open: bool) -> i64 {
    match reason {
        0x01 | 0x02 if open => 0,
        0x47 if open => ETIMEDOUT,
        _ if open => ECONNRESET,
        0x42 => EHOSTUNREACH,
        0x43 | 0x47 => ETIMEDOUT,
        0x48 => EACCES,
        0x03 | 0x41 => ENETUNREACH,
        _ => ECONNREFUSED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    /// A version 2 proxy's greeting, with confirmation and half-close.
    fn handshake(net: &mut WispNet) {
        assert!(net.wants_link());
        net.link_opened();
        let mut info = vec![2, 0];
        for ext in [EXT_UDP, EXT_CONFIRM, EXT_HALF_CLOSE] {
            info.push(ext);
            info.extend(0u32.to_le_bytes());
        }
        net.receive(&frame_of(INFO, 0, &info));
        let reply = net.take_frames();
        assert_eq!(reply.len(), 1);
        assert_eq!(reply[0][0], INFO);
        net.receive(&frame_of(CONTINUE, 0, &4u32.to_le_bytes()));
    }

    #[test]
    fn tcp_waits_for_confirmation_and_credit() {
        let mut net = WispNet::new();
        let h = net.tcp_connect(addr("10.0.2.2:80")).unwrap();
        assert_eq!(net.net_poll(h), NetStatus::default());
        handshake(&mut net);
        let frames = net.take_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(&frames[0][..8], &[CONNECT, 1, 0, 0, 0, STREAM_TCP, 80, 0]);
        assert_eq!(&frames[0][8..], b"127.0.0.1");
        assert_eq!(net.net_send(h, b"x", None), EAGAIN);

        net.receive(&frame_of(CONTINUE, 1, &1u32.to_le_bytes()));
        assert!(net.net_poll(h).connected);
        assert_eq!(net.net_send(h, b"hello", None), 5);
        assert_eq!(net.net_send(h, b"more", None), EAGAIN);
        assert!(!net.net_poll(h).writable);

        net.receive(&frame_of(DATA, 1, b"hi"));
        let mut buf = [0; 8];
        assert_eq!(net.net_recv(h, &mut buf, true).0, 2);
        assert_eq!(net.net_recv(h, &mut buf, false).0, 2);
        assert_eq!(net.net_recv(h, &mut buf, false).0, EAGAIN);
        net.receive(&frame_of(DATA, 1, b""));
        assert!(net.net_poll(h).hup);
        assert_eq!(net.net_recv(h, &mut buf, false).0, 0);
    }

    #[test]
    fn refused_and_link_lost() {
        let mut net = WispNet::new();
        let refused = net.tcp_connect(addr("192.0.2.1:1")).unwrap();
        handshake(&mut net);
        net.receive(&frame_of(CLOSE, 1, &[0x44]));
        assert_eq!(net.net_poll(refused).error, ECONNREFUSED);

        let h = net.tcp_connect(addr("192.0.2.1:2")).unwrap();
        net.receive(&frame_of(CONTINUE, 2, &1u32.to_le_bytes()));
        net.link_closed();
        let mut buf = [0; 4];
        assert_eq!(net.net_recv(h, &mut buf, false).0, ECONNRESET);
        assert_eq!(net.net_recv(h, &mut buf, false).0, 0);
        assert_eq!(net.net_send(h, b"x", None), EPIPE);
        net.tcp_connect(addr("192.0.2.1:3")).unwrap();
        assert!(net.wants_link());
    }

    #[test]
    fn version_1_and_dns() {
        let mut net = WispNet::with_dns("9.9.9.9", 53);
        let h = net.udp_open().unwrap();
        assert_eq!(net.net_send(h, b"query", Some(DNS_ALIAS)), 5);
        net.link_opened();
        net.receive(&frame_of(CONTINUE, 0, &8u32.to_le_bytes()));
        let frames = net.take_frames();
        assert_eq!(&frames[0][5..8], &[STREAM_UDP, 53, 0]);
        assert_eq!(&frames[0][8..], b"9.9.9.9");
        assert_eq!(frames[1], frame_of(DATA, 1, b"query"));
        net.receive(&frame_of(DATA, 1, b"answer"));
        let mut buf = [0; 3];
        assert_eq!(net.net_recv(h, &mut buf, false), (6, Some(DNS_ALIAS)));

        // Version 1: open at once, no half-close.
        let t = net.tcp_connect(addr("192.0.2.1:80")).unwrap();
        assert!(net.net_poll(t).connected);
        net.net_shutdown(t, 1);
        assert_eq!(net.take_frames().len(), 1); // the CONNECT only
    }
}
