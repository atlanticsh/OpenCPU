//! JavaScript bindings for OpenCPU user mode: run a RISC-V Linux program in
//! the browser (or Node), on the user's own machine.
//!
//! ```js
//! import init, { GuestProcess, StepResult } from './opencpu_wasm.js'
//!
//! await init()
//! const elf = new Uint8Array(await (await fetch('/hello.elf')).arrayBuffer())
//! const p = new GuestProcess(elf, ['hello'], ['HOME=/'], (fd, bytes) => {
//!   console.log(fd, new TextDecoder().decode(bytes))
//! })
//! let status
//! while ((status = p.step(100_000)) !== StepResult.Exited) {
//!   // In a Web Worker: yield between slices; on StepResult.Blocked, wait for
//!   // keystrokes and pass them to p.push_input(bytes).
//! }
//! console.log(p.exit_description)
//! ```
//!
//! A whole system starts from a tar image (`GuestProcess.fromImage`): its
//! files become the guest's file system, and one of its programs runs
//! (a shell, for instance), able to start the others.
//!
//! The program runs in slices (`step`), so a Web Worker can interleave it
//! with messages from the page. Output reaches JavaScript through the
//! callback; keyboard input goes in with `push_input`, and the guest's
//! terminal line discipline handles echo, line editing and Ctrl-C.

mod jit;

use std::collections::VecDeque;

use js_sys::{Function, Reflect, Uint8Array};
use opencpu_user::{Exit, Fs, Host, Process, ROOT, StepStatus, WOULD_BLOCK};
use wasm_bindgen::prelude::*;

/// The browser side of the guest: output callback, keyboard input, terminal
/// size, clocks, randomness.
struct JsHost {
    on_output: Function,
    input: VecDeque<u8>,
    size: (u16, u16),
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

    fn read(&mut self, fd: i32, buf: &mut [u8]) -> i64 {
        if fd != 0 {
            return -9; // EBADF
        }
        if self.input.is_empty() {
            return WOULD_BLOCK;
        }
        let n = buf.len().min(self.input.len());
        for (dst, src) in buf.iter_mut().zip(self.input.drain(..n)) {
            *dst = src;
        }
        n as i64
    }

    fn window_size(&mut self) -> (u16, u16) {
        self.size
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

/// What [`GuestProcess::step`] stopped on.
#[wasm_bindgen]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepResult {
    /// Ran its whole budget; call `step` again.
    Running = 0,
    /// Every process is waiting: for keyboard input (call `push_input`,
    /// then `step`) or for a timer (call `step` after `wait_ms`).
    Blocked = 1,
    /// The program has exited.
    Exited = 2,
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
        GuestProcess::start(Fs::new(), "/", elf, argv, envp, on_output)
    }

    /// Unpacks the tar archive `image` as the guest's file system (over
    /// `/dev`, `/proc`, `/tmp`), then runs the executable at `path` in it,
    /// starting in directory `cwd`. Dynamically linked programs find their
    /// loader and libraries in the image.
    #[wasm_bindgen(js_name = fromImage)]
    pub fn from_image(
        image: &[u8],
        path: String,
        cwd: String,
        argv: Vec<String>,
        envp: Vec<String>,
        on_output: Function,
    ) -> Result<GuestProcess, JsError> {
        let mut fs = Fs::new();
        fs.extract_tar(image)?;
        let elf = fs
            .read_file(path.as_bytes())
            .map_err(|_| JsError::new(&format!("{path}: not found in the image")))?
            .to_vec();
        GuestProcess::start(fs, &cwd, &elf, argv, envp, on_output)
    }

    fn start(
        fs: Fs,
        cwd: &str,
        elf: &[u8],
        argv: Vec<String>,
        envp: Vec<String>,
        on_output: Function,
    ) -> Result<GuestProcess, JsError> {
        let mut host = JsHost {
            on_output,
            input: VecDeque::new(),
            size: (24, 80),
        };
        let mut seed = [0u8; 16];
        host.random(&mut seed);
        let cwd = fs
            .lookup(ROOT, cwd.as_bytes(), true)
            .map_err(|_| JsError::new(&format!("{cwd}: no such directory")))?;
        let argv: Vec<&[u8]> = argv.iter().map(|s| s.as_bytes()).collect();
        let envp: Vec<&[u8]> = envp.iter().map(|s| s.as_bytes()).collect();
        let process = Process::load_with_fs(fs, cwd, elf, &argv, &envp, seed)?;
        Ok(GuestProcess {
            process,
            host,
            exit: None,
        })
    }

    /// Compiles hot guest code to WebAssembly from now on, run by the
    /// browser's own engine. Returns false (and keeps interpreting) if the
    /// browser lacks WebAssembly tail calls.
    pub fn enable_jit(&mut self) -> bool {
        match jit::BrowserJit::new() {
            Some(engine) => {
                self.process.set_jit(Box::new(engine));
                true
            }
            None => false,
        }
    }

    /// Runs at most `max_blocks` translated blocks, stopping early if the
    /// program exits or waits for keyboard input.
    pub fn step(&mut self, max_blocks: u32) -> Result<StepResult, JsError> {
        if self.exit.is_some() {
            return Ok(StepResult::Exited);
        }
        let status = self
            .process
            .step(&mut self.host, u64::from(max_blocks))
            .map_err(|e| JsError::new(&format!("internal error: {e}")))?;
        Ok(match status {
            StepStatus::Running => StepResult::Running,
            StepStatus::Blocked => StepResult::Blocked,
            StepStatus::Exited(exit) => {
                self.exit = Some(exit);
                StepResult::Exited
            }
        })
    }

    /// After [`StepResult::Blocked`]: milliseconds until a sleeping process
    /// wakes up (`sleep`, a `poll` timeout), or `undefined` if only input
    /// can wake one.
    #[wasm_bindgen(getter)]
    pub fn wait_ms(&self) -> Option<f64> {
        let deadline = self.process.timer_deadline()?;
        let now = JsHost::performance_now().unwrap_or(0.0);
        Some((deadline as f64 / 1e6 - now).max(0.0))
    }

    /// Queues keystrokes as a terminal emulator sends them (xterm.js
    /// `onData`): `\r` for Enter, `0x7f` for Backspace, `0x03` for Ctrl-C.
    pub fn push_input(&mut self, bytes: &[u8]) {
        self.host.input.extend(bytes);
    }

    /// Sets the terminal size the program sees (`TIOCGWINSZ`); a change
    /// sends `SIGWINCH` to the programs in the foreground, as a terminal
    /// does.
    pub fn set_window_size(&mut self, rows: u16, cols: u16) {
        if self.host.size != (rows, cols) {
            self.host.size = (rows, cols);
            self.process.window_resized();
        }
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

    /// Guest instructions run so far, by every process.
    #[wasm_bindgen(getter)]
    pub fn instructions_executed(&self) -> f64 {
        self.process.instructions_executed() as f64
    }

    /// System calls made so far.
    #[wasm_bindgen(getter)]
    pub fn syscalls_executed(&self) -> f64 {
        self.process.syscalls_executed() as f64
    }

    /// Distinct blocks the running process has translated.
    #[wasm_bindgen(getter)]
    pub fn blocks_translated(&self) -> f64 {
        self.process.blocks_translated() as f64
    }

    /// Blocks compiled to WebAssembly so far.
    #[wasm_bindgen(getter)]
    pub fn blocks_compiled(&self) -> f64 {
        self.process.blocks_compiled() as f64
    }

    /// Processes alive or not yet collected.
    #[wasm_bindgen(getter)]
    pub fn process_count(&self) -> u32 {
        self.process.process_count() as u32
    }

    /// Threads alive, in every process.
    #[wasm_bindgen(getter)]
    pub fn thread_count(&self) -> u32 {
        self.process.thread_count() as u32
    }

    /// Bytes of guest memory in use (pages touched at least once), in every
    /// process.
    #[wasm_bindgen(getter)]
    pub fn memory_used(&self) -> f64 {
        self.process.memory_usage().0 as f64
    }

    /// Bytes of guest address space reserved, in every process.
    #[wasm_bindgen(getter)]
    pub fn memory_reserved(&self) -> f64 {
        self.process.memory_usage().1 as f64
    }
}
