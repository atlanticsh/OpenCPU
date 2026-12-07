//! OpenCPU user mode: runs a Linux RISC-V program as a guest process.
//!
//! [`Process`] loads an RV64 ELF executable (static, or dynamically linked
//! with its loader from the file system), builds its initial stack
//! (`argv`, `envp`, auxiliary vector) the way Linux does, and runs it block by
//! block through the lifter and the IR interpreter. When the program makes a
//! system call, this crate answers it in place of a Linux kernel, reaching the
//! outside world only through a [`Host`] (terminal, clock, randomness).
//!
//! ```no_run
//! use opencpu_user::{Host, Process};
//!
//! struct Terminal;
//! impl Host for Terminal {
//!     fn write(&mut self, _fd: i32, data: &[u8]) -> i64 {
//!         print!("{}", String::from_utf8_lossy(data));
//!         data.len() as i64
//!     }
//!     fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 { 0 }
//!     fn is_tty(&mut self, _fd: i32) -> bool { false }
//!     fn clock(&mut self, _id: i32) -> Option<(i64, i64)> { Some((0, 0)) }
//!     fn random(&mut self, buf: &mut [u8]) { buf.fill(4) }
//! }
//!
//! let elf = std::fs::read("hello.elf").unwrap();
//! let mut process = Process::load(&elf, &[b"hello"], &[], [0; 16]).unwrap();
//! let exit = process.run(&mut Terminal).unwrap();
//! println!("{exit}");
//! ```
//!
//! Files live in an in-memory [`Fs`]: a directory tree with files,
//! symbolic and hard links and device files, which can be loaded from a tar
//! archive or mounted from an [`Image`], whose files are fetched by the
//! host only when a program needs them.
//!
//! Programs can start others (`fork`, `vfork`, `execve`, `wait4`) and
//! threads (`clone` with `CLONE_THREAD`, `futex`), talk through pipes and
//! socket pairs, wait on many descriptors (`epoll`, `poll`, `select`), use
//! event descriptors (`eventfd`, `timerfd`, `signalfd`) and timers, and
//! handle signals; a round-robin scheduler runs every thread in turn, one at
//! a time. Sockets reach each other inside the guest (Unix, and TCP and
//! UDP over loopback) and the outside world through the host's network
//! calls (`HostNet` gives a host this machine's network, with the
//! `host-net` feature). Processes belong to users (permissions are
//! checked), to process groups and sessions (job control: stops,
//! background groups, `SIGTTIN`/`SIGTTOU`), and have resource limits and
//! CPU time; pseudo-terminals, `inotify` and record locks are there for the
//! programs that use them.

#![forbid(unsafe_code)]

mod cache;
mod elf;
mod errno;
mod events;
mod fd;
mod files;
mod fs;
mod futex;
mod hash;
mod host;
#[cfg(feature = "host-net")]
mod host_net;
mod image;
mod inotify;
pub mod jit;
mod locks;
mod memory;
mod mm;
mod pipe;
mod process;
mod procfs;
mod pty;
mod signal;
mod snapshot;
mod socket;
mod syscall;
mod tar;
mod task;
mod timers;
mod transfer;
mod tty;
mod wisp;

pub use elf::{LoadError, LoadedElf};
pub use fs::{Device, Fs, Ino, Node, NodeKind, ROOT, Timespec, Who};
pub use host::{Host, NetStatus, WOULD_BLOCK};
#[cfg(feature = "host-net")]
pub use host_net::HostNet;
pub use image::{HEADER_LEN as IMAGE_HEADER_LEN, Image, ImageError};
pub use jit::JitEngine;
#[cfg(feature = "wasmtime")]
pub use jit::WasmtimeJit;
pub use memory::{GuestMemory, PAGE_SIZE};
pub use process::{
    Activity, BootOptions, DirEntry, Exit, ExitReport, FileStat, FileType, ForkSpec, FsEvent,
    ImageLoad, Limit, Pid, ProcEvent, Process, Signal, SpawnSpec, Spawned, Stdio, StepStatus,
    WaitReason, WriteOptions,
};
pub use snapshot::{SnapshotError, image_of as snapshot_image, unpack_snapshot};
pub use tar::TarError;
pub use wisp::WispNet;

/// Whether an error from [`Process::spawn`] means "not yet": files of the
/// image are on their way from the host; call it again once they are here.
pub fn is_pending(error: i64) -> bool {
    error == image::PENDING
}
