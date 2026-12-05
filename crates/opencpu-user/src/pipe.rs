//! Pipes: a byte buffer between a read end and a write end.
//!
//! Each end lives in an open file description. When the last description
//! of the write end goes away (every descriptor closed, in every process),
//! readers see end of file; when the read end goes away, writers get
//! `EPIPE` and `SIGPIPE`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// Bytes a pipe holds before writers wait (Linux's default, 64 KiB).
pub const CAPACITY: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct Buffer {
    pub data: VecDeque<u8>,
    pub readers: usize,
    pub writers: usize,
    /// Counts changes (data in or out, an end closed), so that
    /// edge-triggered `epoll` sees new data even if the pipe was already
    /// readable.
    pub generation: u64,
    /// Bytes read out so far: where `data` starts in the stream, which
    /// Unix sockets use to keep passed descriptors with their bytes.
    pub consumed: u64,
}

/// One end of a pipe. Dropping it (when its description is closed for
/// good) updates the count of open ends.
#[derive(Debug)]
pub struct End {
    pub buffer: Rc<RefCell<Buffer>>,
    pub write: bool,
}

impl Drop for End {
    fn drop(&mut self) {
        let mut b = self.buffer.borrow_mut();
        b.generation += 1;
        if self.write {
            b.writers -= 1;
        } else {
            b.readers -= 1;
        }
    }
}

/// A new pipe's read and write ends.
pub fn new() -> (End, End) {
    let buffer = Rc::new(RefCell::new(Buffer {
        data: VecDeque::new(),
        readers: 1,
        writers: 1,
        generation: 0,
        consumed: 0,
    }));
    (
        End {
            buffer: Rc::clone(&buffer),
            write: false,
        },
        End {
            buffer,
            write: true,
        },
    )
}

/// A new end on an existing buffer, counted as an open end of its kind
/// (restoring a snapshot).
pub(crate) fn attach(buffer: &Rc<RefCell<Buffer>>, write: bool) -> End {
    {
        let mut b = buffer.borrow_mut();
        if write {
            b.writers += 1;
        } else {
            b.readers += 1;
        }
    }
    End {
        buffer: Rc::clone(buffer),
        write,
    }
}
