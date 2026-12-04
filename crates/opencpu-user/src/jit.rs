//! Running hot blocks as WebAssembly.
//!
//! The interpreter counts how often each block runs. A block that runs
//! [`HOT`] times is queued, and queued blocks are compiled together by
//! [`opencpu_backend_wasm`] into one module, which a [`JitEngine`] (wasmtime
//! natively, the browser's own engine on the web) instantiates. From then
//! on the block runs as Wasm, and compiled blocks jump to each other
//! without coming back to the runtime until something needs it: a system
//! call, a fault, a block that is not compiled, or the end of the slice.
//!
//! Compiled code is shared by every process. A block is known by its
//! address and the bytes of its code, so processes that run the same
//! program (a shell starting `cc` a hundred times, `go build` starting the
//! compiler for every package) count runs together and compile each block
//! once; a process adopts a compiled block the first time it interprets it.
//! The compiled functions take the process's context as an argument, so
//! one function serves them all.
//!
//! Engines free compiled code only all at once, so past [`MAX_SLOTS`]
//! compiled blocks the JIT starts over: a fresh engine, nothing compiled,
//! and what is still hot is compiled again.
//!
//! The backend documents the ABI. Here: per process, a context (the lookup
//! table from guest addresses to compiled blocks) in the engine's state
//! memory; table slots handed out in order; and the helpers' meaning,
//! shared by every engine ([`load`], [`store`], [`float`]).

use std::collections::HashMap;

use opencpu_backend_wasm as backend;
use opencpu_interp::Memory;
use opencpu_ir::Block;

use crate::memory::GuestMemory;

/// Runs after which a block is compiled.
pub(crate) const HOT: u32 = 50;
/// Hot blocks compiled together: compiling has a cost per module, and
/// wasmtime compiles a module's functions in parallel.
pub(crate) const BATCH: usize = 64;
/// Interpreted blocks after which queued blocks are compiled even if the
/// batch is not full, so that a small program's few hot loops do not wait.
pub(crate) const BATCH_WAIT: u64 = 100_000;
/// Compiled blocks after which the JIT starts over to free their code.
pub(crate) const MAX_SLOTS: u32 = 100_000;

/// What runs compiled blocks: instantiates modules and calls their
/// functions, with the backend's imports (see [`opencpu_backend_wasm`]).
pub trait JitEngine {
    /// Instantiates a module compiled for table slots `first_slot` to
    /// `first_slot + count - 1`, growing the table if needed.
    fn load(&mut self, wasm: &[u8], first_slot: u32, count: u32) -> Result<(), String>;

    /// Allocates a context of
    /// [`CTX_SIZE`](opencpu_backend_wasm::CTX_SIZE) bytes in the state
    /// memory, at or after [`STATE_SIZE`](opencpu_backend_wasm::STATE_SIZE),
    /// every byte 0xff (an empty lookup table). Returns its offset.
    fn new_context(&mut self) -> u32;

    /// Frees a context from [`JitEngine::new_context`].
    fn free_context(&mut self, ctx: u32);

    /// Writes `data` to the state memory at `offset`.
    fn write_state(&mut self, offset: u32, data: &[u8]);

    /// Reads the state memory at `offset` into `buf`.
    fn read_state(&mut self, offset: u32, buf: &mut [u8]);

    /// Drops every compiled module and context: what was compiled is gone,
    /// and slots and contexts start over. The memory goes back to the host.
    fn reset(&mut self);

    /// Calls the block in `slot` with context `ctx` and returns the
    /// [`ExitCode`](opencpu_backend_wasm::ExitCode) number. The helpers
    /// work on `mem` while it runs (see [`load`], [`store`], [`float`]).
    ///
    /// # Panics
    ///
    /// If the Wasm code traps, which is a bug in the backend.
    fn call(&mut self, slot: u32, ctx: u32, mem: &mut GuestMemory) -> u32;
}

/// The `load` helper: the `size` bytes at `addr`, zero-extended, and
/// whether the access faulted (then the value is
/// [`LOAD_FAULT`](opencpu_backend_wasm::LOAD_FAULT)).
pub fn load(mem: &mut GuestMemory, addr: i64, size: i32) -> (i64, bool) {
    match mem.load(addr as u64, size as usize) {
        Ok(v) => (v as i64, false),
        Err(_) => (backend::LOAD_FAULT, true),
    }
}

/// The `store` helper: 1 if the access faulted.
pub fn store(mem: &mut GuestMemory, addr: i64, size: i32, value: i64) -> i32 {
    i32::from(mem.store(addr as u64, size as usize, value as u64).is_err())
}

/// The `float` helper: the value and the exception flags.
///
/// # Panics
///
/// If `op` or `fmt` is not a number the backend uses.
pub fn float(op: i32, fmt: i32, a: i64, b: i64, c: i64, rm: i32) -> (i64, i32) {
    let r = opencpu_interp::float::eval(
        backend::float_op(op as u32).expect("a float operation the backend knows"),
        backend::float_format(fmt as u32).expect("a float format the backend knows"),
        [a as u64 as u128, b as u64 as u128, c as u64 as u128],
        rm as u8,
    );
    (r as u64 as i64, (r >> 64) as i32)
}

/// The JIT of a [`Process`](crate::Process) and every process it starts.
pub(crate) struct Jit {
    pub engine: Box<dyn JitEngine>,
    /// The next free table slot: also the number of blocks compiled since
    /// the last reset.
    pub next_slot: u32,
    /// Blocks compiled in total, across resets.
    pub compiled: u64,
    /// Runs after which a block is compiled ([`HOT`] by default).
    pub hot: u32,
    /// Compiled blocks after which the JIT starts over ([`MAX_SLOTS`] by
    /// default).
    pub max_slots: u32,
    /// Shared blocks by address and code bytes.
    ids: HashMap<(u64, Box<[u8]>), u32>,
    pub shared: Vec<Shared>,
    /// Shared blocks waiting to be compiled.
    pub queue: Vec<u32>,
    /// The block count when the oldest of them was queued.
    pub queue_since: u64,
}

/// A block as every process sees it: its runs in all processes, and its
/// compiled code.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    pub hits: u32,
    /// Queued for compilation, or found not compilable.
    pub queued: bool,
    pub slot: Option<u32>,
    /// The block to compile, while queued.
    pub block: Option<Block>,
}

impl Jit {
    pub fn new(engine: Box<dyn JitEngine>) -> Jit {
        Jit {
            engine,
            next_slot: 0,
            compiled: 0,
            hot: HOT,
            max_slots: MAX_SLOTS,
            ids: HashMap::new(),
            shared: Vec::new(),
            queue: Vec::new(),
            queue_since: 0,
        }
    }

    /// The shared block at `pc` with this code, created if new. `code` is
    /// `None` when the code could not be read: the block is then not
    /// shared with anything.
    pub fn intern(&mut self, pc: u64, code: Option<Box<[u8]>>) -> u32 {
        let new = self.shared.len() as u32;
        let Some(code) = code else {
            self.shared.push(Shared::default());
            return new;
        };
        *self.ids.entry((pc, code)).or_insert_with(|| {
            self.shared.push(Shared::default());
            new
        })
    }

    /// Starts over: no compiled code, no shared blocks. Every process must
    /// forget its compiled blocks and context too
    /// ([`Translations::forget_jit`](crate::cache::Translations::forget_jit)).
    pub fn reset(&mut self) {
        self.engine.reset();
        self.next_slot = 0;
        self.ids.clear();
        self.shared.clear();
        self.queue.clear();
    }
}

/// The bytes of a block's code, to tell blocks apart across processes.
pub(crate) fn code_bytes(mem: &GuestMemory, block: &Block) -> Option<Box<[u8]>> {
    let end = block
        .insts
        .last()
        .map_or(block.start, |i| i.addr + u64::from(i.len));
    let mut bytes = Vec::with_capacity((end - block.start) as usize + 1);
    let mut a = block.start;
    while a < end {
        bytes.extend_from_slice(&mem.fetch_u16(a)?.to_le_bytes());
        a += 2;
    }
    Some(bytes.into_boxed_slice())
}

/// Writes the lookup entry for the block at `pc` in `slot`.
pub(crate) fn set_entry(engine: &mut dyn JitEngine, ctx: u32, pc: u64, slot: u32) {
    let mut e = [0u8; 16];
    e[..8].copy_from_slice(&pc.to_le_bytes());
    e[8..12].copy_from_slice(&slot.to_le_bytes());
    engine.write_state(ctx + backend::lookup_index(pc) * 16, &e);
}

/// Clears the lookup entry of `pc`, if it still holds `pc`.
pub(crate) fn clear_entry(engine: &mut dyn JitEngine, ctx: u32, pc: u64) {
    let at = ctx + backend::lookup_index(pc) * 16;
    let mut old = [0u8; 8];
    engine.read_state(at, &mut old);
    if u64::from_le_bytes(old) == pc {
        engine.write_state(at, &[0xff; 8]);
    }
}

#[cfg(feature = "wasmtime")]
mod wasmtime_engine;
#[cfg(feature = "wasmtime")]
pub use wasmtime_engine::WasmtimeJit;
