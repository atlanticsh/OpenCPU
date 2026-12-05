//! Alpine's python3, a dynamically linked program: the musl dynamic loader,
//! shared libraries (libpython, sqlite, zlib, libffi…), file-backed `mmap`,
//! `/proc/self`, threads, and a TCP server and client over loopback. Expected output recorded from qemu-riscv64.
//!
//! Python is not part of the repository: run `tests/python/fetch.sh DIR` and
//! set `OPENCPU_PYTHON=DIR/python.tar` to enable this test (run it with
//! `--release`: starting Python is about 100 million guest instructions).
//! Without it, the test is skipped (or fails if `OPENCPU_REQUIRE_PYTHON` is
//! set).

use opencpu_user::{Exit, Fs, Host, Process, ROOT};

thread_local! {
    /// Whether processes made by this test thread run hot code compiled.
    static JIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `Process::load_with_fs`, with the JIT if the test asked for it
/// (compiling blocks after 50 runs).
fn load_with_fs(
    fs: Fs,
    cwd: opencpu_user::Ino,
    elf: &[u8],
    argv: &[&[u8]],
    envp: &[&[u8]],
    random: [u8; 16],
) -> Result<Process, opencpu_user::LoadError> {
    #[allow(unused_mut)]
    let mut process = Process::load_with_fs(fs, cwd, elf, argv, envp, random)?;
    #[cfg(feature = "wasmtime")]
    if JIT.get() {
        process.set_jit(Box::new(opencpu_user::WasmtimeJit::new().unwrap()));
        process.set_jit_threshold(50);
    }
    Ok(process)
}

#[derive(Default)]
struct Output {
    stdout: Vec<u8>,
    ticks: i64,
}

impl Host for Output {
    fn write(&mut self, fd: i32, data: &[u8]) -> i64 {
        if fd == 1 || fd == 2 {
            self.stdout.extend_from_slice(data);
        }
        data.len() as i64
    }
    fn read(&mut self, _fd: i32, _buf: &mut [u8]) -> i64 {
        0
    }
    fn is_tty(&mut self, _fd: i32) -> bool {
        false
    }
    fn clock(&mut self, clock_id: i32) -> Option<(i64, i64)> {
        if clock_id == 1 {
            self.ticks += 1;
            return Some((self.ticks / 1000, self.ticks % 1000 * 1_000_000));
        }
        Some((1_700_000_000, 0))
    }
    fn random(&mut self, buf: &mut [u8]) {
        buf.fill(1);
    }
}

const SCRIPT: &str = r#"
import sys, os, math, json, hashlib, sqlite3, zlib, ctypes
print(sys.version_info[:3], sys.platform, math.factorial(25), math.sqrt(2))
print(json.dumps({"b": [1, 2.5, None], "a": "ç"}, sort_keys=True, ensure_ascii=False))
print(hashlib.sha256(b"opencpu").hexdigest())
db = sqlite3.connect(":memory:")
db.execute("create table t(x)")
db.executemany("insert into t values (?)", [(i,) for i in range(10)])
print(db.execute("select sum(x * x) from t").fetchone()[0], len(zlib.compress(b"ab" * 500)))
print(ctypes.CDLL(None).strlen(b"ctypes"))
with open("f.txt", "w") as f:
    f.write("x\ny\n")
print(open("f.txt").read().split(), os.listdir("."), os.readlink("/proc/self/exe"))
os.remove("f.txt")
import threading, queue
q = queue.Queue()
got = []
lock = threading.Lock()
def consumer():
    while (item := q.get()) is not None:
        with lock:
            got.append(item)
ts = [threading.Thread(target=consumer) for _ in range(3)]
for t in ts: t.start()
for i in range(30): q.put(i)
for t in ts: q.put(None)
for t in ts: t.join()
print(sum(got), len(got), threading.active_count())
import socket
srv = socket.create_server(("127.0.0.1", 0))
def serve():
    conn, peer = srv.accept()
    with conn:
        while data := conn.recv(1024):
            conn.sendall(data.upper())
threading.Thread(target=serve).start()
with socket.create_connection(srv.getsockname()) as c:
    c.sendall(b"tcp echo")
    print(c.recv(64).decode(), c.getpeername() == srv.getsockname())
srv.close()
"#;

#[test]
fn python_matches_linux() {
    python_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn python_matches_linux_jit() {
    JIT.set(true);
    python_matches_linux_body();
}

fn python_matches_linux_body() {
    let Some(path) = std::env::var_os("OPENCPU_PYTHON") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_PYTHON").is_none(),
            "OPENCPU_PYTHON is not set"
        );
        eprintln!("skipping: set OPENCPU_PYTHON to python.tar (tests/python/fetch.sh)");
        return;
    };
    let mut fs = Fs::new();
    fs.extract_tar(&std::fs::read(path).expect("read python.tar"))
        .expect("unpack python.tar");
    fs.write_file(b"/opt/t.py", SCRIPT.as_bytes(), 0o644)
        .unwrap();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let python = fs.read_file(b"/usr/bin/python3.14").unwrap().to_vec();
    let mut process = load_with_fs(
        fs,
        tmp,
        &python,
        &[b"/usr/bin/python3.14", b"/opt/t.py"],
        &[b"PATH=/usr/bin"],
        [3; 16],
    )
    .unwrap();
    let mut out = Output::default();
    let exit = process.run(&mut out).unwrap();
    let output = String::from_utf8_lossy(&out.stdout);
    assert_eq!(exit, Exit::Code(0), "{output}");
    // Recorded from qemu-riscv64 (whose /proc/self/exe shows the host path).
    assert_eq!(
        output,
        "(3, 14, 10) linux 15511210043330985984000000 1.4142135623730951\n\
         {\"a\": \"ç\", \"b\": [1, 2.5, null]}\n\
         1919e8169724f6053fbd8c9a621bbe918e96962b6e0cede73262cd31f9263caf\n\
         285 18\n\
         6\n\
         ['x', 'y'] ['f.txt'] /usr/bin/python3.14\n\
         435 30 1\n\
         TCP ECHO True\n"
    );
}
