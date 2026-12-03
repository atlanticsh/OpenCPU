//! Differential test against LLVM's RISC-V disassembler.
//!
//! Feeds pseudo-random 32-bit words to both this decoder and
//! `llvm-mc --disassemble -M no-aliases`, and checks that they agree on which
//! words are valid RV64I + Zifencei instructions and on their text.
//!
//! The test needs `llvm-mc` (or the binary named by `LLVM_MC`). When it is
//! missing the test is skipped, unless `OPENCPU_REQUIRE_LLVM_MC` is set, in
//! which case it fails. `OPENCPU_DIFF_WORDS` sets how many words to try.

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

use opencpu_decode_riscv::{DecodeError, Inst, OpImmOp, decode_word};

/// Major opcodes this decoder supports; most generated words use one of them
/// so that the interesting encodings are well covered.
const SUPPORTED_OPCODES: [u32; 13] = [
    0b000_0011, 0b000_1111, 0b001_0011, 0b001_0111, 0b001_1011, 0b010_0011, 0b011_0011, 0b011_0111,
    0b011_1011, 0b110_0011, 0b110_0111, 0b110_1111, 0b111_0011,
];

/// Every mnemonic this decoder produces. LLVM always decodes some extensions
/// (Zicsr, privileged instructions) whatever `-mattr` says; their words count
/// as illegal here.
const OUR_MNEMONICS: &[&str] = &[
    "lui",
    "auipc",
    "jal",
    "jalr",
    "beq",
    "bne",
    "blt",
    "bge",
    "bltu",
    "bgeu",
    "lb",
    "lh",
    "lw",
    "ld",
    "lbu",
    "lhu",
    "lwu",
    "sb",
    "sh",
    "sw",
    "sd",
    "addi",
    "slti",
    "sltiu",
    "xori",
    "ori",
    "andi",
    "slli",
    "srli",
    "srai",
    "add",
    "sub",
    "sll",
    "slt",
    "sltu",
    "xor",
    "srl",
    "sra",
    "or",
    "and",
    "addiw",
    "slliw",
    "srliw",
    "sraiw",
    "addw",
    "subw",
    "sllw",
    "srlw",
    "sraw",
    "fence",
    "fence.tso",
    "fence.i",
    "ecall",
    "ebreak",
];

/// xorshift64*: deterministic, so failures reproduce.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn word(&mut self) -> u32 {
        let r = self.next();
        let random = (r >> 32) as u32;
        match r % 10 {
            // Any 32-bit encoding (low bits 11, bits 4:2 not 111).
            0 | 1 => {
                let w = random | 0b11;
                if w & 0b1_1100 == 0b1_1100 {
                    w & !0b1_0000
                } else {
                    w
                }
            }
            // A supported major opcode with random fields.
            2..=7 => {
                (random & !0x7f) | SUPPORTED_OPCODES[(r as usize >> 8) % SUPPORTED_OPCODES.len()]
            }
            // A supported opcode with sparse upper bits, to hit fixed fields
            // (funct7 = 0, shift kinds, ecall/ebreak, fence.tso…).
            _ => {
                let sparse = random & (self.next() as u32) & (self.next() as u32);
                (sparse & !0x7f) | SUPPORTED_OPCODES[(r as usize >> 8) % SUPPORTED_OPCODES.len()]
            }
        }
    }
}

/// Encodings where the RISC-V specification and LLVM knowingly differ, and
/// this decoder follows the specification:
///
/// - The reserved fields of FENCE (`fm`, `rd`, `rs1`) and FENCE.I (`imm`,
///   `rd`, `rs1`) must be ignored by base implementations; LLVM rejects them.
/// - `ori` with `rd = x0` is a HINT that executes as a no-op (Zicbop uses part
///   of it for `prefetch.*`); LLVM rejects the whole space when Zicbop is off.
fn is_known_divergence(word: u32, inst: &Inst) -> bool {
    let fm = word >> 28;
    let rd_rs1_nonzero = word & 0x000f_8f80 != 0;
    match inst {
        Inst::Fence { .. } => rd_rs1_nonzero || fm != 0,
        Inst::FenceTso => rd_rs1_nonzero,
        Inst::FenceI => word & 0xffff_8f80 != 0,
        Inst::OpImm {
            op: OpImmOp::Ori,
            rd,
            ..
        } => rd.is_zero(),
        _ => false,
    }
}

#[test]
fn agrees_with_llvm_mc() {
    let llvm_mc = env::var("LLVM_MC").unwrap_or_else(|_| "llvm-mc".to_owned());
    if Command::new(&llvm_mc).arg("--version").output().is_err() {
        assert!(
            env::var_os("OPENCPU_REQUIRE_LLVM_MC").is_none(),
            "{llvm_mc} not found and OPENCPU_REQUIRE_LLVM_MC is set"
        );
        eprintln!("skipping: {llvm_mc} not found");
        return;
    }

    let count: usize = env::var("OPENCPU_DIFF_WORDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200_000);
    let mut rng = Rng(0x5eed_0c90_1234_5678);
    // Exact encodings that random generation rarely hits, then random words.
    let fixed = [
        0x8330_000f, /* fence.tso */
        0x0000_0073, /* ecall */
        0x0010_0073, /* ebreak */
    ];
    let words: Vec<u32> = fixed
        .into_iter()
        .chain((0..count).map(|_| rng.word()))
        .collect();
    let count = words.len();

    let mut input = String::with_capacity(count * 20);
    for w in &words {
        let [a, b, c, d] = w.to_le_bytes();
        writeln!(input, "{a:#04x} {b:#04x} {c:#04x} {d:#04x}").unwrap();
    }

    let mut child = Command::new(&llvm_mc)
        .args([
            "--disassemble",
            "-triple=riscv64",
            "-mattr=+zifencei,-zicsr",
            "-M",
            "no-aliases",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start llvm-mc");
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().expect("llvm-mc failed");
    writer.join().unwrap().expect("failed to write to llvm-mc");

    // Each invalid word produces one warning, located at "<stdin>:LINE:1:".
    let stderr = String::from_utf8(output.stderr).unwrap();
    let invalid: BTreeSet<usize> = stderr
        .lines()
        .filter(|l| l.ends_with("invalid instruction encoding"))
        .map(|l| {
            let parts: Vec<&str> = l.splitn(4, ':').collect();
            assert!(
                parts[0] == "<stdin>" && parts[2] == "1",
                "unexpected llvm-mc warning: {l}"
            );
            parts[1].parse::<usize>().unwrap() - 1
        })
        .collect();

    let stdout = String::from_utf8(output.stdout).unwrap();
    let mut texts = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('.'))
        .map(|l| l.replacen('\t', " ", 1).replace('\t', ""));

    let mut failures = Vec::new();
    let mut valid = 0;
    let mut other_extensions = 0;
    let mut seen = BTreeSet::new();
    let mut divergences = 0;
    for (i, &word) in words.iter().enumerate() {
        let llvm = if invalid.contains(&i) {
            None
        } else {
            Some(texts.next().expect("llvm-mc printed fewer lines"))
        };
        let llvm = llvm.filter(|text| {
            let mnemonic = text.split(' ').next().unwrap();
            let ours = OUR_MNEMONICS.contains(&mnemonic);
            other_extensions += usize::from(!ours);
            ours
        });
        let ours = decode_word(word);
        match (&ours, &llvm) {
            (Ok(inst), Some(text)) => {
                valid += 1;
                seen.insert(inst.mnemonic());
                if inst.to_string() != *text {
                    failures.push(format!("{word:#010x}: ours `{inst}`, llvm `{text}`"));
                }
            }
            (Ok(inst), None) if is_known_divergence(word, inst) => divergences += 1,
            (Err(DecodeError::Illegal { .. }), None) => {}
            _ => failures.push(format!("{word:#010x}: ours {ours:?}, llvm {llvm:?}")),
        }
    }
    assert!(
        texts.next().is_none(),
        "llvm-mc printed more lines than expected"
    );

    eprintln!(
        "{count} words: {valid} valid, {} illegal ({other_extensions} in other extensions), \
         {divergences} known divergences (spec: valid, llvm: reject)",
        count - valid - divergences
    );
    assert!(
        valid > count / 4,
        "too few valid instructions generated: {valid}"
    );
    let missing: Vec<_> = OUR_MNEMONICS
        .iter()
        .filter(|m| !seen.contains(*m))
        .collect();
    assert!(
        missing.is_empty(),
        "never compared against llvm-mc: {missing:?}"
    );
    assert!(
        failures.is_empty(),
        "{} disagreements with llvm-mc, first ones:\n{}",
        failures.len(),
        failures
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
