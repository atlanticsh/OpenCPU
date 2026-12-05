//! What the guest process can reach outside its own memory.

use std::net::SocketAddr;

/// `-ENETUNREACH`: what the network calls return on a host without one.
const ENETUNREACH: i64 = -101;
const EBADF: i64 = -9;

/// The state of a host network connection or socket ([`Host::net_poll`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetStatus {
    /// A TCP connection is established (always true for UDP).
    pub connected: bool,
    /// Data (or end of file) can be read without waiting.
    pub readable: bool,
    /// Data can be written without waiting.
    pub writable: bool,
    /// The peer closed the connection.
    pub hup: bool,
    /// A failed connection's error (a negated `errno`), reported once.
    pub error: i64,
}

/// Returned by [`Host::read`] when no input is available yet: the guest's
/// `read` is suspended and [`Process::step`](crate::Process::step) returns
/// [`StepStatus::Blocked`](crate::StepStatus::Blocked) until the host has
/// input.
pub const WOULD_BLOCK: i64 = i64::MIN;

/// The outside world, as seen by a guest process: the terminal, the clock,
/// randomness. The CLI implements it with the real terminal; a browser
/// implements it with a terminal widget.
///
/// Return values follow the Linux convention: a byte count, or a negated
/// `errno` on error.
pub trait Host {
    /// Writes to file descriptor `fd` (1 = stdout, 2 = stderr). When `fd` is a
    /// terminal, the bytes are already output processed (`\n` → `\r\n`).
    fn write(&mut self, fd: i32, data: &[u8]) -> i64;

    /// Reads from file descriptor `fd` (0 = stdin). When stdin is a terminal,
    /// these are raw keystrokes as a terminal emulator sends them (`\r` for
    /// Enter, `0x7f` for Backspace, `0x03` for Ctrl-C): line editing, echo and
    /// signals are handled by the guest's terminal line discipline.
    ///
    /// Returns the number of bytes, 0 at end of input, or [`WOULD_BLOCK`] if
    /// nothing is available yet and the host cannot wait (a browser).
    fn read(&mut self, fd: i32, buf: &mut [u8]) -> i64;

    /// `true` if `fd` is a terminal.
    fn is_tty(&mut self, fd: i32) -> bool;

    /// The terminal's size as (rows, columns).
    fn window_size(&mut self) -> (u16, u16) {
        (24, 80)
    }

    /// The time of a Linux clock (`CLOCK_REALTIME` = 0, `CLOCK_MONOTONIC` =
    /// 1, …) as seconds and nanoseconds, or `None` for an unknown clock.
    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)>;

    /// Fills `buf` with random bytes.
    fn random(&mut self, buf: &mut [u8]);

    /// Called after every system call, with its number, arguments and
    /// result, for tracing (`strace`). Does nothing by default.
    fn trace_syscall(&mut self, _nr: u64, _args: [u64; 6], _result: i64) {}

    // ---- The network beyond the guest --------------------------------
    //
    // Guest sockets reach addresses outside the guest through these calls,
    // which never wait: a call that cannot finish yet returns `-EAGAIN`,
    // and the guest asks again after the host has had a chance to wait for
    // the network (see `StepStatus::Blocked`). Addresses are as the guest
    // sees them: 10.0.2.2 is the host machine itself and 10.0.2.3:53 its
    // DNS resolver, as in qemu's user-mode network. Without a network
    // (the default), everything is `-ENETUNREACH`.

    /// Starts a TCP connection to `addr` and returns its handle;
    /// [`Host::net_poll`] tells when it is established or failed.
    fn tcp_connect(&mut self, _addr: SocketAddr) -> Result<u64, i64> {
        Err(ENETUNREACH)
    }

    /// Opens a UDP socket and returns its handle.
    fn udp_open(&mut self) -> Result<u64, i64> {
        Err(ENETUNREACH)
    }

    /// Sends on a connection, or a datagram to `to`: the bytes sent, or a
    /// negated `errno` (`-EAGAIN` if it must wait).
    fn net_send(&mut self, _handle: u64, _data: &[u8], _to: Option<SocketAddr>) -> i64 {
        EBADF
    }

    /// Receives into `buf` (leaving the data queued with `peek`): the bytes
    /// received (0 at end of file) and, for UDP, the sender; or a negated
    /// `errno` (`-EAGAIN` if nothing has arrived).
    fn net_recv(
        &mut self,
        _handle: u64,
        _buf: &mut [u8],
        _peek: bool,
    ) -> (i64, Option<SocketAddr>) {
        (EBADF, None)
    }

    /// Where a connection or socket stands.
    fn net_poll(&mut self, _handle: u64) -> NetStatus {
        NetStatus::default()
    }

    /// Shuts down reading (0), writing (1) or both (2).
    fn net_shutdown(&mut self, _handle: u64, _how: i32) {}

    /// Closes a connection or socket the guest no longer uses.
    fn net_close(&mut self, _handle: u64) {}

    // ---- Images ---------------------------------------------------------

    /// `len` bytes at `offset` of the image the file system was mounted
    /// from ([`crate::Image`]), or `None` if they are not here yet: the
    /// host fetches them (an HTTP range request, say) and the guest asks
    /// again later, so a host that has them at hand answers at once. A
    /// guest asks for every piece it needs before waiting for any. Without
    /// an image this is never called.
    fn image_read(&mut self, _offset: u64, _len: u32) -> Option<Vec<u8>> {
        None
    }
}
