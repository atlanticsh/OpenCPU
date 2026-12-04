//! The JIT in the browser: a [`JitEngine`] on the browser's own WebAssembly
//! engine (`js/jit.js`), with the helpers exported from this module so that
//! compiled code calls them directly.

use std::cell::{Cell, RefCell};

use opencpu_backend_wasm as backend;
use opencpu_user::GuestMemory;
use opencpu_user::JitEngine;
use opencpu_user::jit::{float, load, store};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/js/jit.js")]
extern "C" {
    type Jit;

    #[wasm_bindgen(static_method_of = Jit)]
    fn supported() -> bool;

    #[wasm_bindgen(constructor)]
    fn new(exports: JsValue, state_bytes: u32) -> Jit;

    #[wasm_bindgen(method, catch)]
    fn load(this: &Jit, wasm: &[u8], first_slot: u32, count: u32) -> Result<(), JsValue>;

    #[wasm_bindgen(method)]
    fn grow(this: &Jit, bytes: u32);

    #[wasm_bindgen(method)]
    fn write(this: &Jit, offset: u32, data: &[u8]);

    #[wasm_bindgen(method)]
    fn read(this: &Jit, offset: u32, buf: &mut [u8]);

    #[wasm_bindgen(method, catch)]
    fn call(this: &Jit, slot: u32, ctx: u32) -> Result<u32, JsValue>;
}

thread_local! {
    /// The running process's memory while compiled code runs.
    static GUEST: RefCell<GuestMemory> = RefCell::new(GuestMemory::new());
    static FAULTED: Cell<bool> = const { Cell::new(false) };
    static FLAGS: Cell<i32> = const { Cell::new(0) };
}

/// The `load` helper, imported by compiled modules (not for JavaScript).
#[wasm_bindgen]
pub fn ocpu_jit_load(addr: i64, size: i32) -> i64 {
    GUEST.with(|g| {
        let (v, faulted) = load(&mut g.borrow_mut(), addr, size);
        FAULTED.set(faulted);
        v
    })
}

/// The `faulted` helper.
#[wasm_bindgen]
pub fn ocpu_jit_faulted() -> i32 {
    i32::from(FAULTED.get())
}

/// The `store` helper.
#[wasm_bindgen]
pub fn ocpu_jit_store(addr: i64, size: i32, value: i64) -> i32 {
    GUEST.with(|g| store(&mut g.borrow_mut(), addr, size, value))
}

/// The `float` helper.
#[wasm_bindgen]
pub fn ocpu_jit_float(op: i32, fmt: i32, a: i64, b: i64, c: i64, rm: i32) -> i64 {
    let (v, flags) = float(op, fmt, a, b, c, rm);
    FLAGS.set(flags);
    v
}

/// The `float_flags` helper.
#[wasm_bindgen]
pub fn ocpu_jit_float_flags() -> i32 {
    FLAGS.get()
}

/// The browser engine.
pub(crate) struct BrowserJit {
    jit: Jit,
    exports: JsValue,
    next_context: u32,
    free_contexts: Vec<u32>,
}

impl BrowserJit {
    /// The engine, if this browser runs tail calls (Chrome 112, Firefox
    /// 121, Safari 18.2 and later).
    pub fn new() -> Option<BrowserJit> {
        if !Jit::supported() {
            return None;
        }
        let exports = wasm_bindgen::exports();
        Some(BrowserJit {
            jit: Jit::new(exports.clone(), backend::STATE_SIZE),
            exports,
            next_context: backend::STATE_SIZE,
            free_contexts: Vec::new(),
        })
    }
}

impl JitEngine for BrowserJit {
    fn load(&mut self, wasm: &[u8], first_slot: u32, count: u32) -> Result<(), String> {
        self.jit
            .load(wasm, first_slot, count)
            .map_err(|e| format!("{e:?}"))
    }

    fn new_context(&mut self) -> u32 {
        let ctx = self.free_contexts.pop().unwrap_or_else(|| {
            let ctx = self.next_context;
            self.next_context += backend::CTX_SIZE;
            self.jit.grow(self.next_context);
            ctx
        });
        self.jit.write(ctx, &vec![0xff; backend::CTX_SIZE as usize]);
        ctx
    }

    fn free_context(&mut self, ctx: u32) {
        self.free_contexts.push(ctx);
    }

    fn reset(&mut self) {
        // The old memory, table and instances become garbage.
        self.jit = Jit::new(self.exports.clone(), backend::STATE_SIZE);
        self.next_context = backend::STATE_SIZE;
        self.free_contexts.clear();
    }

    fn write_state(&mut self, offset: u32, data: &[u8]) {
        self.jit.write(offset, data);
    }

    fn read_state(&mut self, offset: u32, buf: &mut [u8]) {
        self.jit.read(offset, buf);
    }

    fn call(&mut self, slot: u32, ctx: u32, mem: &mut GuestMemory) -> u32 {
        GUEST.with(|g| std::mem::swap(mem, &mut g.borrow_mut()));
        let result = self.jit.call(slot, ctx);
        GUEST.with(|g| std::mem::swap(mem, &mut g.borrow_mut()));
        match result {
            Ok(code) => code,
            Err(e) => panic!("compiled guest code trapped (a backend bug): {e:?}"),
        }
    }
}
