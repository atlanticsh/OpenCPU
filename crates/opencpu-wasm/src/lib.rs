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
//! A whole system starts from an image (`GuestImage`, made by `opencpu
//! image`) or a tar archive (`GuestProcess.fromTar`): its files become the
//! guest's file system, and one of its programs runs (a shell, for
//! instance), able to start the others. An image is read in pieces, as the
//! guest needs them: JavaScript fetches what `GuestImage.wanted()` lists
//! (HTTP range requests) and hands it over with `provide`. Until the
//! pieces a start needs are here, `fromImage` and `GuestImage.restore`
//! return `undefined`; while the guest waits for more, `step` returns `Blocked`.
//! `save_files` keeps the user's changes (in OPFS, say) for
//! `GuestImage.load_files` on the next visit.
//!
//! The program runs in slices (`step`), so a Web Worker can interleave it
//! with messages from the page. Output reaches JavaScript through the
//! callback; keyboard input goes in with `push_input`, and the guest's
//! terminal line discipline handles echo, line editing and Ctrl-C.
//!
//! The network goes through a Wisp proxy over a WebSocket that JavaScript
//! owns (`enable_network`): the guest asks for it (`net_wants_link`),
//! frames go out (`net_take_frames`) and come in (`net_receive`). Servers
//! in the guest are reached from outside with `inbound_connect` on one of
//! its `listening_ports`.

mod jit;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::rc::Rc;

use std::net::SocketAddr;

use js_sys::{Array, Function, Reflect, Uint8Array};
use opencpu_user::{
    Exit, Fs, Host, Image, NetStatus, Process, ROOT, SnapshotError, StepStatus, WOULD_BLOCK,
    WispNet,
};
use wasm_bindgen::prelude::*;

/// The browser side of the guest: output callback, keyboard input, terminal
/// size, clocks, randomness.
struct JsHost {
    on_output: Function,
    input: VecDeque<u8>,
    size: (u16, u16),
    /// The network, once enabled.
    net: Option<WispNet>,
    /// Pieces of the image the file system was mounted from.
    pieces: Option<Rc<RefCell<Pieces>>>,
}

/// Pieces of an image: those here, and those the guest waits for.
#[derive(Default)]
struct Pieces {
    here: HashMap<u64, Vec<u8>>,
    /// Asked for, not yet handed to JavaScript.
    wanted: BTreeMap<u64, u32>,
    /// Handed to JavaScript, on their way.
    asked: HashSet<u64>,
}

impl JsHost {
    fn new(on_output: Function, pieces: Option<Rc<RefCell<Pieces>>>) -> JsHost {
        JsHost {
            on_output,
            input: VecDeque::new(),
            size: (24, 80),
            net: None,
            pieces,
        }
    }
}

/// `-ENETUNREACH`: no network.
const ENETUNREACH: i64 = -101;
const EBADF: i64 = -9;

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

    fn tcp_connect(&mut self, addr: SocketAddr) -> Result<u64, i64> {
        self.net.as_mut().ok_or(ENETUNREACH)?.tcp_connect(addr)
    }

    fn udp_open(&mut self) -> Result<u64, i64> {
        self.net.as_mut().ok_or(ENETUNREACH)?.udp_open()
    }

    fn net_send(&mut self, handle: u64, data: &[u8], to: Option<SocketAddr>) -> i64 {
        self.net
            .as_mut()
            .map_or(EBADF, |n| n.net_send(handle, data, to))
    }

    fn net_recv(&mut self, handle: u64, buf: &mut [u8], peek: bool) -> (i64, Option<SocketAddr>) {
        self.net
            .as_mut()
            .map_or((EBADF, None), |n| n.net_recv(handle, buf, peek))
    }

    fn net_poll(&mut self, handle: u64) -> NetStatus {
        self.net
            .as_mut()
            .map_or(NetStatus::default(), |n| n.net_poll(handle))
    }

    fn net_shutdown(&mut self, handle: u64, how: i32) {
        if let Some(n) = &mut self.net {
            n.net_shutdown(handle, how);
        }
    }

    fn net_close(&mut self, handle: u64) {
        if let Some(n) = &mut self.net {
            n.net_close(handle);
        }
    }

    fn image_read(&mut self, offset: u64, len: u32) -> Option<Vec<u8>> {
        let mut pieces = self.pieces.as_ref()?.borrow_mut();
        if let Some(bytes) = pieces.here.get(&offset) {
            return Some(bytes.clone());
        }
        if !pieces.asked.contains(&offset) {
            pieces.wanted.insert(offset, len);
        }
        None
    }
}

/// An image made by `opencpu image`, read in pieces: the guest's file
/// system, shared by the processes started from it.
#[wasm_bindgen]
pub struct GuestImage {
    image: Image,
    /// The tree a start gets: the image's, or one saved over it.
    fs: Fs,
    pieces: Rc<RefCell<Pieces>>,
}

#[wasm_bindgen]
impl GuestImage {
    /// How many bytes from the start of the image hold its header and
    /// index, given at least its first 64 bytes: what to fetch for the
    /// constructor.
    #[wasm_bindgen(js_name = indexEnd)]
    pub fn index_end(header: &[u8]) -> Result<f64, JsError> {
        Ok(Image::index_end(header)? as f64)
    }

    /// Opens an image from its first bytes (`indexEnd` of them at least).
    #[wasm_bindgen(constructor)]
    pub fn new(start: &[u8]) -> Result<GuestImage, JsError> {
        let image = Image::open(start)?;
        let fs = image.mount();
        Ok(GuestImage {
            image,
            fs,
            pieces: Rc::default(),
        })
    }

    /// The image's id (SHA-256, hexadecimal): what snapshots and saved
    /// files made over it name.
    #[wasm_bindgen(getter)]
    pub fn id(&self) -> String {
        self.image.id_hex()
    }

    /// Pieces the guest waits for and nobody fetches yet, as
    /// `[offset, length, offset, length, ...]`: fetch each and `provide`
    /// it. Each is listed once.
    pub fn wanted(&self) -> Vec<f64> {
        let mut pieces = self.pieces.borrow_mut();
        let wanted = std::mem::take(&mut pieces.wanted);
        let mut out = Vec::with_capacity(wanted.len() * 2);
        for (offset, len) in wanted {
            pieces.asked.insert(offset);
            out.push(offset as f64);
            out.push(f64::from(len));
        }
        out
    }

    /// Hands over the piece at `offset` (the bytes `wanted` asked for).
    pub fn provide(&self, offset: f64, bytes: Vec<u8>) {
        let mut pieces = self.pieces.borrow_mut();
        pieces.asked.remove(&(offset as u64));
        pieces.here.insert(offset as u64, bytes);
    }

    /// Goes on from a snapshot made over this image (`opencpu snapshot
    /// --image`), as `GuestProcess.fromSnapshot` does; `undefined` until
    /// the pieces the restored system has mapped or open are here: fetch
    /// what `wanted()` lists, `provide` them, and call again.
    pub fn restore(
        &self,
        snapshot: &[u8],
        on_output: Function,
    ) -> Result<Option<GuestProcess>, JsError> {
        let host = JsHost::new(on_output, Some(Rc::clone(&self.pieces)));
        GuestProcess::restore(snapshot, Some(&self.image), host)
    }

    /// Starts from files saved over this image (`save_files`) instead of
    /// the image's own tree.
    pub fn load_files(&mut self, data: &[u8]) -> Result<(), JsError> {
        self.fs =
            Fs::load_files(data, Some(&self.image)).map_err(|e| JsError::new(&e.to_string()))?;
        Ok(())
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
        GuestProcess::start(
            Fs::new(),
            JsHost::new(on_output, None),
            "/",
            elf,
            argv,
            envp,
        )
    }

    /// Unpacks the tar archive `archive` as the guest's file system (over
    /// `/dev`, `/proc`, `/tmp`), then runs the executable at `path` in it,
    /// starting in directory `cwd`. Dynamically linked programs find their
    /// loader and libraries in the archive.
    #[wasm_bindgen(js_name = fromTar)]
    pub fn from_tar(
        archive: &[u8],
        path: String,
        cwd: String,
        argv: Vec<String>,
        envp: Vec<String>,
        on_output: Function,
    ) -> Result<GuestProcess, JsError> {
        let mut fs = Fs::new();
        fs.extract_tar(archive)?;
        let elf = fs
            .read_file(path.as_bytes())
            .map_err(|_| JsError::new(&format!("{path}: not found in the image")))?
            .to_vec();
        GuestProcess::start(fs, JsHost::new(on_output, None), &cwd, &elf, argv, envp)
    }

    /// Runs the executable at `path` of `image` (its tree, or the files
    /// loaded into it), starting in directory `cwd`. `undefined` until the
    /// pieces it needs to start are here: fetch what `image.wanted()`
    /// lists, `provide` them, and call again.
    #[wasm_bindgen(js_name = fromImage)]
    pub fn from_image(
        image: &mut GuestImage,
        path: String,
        cwd: String,
        argv: Vec<String>,
        envp: Vec<String>,
        on_output: Function,
    ) -> Result<Option<GuestProcess>, JsError> {
        let mut host = JsHost::new(on_output, Some(Rc::clone(&image.pieces)));
        if !image.fs.prepare_program(ROOT, path.as_bytes(), &mut host) {
            return Ok(None);
        }
        let elf = image
            .fs
            .read_file(path.as_bytes())
            .map_err(|_| JsError::new(&format!("{path}: not found in the image")))?
            .to_vec();
        GuestProcess::start(image.fs.clone(), host, &cwd, &elf, argv, envp).map(Some)
    }

    /// Goes on from a snapshot (`opencpu snapshot`, or `snapshot()` here)
    /// made without an image: the whole system as it was saved, in
    /// milliseconds. What its terminal showed then goes to `on_output`
    /// first, as standard output. A snapshot made over an image is
    /// restored by that image (`GuestImage.restore`).
    #[wasm_bindgen(js_name = fromSnapshot)]
    pub fn from_snapshot(data: &[u8], on_output: Function) -> Result<GuestProcess, JsError> {
        GuestProcess::restore(data, None, JsHost::new(on_output, None))?
            .ok_or_else(|| JsError::new("the snapshot needs an image"))
    }

    fn restore(
        data: &[u8],
        image: Option<&Image>,
        mut host: JsHost,
    ) -> Result<Option<GuestProcess>, JsError> {
        let (process, screen) = match Process::restore_with_image(data, image, &mut host) {
            Ok(restored) => restored,
            Err(SnapshotError::Pending) => return Ok(None),
            Err(e) => return Err(JsError::new(&e.to_string())),
        };
        if !screen.is_empty() {
            host.write(1, &screen);
        }
        Ok(Some(GuestProcess {
            process,
            host,
            exit: None,
        }))
    }

    /// A snapshot decompressed (`opencpu snapshot` compresses them), to
    /// decompress once when `GuestImage.restore` may be called again.
    #[wasm_bindgen(js_name = unpackSnapshot)]
    pub fn unpack_snapshot(data: &[u8]) -> Result<Vec<u8>, JsError> {
        opencpu_user::unpack_snapshot(data).map_err(|e| JsError::new(&e.to_string()))
    }

    /// The id of the image a snapshot was made over, if any.
    #[wasm_bindgen(js_name = snapshotImage)]
    pub fn snapshot_image(data: &[u8]) -> Result<Option<String>, JsError> {
        opencpu_user::snapshot_image(data).map_err(|e| JsError::new(&e.to_string()))
    }

    /// The file system alone, with what changed over its image: for
    /// `GuestImage.load_files` on the next visit.
    pub fn save_files(&self) -> Vec<u8> {
        self.process.fs().save_files()
    }

    /// Changes as many times as the file system changes: save it again
    /// when this moved.
    #[wasm_bindgen(getter)]
    pub fn files_generation(&self) -> f64 {
        self.process.fs().generation() as f64
    }

    /// Saves the whole system, to go on later with `fromSnapshot`. Fails
    /// while a socket is open.
    pub fn snapshot(&mut self) -> Result<Vec<u8>, JsError> {
        self.process
            .snapshot(&mut self.host, &[])
            .map_err(|e| JsError::new(&e.to_string()))
    }

    /// Whether a program waits for the keyboard (after `Blocked`).
    #[wasm_bindgen(getter)]
    pub fn waiting_for_input(&self) -> bool {
        self.process.waiting_for_input()
    }

    fn start(
        fs: Fs,
        mut host: JsHost,
        cwd: &str,
        elf: &[u8],
        argv: Vec<String>,
        envp: Vec<String>,
    ) -> Result<GuestProcess, JsError> {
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

    // ---- The network -------------------------------------------------

    /// Gives the guest a network through a Wisp proxy, whose WebSocket the
    /// caller opens when `net_wants_link` says so. Without it, the guest
    /// has only its own loopback.
    pub fn enable_network(&mut self) {
        self.host.net.get_or_insert_with(WispNet::new);
    }

    /// Whether the caller should open the WebSocket to the proxy now
    /// (`new WebSocket(url, ['wisp-v2'])`, binary type `arraybuffer`).
    pub fn net_wants_link(&self) -> bool {
        self.host.net.as_ref().is_some_and(WispNet::wants_link)
    }

    /// The WebSocket is open.
    pub fn net_link_opened(&mut self) {
        if let Some(n) = &mut self.host.net {
            n.link_opened();
        }
    }

    /// The WebSocket closed or failed: the guest's connections fail, and
    /// the next one asks for a new WebSocket.
    pub fn net_link_closed(&mut self) {
        if let Some(n) = &mut self.host.net {
            n.link_closed();
        }
    }

    /// A message from the proxy.
    pub fn net_receive(&mut self, frame: &[u8]) {
        if let Some(n) = &mut self.host.net {
            n.receive(frame);
        }
    }

    /// Messages to send to the proxy, in order (an array of
    /// `Uint8Array`).
    pub fn net_take_frames(&mut self) -> Array {
        let frames = Array::new();
        if let Some(n) = &mut self.host.net {
            for f in n.take_frames() {
                frames.push(&Uint8Array::from(&f[..]));
            }
        }
        frames
    }

    /// The TCP ports where a guest server accepts connections to
    /// 127.0.0.1, in order.
    pub fn listening_ports(&mut self) -> Vec<u16> {
        self.process.listening_ports()
    }

    /// Opens a connection from outside to the guest server on `port`: its
    /// id, or a negated `errno` (-111 if nothing listens there).
    pub fn inbound_connect(&mut self, port: u16) -> f64 {
        match self.process.inbound_connect(port) {
            Ok(id) => id as f64,
            Err(e) => e as f64,
        }
    }

    /// Sends bytes to the guest on an inbound connection: how many it took
    /// (fewer when its buffer fills), -11 (`EAGAIN`) while full, -32
    /// (`EPIPE`) once the guest closed it.
    pub fn inbound_write(&mut self, id: f64, data: &[u8]) -> f64 {
        self.process.inbound_write(id as u64, data) as f64
    }

    /// Reads what the guest sent on an inbound connection into `buf`: the
    /// bytes read, 0 once it closed its end, -11 (`EAGAIN`) if nothing is
    /// waiting.
    pub fn inbound_read(&mut self, id: f64, buf: &mut [u8]) -> f64 {
        self.process.inbound_read(id as u64, buf) as f64
    }

    /// Ends what the outside sends on an inbound connection.
    pub fn inbound_shutdown(&mut self, id: f64) {
        self.process.inbound_shutdown(id as u64);
    }

    /// Closes an inbound connection.
    pub fn inbound_close(&mut self, id: f64) {
        self.process.inbound_close(id as u64);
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
