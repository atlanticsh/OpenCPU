//! Alpine's ruby, a dynamically linked interpreter with its own threads
//! (one per Ruby `Thread`), fibers (`libucontext`), JSON, YAML
//! (`libyaml`) and digests (OpenSSL). Expected output recorded from
//! qemu-riscv64.
//!
//! Ruby is not part of the repository: run `tests/ruby/fetch.sh DIR` and set
//! `OPENCPU_RUBY=DIR/ruby.tar` to enable this test (with `--release`).
//! Without it, the test is skipped (or fails if `OPENCPU_REQUIRE_RUBY` is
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

const SCRIPT: &str = r#"require "json"
require "yaml"
require "digest"
require "set"

puts RUBY_VERSION, RUBY_PLATFORM
puts (1..30).reduce(:*)
puts JSON.generate({ "a" => "ç", "b" => [1, 2.5, nil] })
puts YAML.dump({ "name" => "opencpu", "tags" => ["riscv", "wasm"] })
puts Digest::SHA256.hexdigest("opencpu")
puts Set.new([3, 1, 3, 2]).sort.inspect
puts %w[pear apple fig].sort_by(&:length).join(",")
puts format("%.3f %05d %x", Math::PI, 42, 255)

Point = Struct.new(:x, :y) do
  include Comparable
  def <=>(o) = [x, y] <=> [o.x, o.y]
end
puts [Point.new(2, 1), Point.new(1, 5)].min.to_a.inspect

q = Queue.new
threads = 8.times.map { |i| Thread.new { q << i * i } }
threads.each(&:join)
puts 8.times.sum { q.pop }

fib = Enumerator.new { |y| a, b = 0, 1; loop { y << a; a, b = b, a + b } }
puts fib.take(15).inspect
f = Fiber.new { x = Fiber.yield(1); x * 10 }
puts f.resume + f.resume(4)
begin
  Integer("zz")
rescue ArgumentError => e
  puts e.message
end
puts File.write("/tmp/x.txt", "hello\n"), File.read("/tmp/x.txt")
"#;

/// The script's output under qemu-riscv64.
const EXPECTED: &str = r#"4.0.10
riscv64-linux-musl
265252859812191058636308480000000
{"a":"ç","b":[1,2.5,null]}
---
name: opencpu
tags:
- riscv
- wasm
1919e8169724f6053fbd8c9a621bbe918e96962b6e0cede73262cd31f9263caf
[1, 2, 3]
fig,pear,apple
3.142 00042 ff
[1, 5]
140
[0, 1, 1, 2, 3, 5, 8, 13, 21, 34, 55, 89, 144, 233, 377]
41
invalid value for Integer(): "zz"
6
hello
"#;

#[test]
fn ruby_matches_linux() {
    ruby_matches_linux_body();
}

#[cfg(feature = "wasmtime")]
#[test]
fn ruby_matches_linux_jit() {
    JIT.set(true);
    ruby_matches_linux_body();
}

fn ruby_matches_linux_body() {
    let Some(path) = std::env::var_os("OPENCPU_RUBY") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_RUBY").is_none(),
            "OPENCPU_RUBY is not set"
        );
        eprintln!("skipping: set OPENCPU_RUBY to ruby.tar (tests/ruby/fetch.sh)");
        return;
    };
    let mut fs = Fs::new();
    fs.extract_tar(&std::fs::read(path).expect("read ruby.tar"))
        .expect("unpack ruby.tar");
    fs.write_file(b"/opt/t.rb", SCRIPT.as_bytes(), 0o644)
        .unwrap();
    let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
    let ruby = fs.read_file(b"/usr/bin/ruby").unwrap().to_vec();
    let mut process = load_with_fs(
        fs,
        tmp,
        &ruby,
        &[b"/usr/bin/ruby", b"/opt/t.rb"],
        &[b"PATH=/usr/bin"],
        [3; 16],
    )
    .unwrap();
    let mut out = Output::default();
    let exit = process.run(&mut out).unwrap();
    let output = String::from_utf8_lossy(&out.stdout);
    assert_eq!(exit, Exit::Code(0), "{output}");
    assert_eq!(output, EXPECTED);
}
