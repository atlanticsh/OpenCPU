//! Alpine's Go toolchain: statically linked Go programs (`go`, `gofmt`),
//! whose runtime starts several threads, reserves gigabytes of address
//! space, handles signals on alternate stacks and preempts goroutines with
//! `SIGURG`. `go doc` reads and parses the standard library's sources.
//! Expected output recorded from qemu-riscv64.
//!
//! Go is not part of the repository: run `tests/go/fetch.sh DIR` and set
//! `OPENCPU_GO=DIR/go.tar` to enable this test (with `--release`).
//! Without it, the test is skipped (or fails if `OPENCPU_REQUIRE_GO` is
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

/// A badly formatted file for `gofmt`.
const UGLY: &str = r#"package main
import "fmt"
func main(){
x:=map[string]int{"a":1}
fmt.Println( x["a"] )
}
"#;

/// The commands' output under qemu-riscv64.
const EXPECTED: &str = r#"go version go1.27.4 linux/riscv64
linux
riscv64
0
package strings // import "strings"

func Fields(s string) []string
    Fields splits the string s around each instance of one or more consecutive
    white space characters, as defined by unicode.IsSpace, returning a slice
    of substrings of s or an empty slice if s contains only white space.
    Every element of the returned slice is non-empty. Unlike Split, leading and
    trailing runs of white space characters are discarded.

package main

import "fmt"

func main() {
	x := map[string]int{"a": 1}
	fmt.Println(x["a"])
}
"#;

#[test]
fn go_matches_linux() {
    go_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn go_matches_linux_jit() {
    JIT.set(true);
    go_matches_linux_body();
}

fn go_matches_linux_body() {
    let Some(path) = std::env::var_os("OPENCPU_GO") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_GO").is_none(),
            "OPENCPU_GO is not set"
        );
        eprintln!("skipping: set OPENCPU_GO to go.tar (tests/go/fetch.sh)");
        return;
    };
    let mut fs = Fs::new();
    fs.extract_tar(&std::fs::read(path).expect("read go.tar"))
        .expect("unpack go.tar");
    fs.write_file(b"/tmp/ugly.go", UGLY.as_bytes(), 0o644)
        .unwrap();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let mut output = String::new();
    let commands: [&[&[u8]]; 4] = [
        &[b"/usr/lib/go/bin/go", b"version"],
        &[
            b"/usr/lib/go/bin/go",
            b"env",
            b"GOOS",
            b"GOARCH",
            b"CGO_ENABLED",
        ],
        &[b"/usr/lib/go/bin/go", b"doc", b"strings.Fields"],
        &[b"/usr/lib/go/bin/gofmt", b"/tmp/ugly.go"],
    ];
    for argv in commands {
        let elf = fs.read_file(argv[0]).unwrap().to_vec();
        let mut process = load_with_fs(
            fs.clone(),
            tmp,
            &elf,
            argv,
            &[b"HOME=/tmp", b"GOCACHE=/tmp/gc", b"CGO_ENABLED=0"],
            [3; 16],
        )
        .unwrap();
        let mut out = Output::default();
        let exit = process.run(&mut out).unwrap();
        output.push_str(&String::from_utf8_lossy(&out.stdout));
        assert_eq!(exit, Exit::Code(0), "{argv:?}: {output}");
    }
    assert_eq!(output, EXPECTED);
}
