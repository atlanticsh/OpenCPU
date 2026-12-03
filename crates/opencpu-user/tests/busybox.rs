//! BusyBox applets on the in-memory file system, with expected output
//! recorded from qemu-riscv64.
//!
//! BusyBox is GPL-licensed and not part of the repository: run
//! `tests/busybox/fetch.sh DIR` and set `OPENCPU_BUSYBOX=DIR/busybox` to
//! enable this test. Without it, the test is skipped (or fails if
//! `OPENCPU_REQUIRE_BUSYBOX` is set).

use opencpu_user::{Exit, Fs, Host, NodeKind, Process, ROOT};

#[derive(Default)]
struct Output {
    stdout: Vec<u8>,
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
    fn clock(&mut self, _clock_id: i32) -> Option<(i64, i64)> {
        Some((1_700_000_000, 0))
    }
    fn random(&mut self, buf: &mut [u8]) {
        buf.fill(1);
    }
}

/// `/bin/busybox` and a `/work` directory with a few files.
fn image(busybox: &[u8]) -> Fs {
    let mut fs = Fs::new();
    fs.write_file(b"/bin/busybox", busybox, 0o755).unwrap();
    fs.write_file(b"/work/fruits", b"banana\napple\ncherry\napple\n", 0o644)
        .unwrap();
    fs.write_file(b"/work/text", b"hello world\nfoo bar baz\n", 0o644)
        .unwrap();
    fs.write_file(b"/work/sub/x", b"x\n", 0o644).unwrap();
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    fs.create(work, b"link", NodeKind::Symlink(b"text".to_vec()), 0o777)
        .unwrap();
    fs
}

fn run(busybox: &[u8], args: &[&str]) -> (Exit, String) {
    let fs = image(busybox);
    let work = fs.lookup(ROOT, b"/work", true).unwrap();
    let argv: Vec<&[u8]> = std::iter::once(&b"busybox"[..])
        .chain(args.iter().map(|a| a.as_bytes()))
        .collect();
    let mut process = Process::load_with_fs(fs, work, busybox, &argv, &[], [3; 16]).unwrap();
    let mut out = Output::default();
    let exit = process.run(&mut out).unwrap();
    (exit, String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
fn busybox_applets_match_linux() {
    let Some(path) = std::env::var_os("OPENCPU_BUSYBOX") else {
        assert!(
            std::env::var_os("OPENCPU_REQUIRE_BUSYBOX").is_none(),
            "OPENCPU_BUSYBOX is not set"
        );
        eprintln!("skipping: set OPENCPU_BUSYBOX to a RISC-V busybox (tests/busybox/fetch.sh)");
        return;
    };
    let busybox = std::fs::read(path).expect("read busybox");

    let cases: &[(&[&str], &str)] = &[
        (
            &["cat", "-n", "text"],
            "     1\thello world\n     2\tfoo bar baz\n",
        ),
        (
            &["wc", "fruits", "text"],
            "        4         4        26 fruits\n        2         5        24 text\n        6         9        50 total\n",
        ),
        (
            &["uniq", "-c", "fruits"],
            "      1 banana\n      1 apple\n      1 cherry\n      1 apple\n",
        ),
        (
            &["md5sum", "fruits"],
            "763c338aa6f038f8ef266c493c28b213  fruits\n",
        ),
        (
            &["sha256sum", "text"],
            "6ece7641241abdb8f6b02345540cd5e62c15bfdcb113d42930983525bfb35646  text\n",
        ),
        (&["grep", "-n", "apple", "fruits"], "2:apple\n4:apple\n"),
        (
            &["sed", "s/apple/APPLE/", "fruits"],
            "banana\nAPPLE\ncherry\nAPPLE\n",
        ),
        (&["ls", "-R"], ".:\nfruits\nlink\nsub\ntext\n\n./sub:\nx\n"),
        (
            &["stat", "-c", "%n:%s:%a:%F", "fruits", "sub", "link"],
            "fruits:26:644:regular file\nsub:60:755:directory\nlink:4:777:symbolic link\n",
        ),
        (&["head", "-c", "5", "text"], "hello"),
        (&["od", "-An", "-tx1", "sub/x"], " 78 0a\n"),
        // Floating point.
        (&["sort", "fruits"], "apple\napple\nbanana\ncherry\n"),
        (&["seq", "1", "0.5", "3"], "1.0\n1.5\n2.0\n2.5\n3.0\n"),
        (
            &["awk", "{print NR, length($0) * 1.5}", "text"],
            "1 16.5\n2 16.5\n",
        ),
        (&["printf", "%.4e\\n", "12345.678"], "1.2346e+04\n"),
        (&["test", "-f", "fruits"], ""),
    ];
    for (args, expected) in cases {
        let (exit, output) = run(&busybox, args);
        assert_eq!(exit, Exit::Code(0), "{args:?}: {output}");
        assert_eq!(output, *expected, "{args:?}");
    }

    let (exit, output) = run(&busybox, &["cat", "missing"]);
    assert_eq!(exit, Exit::Code(1));
    assert_eq!(
        output,
        "cat: can't open 'missing': No such file or directory\n"
    );
}
