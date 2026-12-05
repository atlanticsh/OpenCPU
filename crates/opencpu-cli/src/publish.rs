//! Published ports (`--publish`): this machine listens on a port, and each
//! connection it accepts becomes a connection into the guest, to a server
//! listening on a guest port (`Process::inbound_connect`), as `docker run
//! -p` and qemu's `hostfwd` do.

use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};

use opencpu_user::Process;

const EAGAIN: i64 = -11;
const CHUNK: usize = 64 * 1024;

/// A `--publish` argument: where this machine listens, and the guest port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub listen: SocketAddr,
    pub guest: u16,
}

impl Spec {
    /// `[ADDR:]PORT:GUEST_PORT`, or `PORT` for the same port on both
    /// sides. Without an address, only this machine (127.0.0.1) can
    /// connect.
    pub fn parse(s: &str) -> Option<Spec> {
        let (front, guest) = match s.rsplit_once(':') {
            Some((front, guest)) => (front, guest.parse().ok()?),
            None => (s, s.parse().ok()?),
        };
        let listen = match front.parse::<u16>() {
            Ok(port) => SocketAddr::from(([127, 0, 0, 1], port)),
            Err(_) => {
                let (addr, port) = front.rsplit_once(':')?;
                let addr = addr.trim_start_matches('[').trim_end_matches(']');
                SocketAddr::new(addr.parse().ok()?, port.parse().ok()?)
            }
        };
        Some(Spec { listen, guest })
    }
}

/// One accepted connection and its counterpart in the guest.
struct Link {
    stream: TcpStream,
    id: u64,
    /// Read from outside, not yet taken by the guest.
    inbound: Vec<u8>,
    /// From the guest, not yet written outside.
    outbound: Vec<u8>,
    outside_done: bool,
    guest_done: bool,
}

/// The listeners and their connections.
pub struct Publisher {
    listeners: Vec<(TcpListener, u16)>,
    links: Vec<Link>,
}

impl Publisher {
    /// Starts listening on every spec's address.
    pub fn bind(specs: &[Spec]) -> std::io::Result<Publisher> {
        let mut listeners = Vec::new();
        for spec in specs {
            let listener = TcpListener::bind(spec.listen)?;
            listener.set_nonblocking(true)?;
            listeners.push((listener, spec.guest));
        }
        Ok(Publisher {
            listeners,
            links: Vec::new(),
        })
    }

    /// Accepts connections and moves bytes both ways, without waiting.
    /// Returns whether anything moved (the guest may have work).
    pub fn pump(&mut self, process: &mut Process) -> bool {
        let mut moved = false;
        for (listener, guest) in &self.listeners {
            while let Ok((stream, _)) = listener.accept() {
                // Nothing listens in the guest: the connection closes.
                let Ok(id) = process.inbound_connect(*guest) else {
                    continue;
                };
                if stream.set_nonblocking(true).is_err() {
                    process.inbound_close(id);
                    continue;
                }
                let _ = stream.set_nodelay(true);
                self.links.push(Link {
                    stream,
                    id,
                    inbound: Vec::new(),
                    outbound: Vec::new(),
                    outside_done: false,
                    guest_done: false,
                });
                moved = true;
            }
        }
        let mut buf = vec![0u8; CHUNK];
        self.links.retain_mut(|link| {
            let alive = link.pump(process, &mut buf, &mut moved);
            if !alive {
                process.inbound_close(link.id);
            }
            alive
        });
        moved
    }

    /// The sockets to wait on, each with whether to wait for room to write.
    #[cfg(unix)]
    pub fn fds(&self) -> Vec<(i32, bool)> {
        use std::os::fd::AsRawFd;
        let listeners = self.listeners.iter().map(|(l, _)| (l.as_raw_fd(), false));
        let links = self
            .links
            .iter()
            .filter(|l| l.inbound.is_empty() || !l.outbound.is_empty())
            .map(|l| (l.stream.as_raw_fd(), !l.outbound.is_empty()));
        listeners.chain(links).collect()
    }
}

impl Link {
    /// Moves what can move; false once both sides are done.
    fn pump(&mut self, process: &mut Process, buf: &mut [u8], moved: &mut bool) -> bool {
        // Outside → guest.
        if self.inbound.is_empty() && !self.outside_done {
            match self.stream.read(buf) {
                Ok(0) => {
                    self.outside_done = true;
                    process.inbound_shutdown(self.id);
                    *moved = true;
                }
                Ok(n) => self.inbound.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
        }
        if !self.inbound.is_empty() {
            match process.inbound_write(self.id, &self.inbound) {
                n if n > 0 => {
                    self.inbound.drain(..n as usize);
                    *moved = true;
                }
                EAGAIN => {}
                _ => return false, // the guest closed its end
            }
        }
        // Guest → outside.
        if self.outbound.is_empty() && !self.guest_done {
            match process.inbound_read(self.id, buf) {
                0 => {
                    self.guest_done = true;
                    let _ = self.stream.shutdown(Shutdown::Write);
                }
                n if n > 0 => {
                    self.outbound.extend_from_slice(&buf[..n as usize]);
                    *moved = true;
                }
                _ => {}
            }
        }
        if !self.outbound.is_empty() {
            match self.stream.write(&self.outbound) {
                Ok(n) => {
                    self.outbound.drain(..n);
                    if self.outbound.is_empty() && self.guest_done {
                        let _ = self.stream.shutdown(Shutdown::Write);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                Err(_) => return false,
            }
        }
        !(self.guest_done && self.outbound.is_empty() && self.outside_done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs() {
        let spec = |s| Spec::parse(s).map(|s| (s.listen.to_string(), s.guest));
        assert_eq!(spec("8000"), Some(("127.0.0.1:8000".into(), 8000)));
        assert_eq!(spec("8080:80"), Some(("127.0.0.1:8080".into(), 80)));
        assert_eq!(spec("0.0.0.0:8080:80"), Some(("0.0.0.0:8080".into(), 80)));
        assert_eq!(spec("[::1]:8080:80"), Some(("[::1]:8080".into(), 80)));
        assert_eq!(spec("x:80"), None);
        assert_eq!(spec("80:"), None);
    }
}
