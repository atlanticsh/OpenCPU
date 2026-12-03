//! Differential test against LLVM's RISC-V disassembler.
//!
//! - 32-bit instructions: pseudo-random words go through both this decoder
//!   and `llvm-mc --disassemble -M no-aliases`, which must agree on which
//!   words are valid RV64IMAFD + Zicsr + Zifencei instructions and on their text.
//! - Compressed instructions: every 16-bit parcel is checked, through LLVM's
//!   own expansion of it.
//!
//! The test needs `llvm-mc` (or the binary named by `LLVM_MC`). When it is
//! missing the test is skipped, unless `OPENCPU_REQUIRE_LLVM_MC` is set, in
//! which case it fails. `OPENCPU_DIFF_WORDS` sets how many words to try.

use std::collections::BTreeSet;
use std::env;
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};

use opencpu_decode_riscv::{DecodeError, Inst, OpImmOp, OpOp, Reg, decode_compressed, decode_word};

/// Major opcodes this decoder supports; most generated words use one of them
/// so that the interesting encodings are well covered.
const SUPPORTED_OPCODES: [u32; 23] = [
    0b010_1111, 0b000_0111, 0b010_0111, 0b100_0011, 0b100_0111, 0b100_1011, 0b100_1111, 0b101_0011,
    0b101_0011, 0b101_0011, 0b000_0011, 0b000_1111, 0b001_0011, 0b001_0111, 0b001_1011, 0b010_0011,
    0b011_0011, 0b011_0111, 0b011_1011, 0b110_0011, 0b110_0111, 0b110_1111, 0b111_0011,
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
    "mul",
    "mulh",
    "mulhsu",
    "mulhu",
    "div",
    "divu",
    "rem",
    "remu",
    "mulw",
    "divw",
    "divuw",
    "remw",
    "remuw",
    "lr.w",
    "lr.d",
    "sc.w",
    "sc.d",
    "amoswap.w",
    "amoswap.d",
    "amoadd.w",
    "amoadd.d",
    "amoxor.w",
    "amoxor.d",
    "amoand.w",
    "amoand.d",
    "amoor.w",
    "amoor.d",
    "amomin.w",
    "amomin.d",
    "amomax.w",
    "amomax.d",
    "amominu.w",
    "amominu.d",
    "amomaxu.w",
    "amomaxu.d",
    "flw",
    "fld",
    "fsw",
    "fsd",
    "fmadd.s",
    "fmadd.d",
    "fmsub.s",
    "fmsub.d",
    "fnmsub.s",
    "fnmsub.d",
    "fnmadd.s",
    "fnmadd.d",
    "fadd.s",
    "fadd.d",
    "fsub.s",
    "fsub.d",
    "fmul.s",
    "fmul.d",
    "fdiv.s",
    "fdiv.d",
    "fsqrt.s",
    "fsqrt.d",
    "fsgnj.s",
    "fsgnj.d",
    "fsgnjn.s",
    "fsgnjn.d",
    "fsgnjx.s",
    "fsgnjx.d",
    "fmin.s",
    "fmin.d",
    "fmax.s",
    "fmax.d",
    "feq.s",
    "feq.d",
    "flt.s",
    "flt.d",
    "fle.s",
    "fle.d",
    "fclass.s",
    "fclass.d",
    "fcvt.w.s",
    "fcvt.w.d",
    "fcvt.wu.s",
    "fcvt.wu.d",
    "fcvt.l.s",
    "fcvt.l.d",
    "fcvt.lu.s",
    "fcvt.lu.d",
    "fcvt.s.w",
    "fcvt.d.w",
    "fcvt.s.wu",
    "fcvt.d.wu",
    "fcvt.s.l",
    "fcvt.d.l",
    "fcvt.s.lu",
    "fcvt.d.lu",
    "fcvt.s.d",
    "fcvt.d.s",
    "fmv.x.w",
    "fmv.x.d",
    "fmv.w.x",
    "fmv.d.x",
    "csrrw",
    "csrrs",
    "csrrc",
    "csrrwi",
    "csrrsi",
    "csrrci",
];

/// LLVM prints names for many CSRs (`mstatus`, `satp`…) that this decoder
/// shows as numbers; those differ only in the name.
fn csr_named_by_llvm_only(inst: &Inst, text: &str) -> bool {
    let Inst::Csr { csr, .. } = inst else {
        return false;
    };
    opencpu_decode_riscv::csr::name(*csr).is_none()
        && text
            .split(", ")
            .nth(1)
            .is_some_and(|f| f.parse::<u16>().is_err())
}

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
/// - `csrrw zero, cycle, zero` is LLVM's `unimp`.
fn is_known_divergence(word: u32, inst: &Inst) -> bool {
    let fm = word >> 28;
    let rd_rs1_nonzero = word & 0x000f_8f80 != 0;
    match inst {
        Inst::Fence { .. } => rd_rs1_nonzero || fm != 0,
        Inst::FenceTso => rd_rs1_nonzero,
        Inst::FenceI => word & 0xffff_8f80 != 0,
        // `csrrw zero, cycle, zero` is `unimp` to LLVM. It is a valid CSR
        // encoding: writing a read-only CSR (bits 11:10 = 11) traps when
        // executed, which the lifter handles.
        Inst::Csr { csr, .. } => csr >> 10 == 0b11,
        Inst::OpImm {
            op: OpImmOp::Ori,
            rd,
            ..
        } => rd.is_zero(),
        _ => false,
    }
}

/// The `llvm-mc` binary, or `None` to skip the test when it is missing.
fn llvm_mc() -> Option<String> {
    let llvm_mc = env::var("LLVM_MC").unwrap_or_else(|_| "llvm-mc".to_owned());
    if Command::new(&llvm_mc).arg("--version").output().is_ok() {
        return Some(llvm_mc);
    }
    assert!(
        env::var_os("OPENCPU_REQUIRE_LLVM_MC").is_none(),
        "{llvm_mc} not found and OPENCPU_REQUIRE_LLVM_MC is set"
    );
    eprintln!("skipping: {llvm_mc} not found");
    None
}

/// Runs `llvm-mc` with `args` on `input` and returns stdout and stderr.
fn run_llvm_mc(llvm_mc: &str, args: &[&str], input: String) -> (String, String) {
    let mut child = Command::new(llvm_mc)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start llvm-mc");
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output().expect("llvm-mc failed");
    writer.join().unwrap().expect("failed to write to llvm-mc");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

/// Disassembles one instruction per line of hex bytes. Returns, for each
/// line, the instruction text with single spaces, or `None` if LLVM rejected
/// the encoding.
fn disassemble(llvm_mc: &str, args: &[&str], encodings: &[Vec<u8>]) -> Vec<Option<String>> {
    let mut input = String::with_capacity(encodings.len() * 20);
    for bytes in encodings {
        let line: Vec<String> = bytes.iter().map(|b| format!("{b:#04x}")).collect();
        writeln!(input, "{}", line.join(" ")).unwrap();
    }
    let mut full_args = vec!["--disassemble"];
    full_args.extend_from_slice(args);
    let (stdout, stderr) = run_llvm_mc(llvm_mc, &full_args, input);

    // Each invalid encoding produces one warning, at "<stdin>:LINE:1:".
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
    let mut texts = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('.'))
        .map(|l| l.replacen('\t', " ", 1).replace('\t', ""));
    let result = (0..encodings.len())
        .map(|i| {
            (!invalid.contains(&i)).then(|| texts.next().expect("llvm-mc printed fewer lines"))
        })
        .collect();
    assert!(
        texts.next().is_none(),
        "llvm-mc printed more lines than expected"
    );
    result
}

/// Assembles one instruction per line for RV64I and returns each 32-bit encoding.
fn assemble(llvm_mc: &str, lines: &[String]) -> Vec<u32> {
    let (stdout, stderr) = run_llvm_mc(
        llvm_mc,
        &["-triple=riscv64", "-mattr=+d", "-show-encoding"],
        lines.join("\n") + "\n",
    );
    assert!(
        !stderr.contains("error"),
        "llvm-mc could not assemble:\n{stderr}"
    );
    let encodings: Vec<u32> = stdout
        .lines()
        .filter_map(|l| {
            l.split_once("encoding: [")?
                .1
                .strip_suffix(']')
                .map(str::to_owned)
        })
        .map(|bytes| {
            let b: Vec<u8> = bytes
                .split(',')
                .map(|x| u8::from_str_radix(x.trim_start_matches("0x"), 16).unwrap())
                .collect();
            u32::from_le_bytes(b.try_into().expect("not a 32-bit encoding"))
        })
        .collect();
    assert_eq!(encodings.len(), lines.len());
    encodings
}

#[test]
fn agrees_with_llvm_mc() {
    let Some(llvm_mc) = llvm_mc() else { return };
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
        0xe205_1553, /* fclass.d */
        0xe005_1553, /* fclass.s */
    ];
    let words: Vec<u32> = fixed
        .into_iter()
        .chain((0..count).map(|_| rng.word()))
        .collect();
    let count = words.len();
    let encodings: Vec<Vec<u8>> = words.iter().map(|w| w.to_le_bytes().to_vec()).collect();
    let llvm_texts = disassemble(
        &llvm_mc,
        &[
            "-triple=riscv64",
            "-mattr=+zifencei,+zicsr,+m,+a,+f,+d",
            "-M",
            "no-aliases",
        ],
        &encodings,
    );

    let mut failures = Vec::new();
    let mut valid = 0;
    let mut other_extensions = 0;
    let mut seen = BTreeSet::new();
    let mut divergences = 0;
    for (&word, llvm) in words.iter().zip(llvm_texts) {
        let llvm = llvm.filter(|text| {
            let mnemonic = text.split(' ').next().unwrap();
            let base = [".aqrl", ".aq", ".rl"]
                .iter()
                .find_map(|s| mnemonic.strip_suffix(s))
                .unwrap_or(mnemonic);
            let ours = OUR_MNEMONICS.contains(&base);
            other_extensions += usize::from(!ours);
            ours
        });
        let ours = decode_word(word);
        match (&ours, &llvm) {
            (Ok(inst), Some(text)) => {
                valid += 1;
                seen.insert(inst.mnemonic());
                if inst.to_string() != *text && !csr_named_by_llvm_only(inst, text) {
                    failures.push(format!("{word:#010x}: ours `{inst}`, llvm `{text}`"));
                }
            }
            (Ok(inst), None) if is_known_divergence(word, inst) => divergences += 1,
            (Err(DecodeError::Illegal { .. }), None) => {}
            _ => failures.push(format!("{word:#010x}: ours {ours:?}, llvm {llvm:?}")),
        }
    }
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

/// `c.mv rd, rs2` expands to `add rd, x0, rs2`, while LLVM prints it as the
/// `mv` alias, which assembles to `addi rd, rs2, 0`: same effect, different
/// encoding. Compare both in the `addi` form.
fn canonical(inst: Inst) -> Inst {
    match inst {
        Inst::Op {
            op: OpOp::Add,
            rd,
            rs1: Reg::ZERO,
            rs2,
        } => Inst::OpImm {
            op: OpImmOp::Addi,
            rd,
            rs1: rs2,
            imm: 0,
        },
        other => other,
    }
}

/// LLVM prints the compressed HINT encodings (rd = x0, zero immediates…) in
/// their `c.` form, since they have no expansion in its tables. Rewrites them
/// as the base instruction they expand to, so they can be reassembled.
fn expand_hint_text(text: &str) -> String {
    let (mnemonic, args) = text.split_once(' ').unwrap_or((text, ""));
    let first = args.split(", ").next().unwrap_or("");
    let rest = args.split_once(", ").map_or("", |(_, r)| r);
    match mnemonic {
        "c.nop" => format!("addi zero, zero, {args}"),
        "c.ntl.p1" => "add zero, zero, sp".to_owned(),
        "c.ntl.pall" => "add zero, zero, gp".to_owned(),
        "c.ntl.s1" => "add zero, zero, tp".to_owned(),
        "c.ntl.all" => "add zero, zero, t0".to_owned(),
        "c.mv" => format!("add {first}, zero, {rest}"),
        "c.li" => format!("addi {first}, zero, {rest}"),
        "c.lui" => format!("lui {args}"),
        "c.addi" | "c.add" | "c.slli" | "c.srli" | "c.srai" => {
            format!("{} {first}, {first}, {rest}", &mnemonic[2..])
        }
        _ => text.to_owned(),
    }
}

/// Every 16-bit parcel, checked against LLVM: LLVM disassembles it (expanding
/// it and printing aliases), its text is reassembled as a 32-bit RV64I
/// instruction, and that must equal what this decoder expands the parcel to.
#[test]
fn compressed_agrees_with_llvm_mc() {
    let Some(llvm_mc) = llvm_mc() else { return };
    let halves: Vec<u16> = (0..=u16::MAX).filter(|h| h & 0b11 != 0b11).collect();
    let encodings: Vec<Vec<u8>> = halves.iter().map(|h| h.to_le_bytes().to_vec()).collect();
    // `unimp` (the all-zero parcel) is LLVM's name for the instruction that is
    // defined to be illegal.
    let llvm_texts: Vec<Option<String>> =
        disassemble(&llvm_mc, &["-triple=riscv64", "-mattr=+c,+d"], &encodings)
            .into_iter()
            .map(|t| t.filter(|t| t != "unimp"))
            .collect();

    let valid_texts: Vec<String> = llvm_texts
        .iter()
        .flatten()
        .map(|t| expand_hint_text(t))
        .collect();
    let mut reassembled = assemble(&llvm_mc, &valid_texts).into_iter();

    let mut failures = Vec::new();
    let mut valid = 0;
    for (&half, llvm) in halves.iter().zip(&llvm_texts) {
        let ours = decode_compressed(half);
        let theirs = llvm.as_ref().map(|text| {
            let word = reassembled.next().unwrap();
            (
                text,
                decode_word(word).unwrap_or_else(|e| panic!("`{text}`: {e}")),
            )
        });
        match (ours, theirs) {
            (Ok(inst), Some((_, expected))) if canonical(inst) == canonical(expected) => valid += 1,
            (Err(DecodeError::Illegal { .. }), None) => {}
            (ours, theirs) => failures.push(format!(
                "{half:#06x}: ours {}, llvm {}",
                ours.map_or_else(|e| e.to_string(), |i| format!("`{i}`")),
                theirs.map_or("invalid".to_owned(), |(t, _)| format!("`{t}`"))
            )),
        }
    }
    eprintln!("{} compressed parcels: {valid} valid", halves.len());
    assert!(
        failures.is_empty(),
        "{} disagreements with llvm-mc, first ones:\n{}",
        failures.len(),
        failures
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
