use crate::*;

/// Encodings and text produced by `llvm-mc -triple=riscv64 -mattr=+zifencei
/// -M no-aliases -show-encoding` (LLVM 23).
const LLVM_REFERENCE: &[([u8; 4], &str)] = &[
    ([0x37, 0x55, 0x34, 0x12], "lui a0, 74565"),
    ([0x37, 0xf5, 0xff, 0xff], "lui a0, 1048575"),
    ([0x97, 0x02, 0x01, 0x00], "auipc t0, 16"),
    ([0xef, 0xf0, 0x9f, 0xff], "jal ra, -8"),
    ([0xe7, 0x00, 0x45, 0x00], "jalr ra, 4(a0)"),
    ([0x63, 0x08, 0xb5, 0x00], "beq a0, a1, 16"),
    ([0x63, 0x70, 0xb5, 0x80], "bgeu a0, a1, -4096"),
    ([0x03, 0x05, 0xf1, 0xff], "lb a0, -1(sp)"),
    ([0x83, 0x30, 0x81, 0x00], "ld ra, 8(sp)"),
    ([0x03, 0x63, 0xf4, 0x7f], "lwu t1, 2047(s0)"),
    ([0x23, 0x30, 0x11, 0x80], "sd ra, -2048(sp)"),
    ([0x13, 0x05, 0xf5, 0xff], "addi a0, a0, -1"),
    ([0x13, 0xa5, 0x35, 0x00], "slti a0, a1, 3"),
    ([0x13, 0xb5, 0x35, 0x00], "sltiu a0, a1, 3"),
    ([0x13, 0xc5, 0xf5, 0xff], "xori a0, a1, -1"),
    ([0x13, 0x15, 0xf5, 0x03], "slli a0, a0, 63"),
    ([0x13, 0x55, 0x15, 0x00], "srli a0, a0, 1"),
    ([0x13, 0x55, 0x05, 0x42], "srai a0, a0, 32"),
    ([0x33, 0x85, 0xc5, 0x00], "add a0, a1, a2"),
    ([0x33, 0x85, 0xc5, 0x40], "sub a0, a1, a2"),
    ([0x33, 0xd5, 0xc5, 0x40], "sra a0, a1, a2"),
    ([0x1b, 0x05, 0x15, 0x00], "addiw a0, a0, 1"),
    ([0x1b, 0x15, 0xf5, 0x01], "slliw a0, a0, 31"),
    ([0x1b, 0x55, 0x35, 0x40], "sraiw a0, a0, 3"),
    ([0x3b, 0x85, 0xc5, 0x40], "subw a0, a1, a2"),
    ([0x3b, 0xd5, 0xc5, 0x40], "sraw a0, a1, a2"),
    ([0x0f, 0x00, 0xf0, 0x0f], "fence iorw, iorw"),
    ([0x0f, 0x00, 0x10, 0x02], "fence r, w"),
    ([0x0f, 0x00, 0x00, 0x01], "fence w, 0"),
    ([0x0f, 0x00, 0x30, 0x83], "fence.tso"),
    ([0x0f, 0x10, 0x00, 0x00], "fence.i"),
    ([0x73, 0x00, 0x00, 0x00], "ecall"),
    ([0x73, 0x00, 0x10, 0x00], "ebreak"),
];

#[test]
fn matches_llvm_reference() {
    for (bytes, text) in LLVM_REFERENCE {
        let (inst, len) = decode(bytes).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(len, 4, "{text}");
        assert_eq!(inst.to_string(), *text, "{bytes:02x?}");
    }
}

#[test]
fn decodes_fields() {
    let word = |b: [u8; 4]| decode_word(u32::from_le_bytes(b)).unwrap();
    assert_eq!(
        word([0x37, 0xf5, 0xff, 0xff]),
        Inst::Lui {
            rd: Reg::A0,
            imm: -4096
        }
    );
    assert_eq!(
        word([0x63, 0x70, 0xb5, 0x80]),
        Inst::Branch {
            op: BranchOp::Bgeu,
            rs1: Reg::A0,
            rs2: Reg::A1,
            offset: -4096
        }
    );
    assert_eq!(
        word([0x23, 0x30, 0x11, 0x80]),
        Inst::Store {
            op: StoreOp::Sd,
            rs1: Reg::SP,
            rs2: Reg::RA,
            offset: -2048
        }
    );
    assert_eq!(
        word([0xef, 0xf0, 0x9f, 0xff]),
        Inst::Jal {
            rd: Reg::RA,
            offset: -8
        }
    );
    assert_eq!(
        word([0x13, 0x55, 0x05, 0x42]),
        Inst::OpImm {
            op: OpImmOp::Srai,
            rd: Reg::A0,
            rs1: Reg::A0,
            imm: 32
        }
    );
}

#[test]
fn branch_and_jump_offset_extremes() {
    // beq zero, zero, 4094 / -4096
    assert_eq!(
        decode_word(0x7e00_0fe3).unwrap(),
        Inst::Branch {
            op: BranchOp::Beq,
            rs1: Reg::ZERO,
            rs2: Reg::ZERO,
            offset: 4094
        }
    );
    assert_eq!(
        decode_word(0x8000_0063).unwrap(),
        Inst::Branch {
            op: BranchOp::Beq,
            rs1: Reg::ZERO,
            rs2: Reg::ZERO,
            offset: -4096
        }
    );
    // jal zero, 1048574 / -1048576
    assert_eq!(
        decode_word(0x7fff_f06f).unwrap(),
        Inst::Jal {
            rd: Reg::ZERO,
            offset: 1_048_574
        }
    );
    assert_eq!(
        decode_word(0x8000_006f).unwrap(),
        Inst::Jal {
            rd: Reg::ZERO,
            offset: -1_048_576
        }
    );
}

#[test]
fn reserved_fence_fields_are_ignored() {
    // fm = 0001 (reserved), rd = a0, rs1 = a1: still a normal fence rw, rw.
    let word = 0x1330_050f | (11 << 15);
    assert_eq!(
        decode_word(word).unwrap(),
        Inst::Fence {
            pred: FenceSet::RW,
            succ: FenceSet::RW
        }
    );
}

#[test]
fn reports_compressed_parcels_and_long_encodings() {
    // c.addi a0, 1 is not a 32-bit word.
    assert_eq!(
        decode_word(0x0505),
        Err(DecodeError::Compressed { half: 0x0505 })
    );
    // Low bits 11111: 48-bit or longer.
    assert_eq!(
        decode(&[0x1f, 0x00, 0x00, 0x00, 0x00, 0x00]),
        Err(DecodeError::UnsupportedLength { half: 0x001f })
    );
    // All ones is illegal; its low bits already mark a long encoding.
    assert_eq!(
        decode_word(0xffff_ffff),
        Err(DecodeError::UnsupportedLength { half: 0xffff })
    );
    assert_eq!(instruction_len(0x0505), Some(2));
    assert_eq!(instruction_len(0x0513), Some(4));
    assert_eq!(instruction_len(0x003f), None);
}

#[test]
fn reports_truncation() {
    assert_eq!(
        decode(&[]),
        Err(DecodeError::Truncated {
            needed: 2,
            available: 0
        })
    );
    assert_eq!(
        decode(&[0x13]),
        Err(DecodeError::Truncated {
            needed: 2,
            available: 1
        })
    );
    assert_eq!(
        decode(&[0x13, 0x05, 0xf5]),
        Err(DecodeError::Truncated {
            needed: 4,
            available: 3
        })
    );
    // A compressed instruction needs two bytes alone.
    assert_eq!(decode(&[0x05, 0x05]).map(|(_, len)| len), Ok(2));
}

#[test]
fn reads_only_the_instruction() {
    let (inst, len) = decode(&[0x73, 0x00, 0x00, 0x00, 0xff, 0xff]).unwrap();
    assert_eq!((inst, len), (Inst::Ecall, 4));
}

#[test]
fn rejects_illegal_words() {
    let illegal = [
        0x0000_0000,                // all zeros: illegal even as a compressed parcel
        0x0000_7003,                // load funct3 111
        0x0000_4023,                // store funct3 100
        0x0000_2063,                // branch funct3 010
        0x0000_1067,                // jalr funct3 001
        0x0400_0033,                // OP funct7 0000010 (no such instruction)
        0x4000_1033,                // OP funct7 0100000 with sll
        0x8000_1013,                // slli with bits 31:26 set
        0x0200_101b,                // slliw with shamt bit 5 set
        0x0000_6033 | (0x20 << 25), // OP funct7 0100000 with or
        0x0000_200f,                // MISC-MEM funct3 010
        0x1050_0073,                // wfi (privileged)
        0x0000_0573,                // ecall with rd != 0 (reserved)
        0x0000_0007,                // LOAD-FP with width 000 (vector, not supported)
        0x0000_002f,                // AMO with funct3 000 (no such width)
    ];
    for word in illegal {
        assert_eq!(
            decode_word(word),
            Err(DecodeError::Illegal { word }),
            "{word:#010x}"
        );
    }
}

#[test]
fn ends_block() {
    assert!(
        Inst::Jal {
            rd: Reg::ZERO,
            offset: 0
        }
        .ends_block()
    );
    assert!(Inst::Ecall.ends_block());
    assert!(Inst::FenceI.ends_block());
    assert!(
        !Inst::Fence {
            pred: FenceSet::RW,
            succ: FenceSet::RW
        }
        .ends_block()
    );
    assert!(
        !Inst::Lui {
            rd: Reg::A0,
            imm: 0
        }
        .ends_block()
    );
}

#[test]
fn registers() {
    assert_eq!(Reg::new(8).unwrap().to_string(), "s0");
    assert_eq!(Reg::T6.index(), 31);
    assert!(Reg::ZERO.is_zero());
    assert_eq!(Reg::new(32), None);
}

/// Compressed encodings from `llvm-mc -mattr=+c -show-encoding`, and the
/// base instruction each one expands to.
const COMPRESSED_REFERENCE: &[([u8; 2], &str)] = &[
    ([0x2e, 0x85], "add a0, zero, a1"),   // c.mv a0, a1
    ([0x2e, 0x95], "add a0, a0, a1"),     // c.add a0, a1
    ([0x15, 0x45], "addi a0, zero, 5"),   // c.li a0, 5
    ([0x05, 0x05], "addi a0, a0, 1"),     // c.addi a0, 1
    ([0x01, 0x00], "addi zero, zero, 0"), // c.nop
    ([0x82, 0x80], "jalr zero, 0(ra)"),   // c.jr ra
    ([0x02, 0x95], "jalr ra, 0(a0)"),     // c.jalr a0
    ([0x01, 0xa8], "jal zero, 16"),       // c.j 16
    ([0x01, 0xc5], "beq a0, zero, 8"),    // c.beqz a0, 8
    ([0x01, 0x25], "addiw a0, a0, 0"),    // c.addiw a0, 0
    ([0x05, 0x61], "addi sp, sp, 32"),    // c.addi16sp sp, 32
    ([0x28, 0x00], "addi a0, sp, 8"),     // c.addi4spn a0, sp, 8
    ([0x05, 0x65], "lui a0, 1"),          // c.lui a0, 1
    ([0xa2, 0x60], "ld ra, 8(sp)"),       // c.ldsp ra, 8(sp)
    ([0x05, 0x8c], "sub s0, s0, s1"),     // c.sub s0, s1
    ([0x02, 0x90], "ebreak"),             // c.ebreak
    ([0x0e, 0x05], "slli a0, a0, 3"),     // c.slli a0, 3
];

#[test]
fn expands_compressed_instructions() {
    for (bytes, text) in COMPRESSED_REFERENCE {
        let (inst, len) = decode(bytes).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(len, 2, "{text}");
        assert_eq!(inst.to_string(), *text, "{bytes:02x?}");
    }
}

#[test]
fn rejects_reserved_compressed_encodings() {
    let reserved = [
        0x0000, // all zeros (c.addi4spn with zero immediate)
        0x6101, // c.addi16sp with zero immediate
        0x6501, // c.lui a0 with zero immediate
        0x2001, // c.addiw with rd = x0
        0x4002, // c.lwsp with rd = x0
        0x6002, // c.ldsp with rd = x0
        0x8002, // c.jr with rs1 = x0
        0x9c41, // c.subw-space funct2 10 (reserved; Zcb c.mul)
        0x8000, // quadrant 0 funct3 100 (reserved)
    ];
    for half in reserved {
        assert_eq!(
            decode_compressed(half),
            Err(DecodeError::Illegal { word: half.into() }),
            "{half:#06x}"
        );
    }
}

/// F, D and Zicsr encodings and text from `llvm-mc -mattr=+f,+d,+c,+zicsr
/// -M no-aliases -show-encoding`.
const FLOAT_REFERENCE: &[(&[u8], &str)] = &[
    (&[0x07, 0x20, 0x85, 0x00], "flw ft0, 8(a0)"),
    (&[0x07, 0x35, 0x01, 0xff], "fld fa0, -16(sp)"),
    (&[0x27, 0xa2, 0x15, 0x00], "fsw ft1, 4(a1)"),
    (&[0x53, 0xf0, 0x20, 0x00], "fadd.s ft0, ft1, ft2, dyn"),
    (&[0x53, 0x95, 0xc5, 0x02], "fadd.d fa0, fa1, fa2, rtz"),
    (&[0x53, 0xc0, 0x20, 0x10], "fmul.s ft0, ft1, ft2, rmm"),
    (&[0x53, 0xb0, 0x00, 0x58], "fsqrt.s ft0, ft1, rup"),
    (
        &[0x4b, 0xa5, 0xc5, 0x68],
        "fnmsub.s fa0, fa1, fa2, fa3, rdn",
    ),
    (&[0x53, 0xa5, 0xc5, 0x22], "fsgnjx.d fa0, fa1, fa2"),
    (&[0x53, 0x90, 0x20, 0x2a], "fmax.d ft0, ft1, ft2"),
    (&[0x53, 0x15, 0xb5, 0xa0], "flt.s a0, fa0, fa1"),
    (&[0x53, 0x15, 0x05, 0xe2], "fclass.d a0, fa0"),
    (&[0x53, 0x15, 0x05, 0xc2], "fcvt.w.d a0, fa0, rtz"),
    (&[0x53, 0x05, 0x35, 0xc0], "fcvt.lu.s a0, fa0, rne"),
    (&[0x53, 0x05, 0x05, 0xd2], "fcvt.d.w fa0, a0"),
    (&[0x53, 0x15, 0x25, 0xd2], "fcvt.d.l fa0, a0, rtz"),
    (&[0x53, 0xf5, 0x15, 0x40], "fcvt.s.d fa0, fa1, dyn"),
    (&[0x53, 0x85, 0x05, 0x42], "fcvt.d.s fa0, fa1"),
    (&[0x53, 0x05, 0x05, 0xe0], "fmv.x.w a0, fa0"),
    (&[0x53, 0x05, 0x05, 0xf2], "fmv.d.x fa0, a0"),
    (&[0x73, 0x95, 0x35, 0x00], "csrrw a0, fcsr, a1"),
    (&[0x73, 0xd5, 0x21, 0x00], "csrrwi a0, frm, 3"),
    (&[0x73, 0x25, 0x10, 0xc0], "csrrs a0, time, zero"),
    (&[0x88, 0x25], "fld fa0, 8(a1)"),  // c.fld
    (&[0x88, 0xa5], "fsd fa0, 8(a1)"),  // c.fsd
    (&[0x42, 0x24], "fld fs0, 16(sp)"), // c.fldsp
    (&[0x22, 0xa8], "fsd fs0, 16(sp)"), // c.fsdsp
];

#[test]
fn decodes_float_and_csr_instructions() {
    for (bytes, text) in FLOAT_REFERENCE {
        let (inst, len) = decode(bytes).unwrap_or_else(|e| panic!("{text}: {e}"));
        assert_eq!(len, bytes.len(), "{text}");
        assert_eq!(inst.to_string(), *text, "{bytes:02x?}");
    }
    // Reserved rounding modes 5 and 6.
    assert!(decode_word(0x02c5_d553).is_err());
    assert!(decode_word(0x02c5_e553).is_err());
}
