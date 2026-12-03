//! JavaScript bindings for OpenCPU user mode: run a RISC-V Linux program in
//! the browser (or Node), on the user's own machine.
//!
//! ```js
//! import init, { GuestProcess } from './opencpu_wasm.js'
//!
//! await init()
//! const elf = new Uint8Array(await (await fetch('/hello.elf')).arrayBuffer())
//! const p = new GuestProcess(elf, ['hello'], ['HOME=/'], (fd, bytes) => {
//!   console.log(fd, new TextDecoder().decode(bytes))
//! })
//! while (!p.step(100_000)) {}  // in a Web Worker, yield between steps
//! console.log(p.exit_description)
//! ```
//!
//! The program runs in slices (`step`), so a Web Worker can interleave it
//! with messages from the page. Output reaches JavaScript through the
//! callback; there is no input yet (reads see end of file).

use js_sys::{Function, Reflect, Uint8Array};
use opencpu_user::{Exit, Host, Process};
use wasm_bindgen::prelude::*;

/// The browser side of the guest: output callback, clocks, randomness.
struct JsHost {
    on_output: Function,
}

impl JsHost {
    /// `globalThis.performance.now()`, in milliseconds.
    fn performance_now() -> Option<f64> {
        let performance = Reflect::get(&js_sys::global(), &"performance".into()).ok()?;
        let now: Function = Reflect::get(&performance, &"now".into())
            .ok()?
            .dyn_into()
            .ok()?;
        now.call0(&performance).ok()?.as_f64()
    }
}

impl Host for JsHost {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        if fd != 1 && fd != 2 {
            return -9; // EBADF
        }
        let bytes = Uint8Array::from(data);
        match self.on_output.call2(&JsValue::NULL, &fd.into(), &bytes) {
            Ok(_) => data.len() as i64,
            Err(_) => -5, // EIO
        }
    }

    fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 {
        0
    }

    fn is_tty(&mut self, fd: i32) -> bool {
        // The page shows a terminal: line-buffered output, like a real one.
        (0..=2).contains(&fd)
    }

    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        let ms = match clock_id {
            0 | 5 => js_sys::Date::now(),
            1..=4 | 6 | 7 => Self::performance_now()?,
            _ => return None,
        };
        let ns = (ms * 1e6) as i64;
        Some((ns.div_euclid(1_000_000_000), ns.rem_euclid(1_000_000_000)))
    }

    fn random(&mut self, buf: &mut [u8]) {
        // crypto.getRandomValues, available in pages and workers.
        let filled = (|| {
            let crypto = Reflect::get(&js_sys::global(), &"crypto".into()).ok()?;
            let get: Function = Reflect::get(&crypto, &"getRandomValues".into())
                .ok()?
                .dyn_into()
                .ok()?;
            let array = Uint8Array::new_with_length(buf.len() as u32);
            get.call1(&crypto, &array).ok()?;
            array.copy_to(buf);
            Some(())
        })();
        if filled.is_none() {
            for b in buf.iter_mut() {
                *b = (js_sys::Math::random() * 256.0) as u8;
            }
        }
    }
}

/// A RISC-V Linux program running in the browser.
#[wasm_bindgen]
pub struct GuestProcess {
    process: Process,
    host: JsHost,
    exit: Option<Exit>,
}

#[wasm_bindgen]
impl GuestProcess {
    /// Loads a static RV64 Linux executable. `on_output(fd, bytes)` receives
    /// everything it writes to stdout (1) and stderr (2).
    #[wasm_bindgen(constructor)]
    pub fn new(
        elf: &[u8],
        argv: Vec<String>,
        envp: Vec<String>,
        on_output: Function,
    ) -> Result<GuestProcess, JsError> {
        let mut host = JsHost { on_output };
        let mut seed = [0u8; 16];
        host.random(&mut seed);
        let argv: Vec<&[u8]> = argv.iter().map(|s| s.as_bytes()).collect();
        let envp: Vec<&[u8]> = envp.iter().map(|s| s.as_bytes()).collect();
        let process = Process::load(elf, &argv, &envp, seed)?;
        Ok(GuestProcess {
            process,
            host,
            exit: None,
        })
    }

    /// Runs at most `max_blocks` translated blocks. Returns `true` once the
    /// program has exited.
    pub fn step(&mut self, max_blocks: u32) -> Result<bool, JsError> {
        if self.exit.is_none() {
            self.exit = self
                .process
                .step(&mut self.host, u64::from(max_blocks))
                .map_err(|e| JsError::new(&format!("internal error: {e}")))?;
        }
        Ok(self.exit.is_some())
    }

    /// The exit status a shell would show (128 + signal when killed), once
    /// the program has exited.
    #[wasm_bindgen(getter)]
    pub fn exit_status(&self) -> Option<i32> {
        self.exit.map(Exit::status)
    }

    /// "exited with status 3", "killed by SIGSEGV at pc 0x…", once exited.
    #[wasm_bindgen(getter)]
    pub fn exit_description(&self) -> Option<String> {
        self.exit.map(|e| e.to_string())
    }

    /// Translated blocks run so far.
    #[wasm_bindgen(getter)]
    pub fn blocks_executed(&self) -> f64 {
        self.process.blocks_executed() as f64
    }
}
