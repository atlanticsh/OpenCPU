//! Snapshots: a whole guest system (every process and thread, their
//! memory, descriptors and signals, the file system, the terminal) saved
//! to bytes and restored later, in this process or another, on another
//! machine or in a browser. A program started once and saved where it
//! waits for input (Python at its prompt, with its modules imported)
//! starts again from there in the time it takes to read the bytes.
//!
//! The format is this crate's own: little-endian integers, and objects
//! that several owners share (a page that `fork` left to two processes, a
//! file's contents also mapped in memory, an open file description in two
//! descriptor tables, a pipe's buffer) written once, where first met, and
//! referred to by number after that, so that sharing survives the round
//! trip. Translated blocks and compiled code are not saved: they are made
//! again as the restored program runs.
//!
//! What a snapshot cannot hold yet: sockets (a system with one open
//! cannot be saved), and the host's side of things (its terminal, its
//! network). Every restored copy starts with the same memory, so seeds
//! drawn before saving (Python's string hashing, a `random` module
//! imported before) are the same in all of them.
//!
//! Time goes on: monotonic clocks continue from where they were when
//! saved (a restored process sees no jump back), and timers keep the time
//! they had left.

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

/// The format's first bytes, and its version.
const MAGIC: &[u8; 8] = b"OCPUSNAP";
pub(crate) const VERSION: u32 = 1;

/// Why a snapshot could not be made or restored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SnapshotError {
    /// Something in the system cannot be saved yet (a socket).
    Unsupported(&'static str),
    /// Not a snapshot, or one this version cannot read.
    Format(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnapshotError::Unsupported(what) => write!(f, "cannot save a snapshot with {what}"),
            SnapshotError::Format(why) => write!(f, "not a usable snapshot: {why}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

pub(crate) type Result<T> = std::result::Result<T, SnapshotError>;

fn corrupt<T>(why: &str) -> Result<T> {
    Err(SnapshotError::Format(why.to_string()))
}

/// Kinds of shared objects, each numbered on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Blob,
    Page,
    SharedPage,
    PipeBuffer,
    EventFd,
    TimerFd,
    SignalFd,
    Epoll,
}

/// Writes a snapshot.
pub(crate) struct Writer {
    pub buf: Vec<u8>,
    seen: HashMap<(Kind, usize), u32>,
    counts: HashMap<Kind, u32>,
}

impl Writer {
    pub fn new() -> Writer {
        let mut w = Writer {
            buf: Vec::new(),
            seen: HashMap::new(),
            counts: HashMap::new(),
        };
        w.buf.extend_from_slice(MAGIC);
        w.u32(VERSION);
        w
    }

    pub fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }

    pub fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn i64(&mut self, v: i64) {
        self.u64(v as u64);
    }

    pub fn i128(&mut self, v: i128) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub fn bytes(&mut self, v: &[u8]) {
        self.usize(v.len());
        self.buf.extend_from_slice(v);
    }

    pub fn opt_i128(&mut self, v: Option<i128>) {
        self.bool(v.is_some());
        if let Some(v) = v {
            self.i128(v);
        }
    }

    /// An object shared through `rc`: written by `body` the first time,
    /// by number after.
    pub fn shared<T: ?Sized>(
        &mut self,
        kind: Kind,
        rc: &Rc<T>,
        body: impl FnOnce(&mut Writer, &T) -> Result<()>,
    ) -> Result<()> {
        let key = (kind, Rc::as_ptr(rc).cast::<u8>() as usize);
        if let Some(&id) = self.seen.get(&key) {
            self.u8(0);
            self.u32(id);
            return Ok(());
        }
        let count = self.counts.entry(kind).or_insert(0);
        let id = *count;
        *count += 1;
        self.seen.insert(key, id);
        self.u8(1);
        body(self, rc)
    }
}

/// Reads a snapshot.
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    objects: HashMap<Kind, Vec<Rc<dyn Any>>>,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Result<Reader<'a>> {
        let mut r = Reader {
            data,
            pos: 0,
            objects: HashMap::new(),
        };
        if r.take(MAGIC.len())? != MAGIC {
            return corrupt("missing the OCPUSNAP header");
        }
        let version = r.u32()?;
        if version != VERSION {
            return corrupt(&format!("format version {version}, expected {VERSION}"));
        }
        Ok(r)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| SnapshotError::Format("truncated".into()))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn at_end(&self) -> bool {
        self.pos == self.data.len()
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => corrupt("bad boolean"),
        }
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    pub fn i64(&mut self) -> Result<i64> {
        Ok(self.u64()? as i64)
    }

    pub fn i128(&mut self) -> Result<i128> {
        Ok(i128::from_le_bytes(
            self.take(16)?.try_into().expect("16 bytes"),
        ))
    }

    pub fn usize(&mut self) -> Result<usize> {
        usize::try_from(self.u64()?).or_else(|_| corrupt("size too large"))
    }

    /// A length that must fit in what is left (one byte per item at
    /// least), so a corrupt one cannot ask for absurd allocations.
    pub fn len(&mut self) -> Result<usize> {
        let n = self.usize()?;
        if n > self.data.len() - self.pos {
            return corrupt("length past the end");
        }
        Ok(n)
    }

    pub fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = self.len()?;
        Ok(self.take(n)?.to_vec())
    }

    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    pub fn opt_i128(&mut self) -> Result<Option<i128>> {
        Ok(if self.bool()? {
            Some(self.i128()?)
        } else {
            None
        })
    }

    /// An object written with [`Writer::shared`].
    pub fn shared<T: 'static>(
        &mut self,
        kind: Kind,
        body: impl FnOnce(&mut Reader<'a>) -> Result<Rc<T>>,
    ) -> Result<Rc<T>> {
        match self.u8()? {
            0 => {
                let id = self.u32()? as usize;
                let any = self
                    .objects
                    .get(&kind)
                    .and_then(|list| list.get(id))
                    .cloned()
                    .ok_or_else(|| SnapshotError::Format(format!("unknown {kind:?} {id}")))?;
                any.downcast::<T>()
                    .or_else(|_| corrupt("object of the wrong type"))
            }
            1 => {
                // Numbered in the order they were first written, so the
                // body's own shared objects come after.
                let slot = {
                    let list = self.objects.entry(kind).or_default();
                    list.push(Rc::new(()));
                    list.len() - 1
                };
                let rc = body(self)?;
                self.objects.get_mut(&kind).expect("pushed above")[slot] =
                    Rc::clone(&rc) as Rc<dyn Any>;
                Ok(rc)
            }
            _ => corrupt("bad object tag"),
        }
    }
}

/// The host as a restored system sees it: monotonic clocks moved by
/// `shift`, so that they continue from the time the snapshot was saved.
pub(crate) struct Shifted<'a> {
    pub host: &'a mut dyn crate::Host,
    pub shift: i128,
}

/// Clocks that tell the time of day, not time since some start: left as
/// they are (`CLOCK_REALTIME`, `_COARSE`, `_ALARM`, `CLOCK_TAI`).
fn wall_clock(id: i32) -> bool {
    matches!(id, 0 | 5 | 8 | 11)
}

impl crate::Host for Shifted<'_> {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        self.host.write(fd, data)
    }
    fn read(&mut self, fd: i32, buf: &mut [u8]) -> i64 {
        self.host.read(fd, buf)
    }
    fn is_tty(&mut self, fd: i32) -> bool {
        self.host.is_tty(fd)
    }
    fn window_size(&mut self) -> (u16, u16) {
        self.host.window_size()
    }
    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        let (sec, nsec) = self.host.clock(clock_id)?;
        if wall_clock(clock_id) {
            return Some((sec, nsec));
        }
        let ns = i128::from(sec) * 1_000_000_000 + i128::from(nsec) + self.shift;
        Some((
            ns.div_euclid(1_000_000_000) as i64,
            ns.rem_euclid(1_000_000_000) as i64,
        ))
    }
    fn random(&mut self, buf: &mut [u8]) {
        self.host.random(buf);
    }
    fn trace_syscall(&mut self, nr: u64, args: [u64; 6], result: i64) {
        self.host.trace_syscall(nr, args, result);
    }
    fn tcp_connect(&mut self, addr: std::net::SocketAddr) -> std::result::Result<u64, i64> {
        self.host.tcp_connect(addr)
    }
    fn udp_open(&mut self) -> std::result::Result<u64, i64> {
        self.host.udp_open()
    }
    fn net_send(&mut self, handle: u64, data: &[u8], to: Option<std::net::SocketAddr>) -> i64 {
        self.host.net_send(handle, data, to)
    }
    fn net_recv(
        &mut self,
        handle: u64,
        buf: &mut [u8],
        peek: bool,
    ) -> (i64, Option<std::net::SocketAddr>) {
        self.host.net_recv(handle, buf, peek)
    }
    fn net_poll(&mut self, handle: u64) -> crate::NetStatus {
        self.host.net_poll(handle)
    }
    fn net_shutdown(&mut self, handle: u64, how: i32) {
        self.host.net_shutdown(handle, how);
    }
    fn net_close(&mut self, handle: u64) {
        self.host.net_close(handle);
    }
}

/// The host's monotonic time, in nanoseconds.
pub(crate) fn host_monotonic(host: &mut dyn crate::Host) -> i128 {
    host.clock(1)
        .map_or(0, |(s, ns)| i128::from(s) * 1_000_000_000 + i128::from(ns))
}
