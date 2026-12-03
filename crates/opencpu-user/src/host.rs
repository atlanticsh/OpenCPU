//! What the guest process can reach outside its own memory.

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
}
