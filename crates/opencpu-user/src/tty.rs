//! The terminal line discipline: what a Linux kernel does between the
//! keyboard and a program reading a terminal.
//!
//! Hosts deliver raw keystrokes (as a terminal emulator sends them) and
//! display raw bytes. In between, like the kernel's `n_tty`, this module:
//!
//! - in canonical mode (`ICANON`, the default), buffers a line, handles
//!   backspace (`VERASE`), kill-line (`VKILL`), word erase (`VWERASE`) and
//!   end-of-file (`VEOF`, Ctrl-D), and lets a `read` see only whole lines;
//! - in raw mode, hands every byte to `read` as soon as it arrives;
//! - echoes what is typed (`ECHO`), maps Enter's `\r` to `\n` (`ICRNL`) and
//!   output `\n` to `\r\n` (`ONLCR`);
//! - turns Ctrl-C, Ctrl-\ and Ctrl-Z into `SIGINT`, `SIGQUIT` and
//!   `SIGTSTP` (`ISIG`), echoing them as `^C`, `^\` and `^Z`;
//! - with `TOSTOP`, lets the system stop background writers.
//!
//! Programs change these settings with the `TCGETS`/`TCSETS` ioctls, which
//! use the kernel's `struct termios` layout (36 bytes on RISC-V).

use std::collections::VecDeque;

use crate::process::Signal;

// c_iflag
const ISTRIP: u32 = 0o40;
const INLCR: u32 = 0o100;
const IGNCR: u32 = 0o200;
const ICRNL: u32 = 0o400;
const IXON: u32 = 0o2000;
// c_oflag
const OPOST: u32 = 0o1;
const ONLCR: u32 = 0o4;
// c_cflag
const B38400: u32 = 0o17;
const CS8: u32 = 0o60;
const CREAD: u32 = 0o200;
// c_lflag
const ISIG: u32 = 0o1;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const ECHOE: u32 = 0o20;
const ECHOK: u32 = 0o40;
const ECHONL: u32 = 0o100;
const TOSTOP: u32 = 0o400;
const ECHOCTL: u32 = 0o1000;
const ECHOKE: u32 = 0o4000;
const IEXTEN: u32 = 0o100000;

// c_cc indices
const VINTR: usize = 0;
const VQUIT: usize = 1;
const VERASE: usize = 2;
const VKILL: usize = 3;
const VEOF: usize = 4;
const VMIN: usize = 6;
const VSUSP: usize = 10;
const VEOL: usize = 11;
const VWERASE: usize = 14;
const VEOL2: usize = 16;

/// Number of control characters in the kernel's `struct termios`.
const NCCS: usize = 19;
/// Size of the kernel's `struct termios`.
pub(crate) const TERMIOS_SIZE: usize = 4 * 4 + 1 + NCCS;

/// A terminal's settings and its pending input.
#[derive(Clone, Debug)]
pub(crate) struct Tty {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; NCCS],
    /// Input `read` can return now. Each entry is one delivery: a whole line
    /// in canonical mode (empty for end-of-file), a batch of bytes in raw
    /// mode. A `read` never returns more than one entry.
    ready: VecDeque<Vec<u8>>,
    /// The line being typed, in canonical mode.
    editing: Vec<u8>,
}

impl Default for Tty {
    /// The settings of a fresh Linux terminal (`stty sane`).
    fn default() -> Tty {
        let mut cc = [0u8; NCCS];
        cc[VINTR] = 0x03; // ^C
        cc[VQUIT] = 0x1c; // ^\
        cc[VERASE] = 0x7f; // DEL
        cc[VKILL] = 0x15; // ^U
        cc[VEOF] = 0x04; // ^D
        cc[VMIN] = 1;
        cc[8] = 0x11; // VSTART ^Q
        cc[9] = 0x13; // VSTOP ^S
        cc[VSUSP] = 0x1a; // ^Z
        cc[12] = 0x12; // VREPRINT ^R
        cc[13] = 0x0f; // VDISCARD ^O
        cc[VWERASE] = 0x17; // ^W
        cc[15] = 0x16; // VLNEXT ^V
        Tty {
            iflag: ICRNL | IXON,
            oflag: OPOST | ONLCR,
            cflag: B38400 | CS8 | CREAD,
            lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
            line: 0,
            cc,
            ready: VecDeque::new(),
            editing: Vec::new(),
        }
    }
}

impl Tty {
    /// The settings as the kernel's `struct termios`.
    pub(crate) fn termios(&self) -> [u8; TERMIOS_SIZE] {
        let mut t = [0u8; TERMIOS_SIZE];
        for (i, flag) in [self.iflag, self.oflag, self.cflag, self.lflag]
            .iter()
            .enumerate()
        {
            t[i * 4..i * 4 + 4].copy_from_slice(&flag.to_le_bytes());
        }
        t[16] = self.line;
        t[17..].copy_from_slice(&self.cc);
        t
    }

    /// Applies a `struct termios`. Leaving canonical mode makes the line
    /// being typed readable, as Linux does.
    pub(crate) fn set_termios(&mut self, t: &[u8; TERMIOS_SIZE]) {
        let flag = |i: usize| u32::from_le_bytes(t[i * 4..i * 4 + 4].try_into().unwrap());
        self.iflag = flag(0);
        self.oflag = flag(1);
        self.cflag = flag(2);
        self.lflag = flag(3);
        self.line = t[16];
        self.cc.copy_from_slice(&t[17..]);
        if !self.canonical() && !self.editing.is_empty() {
            self.ready.push_back(std::mem::take(&mut self.editing));
        }
    }

    /// Discards pending input (`TCSETSF`, `TCFLSH`).
    pub(crate) fn flush_input(&mut self) {
        self.ready.clear();
        self.editing.clear();
    }

    /// Bytes a `read` could return now (`FIONREAD`).
    pub(crate) fn available(&self) -> usize {
        self.ready.iter().map(Vec::len).sum()
    }

    fn canonical(&self) -> bool {
        self.lflag & ICANON != 0
    }

    /// `TOSTOP`: background processes writing get `SIGTTOU`.
    pub(crate) fn tostop(&self) -> bool {
        self.lflag & TOSTOP != 0
    }

    /// Reads pending input into `buf`. `None` means nothing is ready and the
    /// reader must wait for more keystrokes; `Some(0)` is end-of-file (or an
    /// empty non-blocking read in raw mode with `VMIN` = 0).
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> Option<usize> {
        let Some(mut chunk) = self.ready.pop_front() else {
            return (!self.canonical() && self.cc[VMIN] == 0).then_some(0);
        };
        let n = chunk.len().min(buf.len());
        buf[..n].copy_from_slice(&chunk[..n]);
        if n < chunk.len() {
            chunk.drain(..n);
            self.ready.push_front(chunk);
        }
        Some(n)
    }

    /// Processes raw keystrokes. Echo goes to `echo` (already output
    /// processed); a returned signal must be delivered to the reader.
    pub(crate) fn input(&mut self, bytes: &[u8], echo: &mut Vec<u8>) -> Option<Signal> {
        let mut raw_batch = Vec::new();
        let mut signal = None;
        let echoing = self.lflag & ECHO != 0;
        for &byte in bytes {
            let mut c = byte;
            if self.iflag & ISTRIP != 0 {
                c &= 0x7f;
            }
            if c == b'\r' {
                if self.iflag & IGNCR != 0 {
                    continue;
                }
                if self.iflag & ICRNL != 0 {
                    c = b'\n';
                }
            } else if c == b'\n' && self.iflag & INLCR != 0 {
                c = b'\r';
            }

            let isig = [self.cc[VINTR], self.cc[VQUIT], self.cc[VSUSP]];
            if self.lflag & ISIG != 0 && c != 0 && isig.contains(&c) {
                // Echoed as `^C`, with no newline: the shell prints its own.
                if echoing {
                    self.echo_char(c, echo);
                }
                self.flush_input();
                raw_batch.clear();
                signal = Some(if c == self.cc[VINTR] {
                    Signal::Int
                } else if c == self.cc[VQUIT] {
                    Signal::Quit
                } else {
                    Signal::Other(crate::signal::SIGTSTP)
                });
                continue;
            }

            if !self.canonical() {
                raw_batch.push(c);
                if echoing {
                    self.echo_char(c, echo);
                }
                continue;
            }

            if c == self.cc[VERASE] || c == 0x08 {
                if self.editing.pop().is_some() && echoing && self.lflag & ECHOE != 0 {
                    echo.extend_from_slice(b"\x08 \x08");
                }
            } else if c == self.cc[VKILL] {
                for _ in self.editing.drain(..) {
                    if echoing && self.lflag & ECHOKE != 0 {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            } else if self.lflag & IEXTEN != 0 && c == self.cc[VWERASE] {
                while self.editing.last() == Some(&b' ') {
                    self.editing.pop();
                    if echoing {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
                while self.editing.last().is_some_and(|&ch| ch != b' ') {
                    self.editing.pop();
                    if echoing {
                        echo.extend_from_slice(b"\x08 \x08");
                    }
                }
            } else if c == self.cc[VEOF] {
                // Ends the line without a newline; on an empty line, a read
                // returns 0 (end of file).
                self.ready.push_back(std::mem::take(&mut self.editing));
            } else if c == b'\n' || (c != 0 && (c == self.cc[VEOL] || c == self.cc[VEOL2])) {
                self.editing.push(c);
                self.ready.push_back(std::mem::take(&mut self.editing));
                if echoing || self.lflag & ECHONL != 0 {
                    echo.extend_from_slice(self.output(b"\n").as_slice());
                }
            } else {
                self.editing.push(c);
                if echoing {
                    self.echo_char(c, echo);
                }
            }
        }
        if !raw_batch.is_empty() {
            self.ready.push_back(raw_batch);
        }
        signal
    }

    /// Echoes one character: control characters as `^X` with `ECHOCTL`.
    fn echo_char(&self, c: u8, echo: &mut Vec<u8>) {
        if c == b'\n' {
            echo.extend_from_slice(self.output(b"\n").as_slice());
        } else if self.lflag & ECHOCTL != 0 && c < 0x20 && c != b'\t' {
            echo.extend_from_slice(&[b'^', c + 0x40]);
        } else {
            echo.push(c);
        }
    }

    /// Output processing for bytes written to the terminal: `\n` becomes
    /// `\r\n` when `OPOST` and `ONLCR` are set.
    pub(crate) fn output(&self, data: &[u8]) -> Vec<u8> {
        if self.oflag & OPOST == 0 || self.oflag & ONLCR == 0 {
            return data.to_vec();
        }
        let mut out = Vec::with_capacity(data.len() + data.len() / 16);
        for &b in data {
            if b == b'\n' {
                out.push(b'\r');
            }
            out.push(b);
        }
        out
    }
}

// ---- Snapshots ----------------------------------------------------------

use crate::snapshot::{Reader, Result as SnapResult, Writer};

impl Tty {
    pub(crate) fn save(&self, w: &mut Writer) {
        for v in [self.iflag, self.oflag, self.cflag, self.lflag] {
            w.u32(v);
        }
        w.u8(self.line);
        w.buf.extend_from_slice(&self.cc);
        w.usize(self.ready.len());
        for line in &self.ready {
            w.bytes(line);
        }
        w.bytes(&self.editing);
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<Tty> {
        let mut t = Tty {
            iflag: r.u32()?,
            oflag: r.u32()?,
            cflag: r.u32()?,
            lflag: r.u32()?,
            line: r.u8()?,
            cc: r.array::<NCCS>()?,
            ..Tty::default()
        };
        t.ready.clear();
        for _ in 0..r.len()? {
            t.ready.push_back(r.bytes()?);
        }
        t.editing = r.bytes()?;
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(tty: &mut Tty, keys: &[u8]) -> (Vec<u8>, Option<Signal>) {
        let mut echo = Vec::new();
        let signal = tty.input(keys, &mut echo);
        (echo, signal)
    }

    fn read_all(tty: &mut Tty) -> Option<Vec<u8>> {
        let mut buf = [0u8; 64];
        tty.read(&mut buf).map(|n| buf[..n].to_vec())
    }

    #[test]
    fn canonical_lines_with_editing() {
        let mut tty = Tty::default();
        // "helxy", backspace twice, "lo", Enter.
        let (echo, signal) = feed(&mut tty, b"helxy\x7f\x7flo\r");
        assert_eq!(signal, None);
        assert_eq!(echo, b"helxy\x08 \x08\x08 \x08lo\r\n");
        assert_eq!(read_all(&mut tty), Some(b"hello\n".to_vec()));
        // Nothing more until the next line.
        assert_eq!(read_all(&mut tty), None);
        feed(&mut tty, b"par");
        assert_eq!(read_all(&mut tty), None);
        feed(&mut tty, b"tial\r");
        assert_eq!(read_all(&mut tty), Some(b"partial\n".to_vec()));
    }

    #[test]
    fn reads_never_cross_lines_and_resume_partial() {
        let mut tty = Tty::default();
        feed(&mut tty, b"one\rtwo\r");
        let mut small = [0u8; 2];
        assert_eq!(tty.read(&mut small), Some(2)); // "on"
        assert_eq!(read_all(&mut tty), Some(b"e\n".to_vec()));
        assert_eq!(read_all(&mut tty), Some(b"two\n".to_vec()));
        assert_eq!(tty.available(), 0);
    }

    #[test]
    fn ctrl_d_and_kill_and_word_erase() {
        let mut tty = Tty::default();
        feed(&mut tty, b"abc\x15xy z\x17w\x04"); // ^U kills "abc", ^W erases "z"
        assert_eq!(read_all(&mut tty), Some(b"xy w".to_vec()));
        feed(&mut tty, b"\x04"); // ^D on an empty line
        assert_eq!(read_all(&mut tty), Some(Vec::new()));
    }

    #[test]
    fn ctrl_c_signals_and_discards_input() {
        let mut tty = Tty::default();
        let (echo, signal) = feed(&mut tty, b"rm -rf\x03");
        assert_eq!(signal, Some(Signal::Int));
        assert!(echo.ends_with(b"^C"));
        assert_eq!(tty.available(), 0);
        assert_eq!(read_all(&mut tty), None);
    }

    #[test]
    fn raw_mode_delivers_bytes_at_once() {
        let mut tty = Tty::default();
        let mut t = tty.termios();
        // cfmakeraw: clear ICRNL/IXON, OPOST, ECHO/ICANON/ISIG/IEXTEN.
        let iflag = u32::from_le_bytes(t[0..4].try_into().unwrap()) & !(ICRNL | IXON);
        let lflag =
            u32::from_le_bytes(t[12..16].try_into().unwrap()) & !(ECHO | ICANON | ISIG | IEXTEN);
        t[0..4].copy_from_slice(&iflag.to_le_bytes());
        t[4..8].copy_from_slice(&0u32.to_le_bytes());
        t[12..16].copy_from_slice(&lflag.to_le_bytes());
        tty.set_termios(&t);

        let (echo, signal) = feed(&mut tty, b"a\r\x03");
        assert!(echo.is_empty());
        assert_eq!(signal, None);
        assert_eq!(read_all(&mut tty), Some(b"a\r\x03".to_vec()));
        assert_eq!(tty.output(b"x\n"), b"x\n");
    }

    #[test]
    fn termios_round_trip_and_output_processing() {
        let tty = Tty::default();
        let mut other = Tty::default();
        other.set_termios(&tty.termios());
        assert_eq!(other.termios(), tty.termios());
        assert_eq!(tty.output(b"a\nb\n"), b"a\r\nb\r\n");
    }
}
