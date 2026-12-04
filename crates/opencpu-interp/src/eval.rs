//! Integer semantics. Every value is a `u128` holding its type's width in the
//! low bits, with the bits above zero.
//!
//! Public so that other tools give operations exactly the interpreter's
//! meaning: the optimizer folds constants with these functions.

use opencpu_ir::{AtomicRmwOp, BinaryOp, ConvertOp, IntCC, Type, UnaryOp};

/// Sign-extends the low `ty.bits()` bits of `x`.
fn sext(ty: Type, x: u128) -> i128 {
    let shift = 128 - ty.bits();
    ((x << shift) as i128) >> shift
}

/// High 128 bits of the unsigned 256-bit product.
fn umulhi128(a: u128, b: u128) -> u128 {
    let (a_lo, a_hi) = (a as u64 as u128, a >> 64);
    let (b_lo, b_hi) = (b as u64 as u128, b >> 64);
    let lo_lo = a_lo * b_lo;
    let lo_hi = a_lo * b_hi;
    let hi_lo = a_hi * b_lo;
    let hi_hi = a_hi * b_hi;
    let mid = (lo_lo >> 64) + (lo_hi as u64 as u128) + (hi_lo as u64 as u128);
    hi_hi + (lo_hi >> 64) + (hi_lo >> 64) + (mid >> 64)
}

/// The result of [`Op::Unary`](opencpu_ir::Op::Unary) on `x` of type `ty`.
pub fn unary(op: UnaryOp, ty: Type, x: u128) -> u128 {
    let bits = ty.bits();
    let r = match op {
        UnaryOp::Not => !x,
        UnaryOp::Neg => x.wrapping_neg(),
        UnaryOp::Clz => u128::from(x.leading_zeros() - (128 - bits)),
        UnaryOp::Ctz => u128::from(if x == 0 { bits } else { x.trailing_zeros() }),
        UnaryOp::Popcnt => u128::from(x.count_ones()),
        UnaryOp::Bswap => x.swap_bytes() >> (128 - bits),
    };
    r & ty.mask()
}

/// The result of [`Op::Binary`](opencpu_ir::Op::Binary) on `a` and `b` of
/// type `ty` (the type of `a`). `None` when a division precondition is
/// violated.
pub fn binary(op: BinaryOp, ty: Type, a: u128, b: u128) -> Option<u128> {
    let bits = ty.bits();
    let wide = bits == 128;
    let amount = || b % u128::from(bits);
    let r = match op {
        BinaryOp::Add => a.wrapping_add(b),
        BinaryOp::Sub => a.wrapping_sub(b),
        BinaryOp::Mul => a.wrapping_mul(b),
        BinaryOp::UMulHi if wide => umulhi128(a, b),
        BinaryOp::UMulHi => (a * b) >> bits,
        BinaryOp::SMulHi if wide => {
            let mut hi = umulhi128(a, b);
            if (a as i128) < 0 {
                hi = hi.wrapping_sub(b);
            }
            if (b as i128) < 0 {
                hi = hi.wrapping_sub(a);
            }
            hi
        }
        BinaryOp::SMulHi => ((sext(ty, a) * sext(ty, b)) >> bits) as u128,
        BinaryOp::SUMulHi if wide => {
            let hi = umulhi128(a, b);
            if (a as i128) < 0 {
                hi.wrapping_sub(b)
            } else {
                hi
            }
        }
        BinaryOp::SUMulHi => ((sext(ty, a) * b as i128) >> bits) as u128,
        BinaryOp::UDiv | BinaryOp::URem if b == 0 => return None,
        BinaryOp::UDiv => a / b,
        BinaryOp::URem => a % b,
        BinaryOp::SDiv | BinaryOp::SRem => {
            let (sa, sb) = (sext(ty, a), sext(ty, b));
            let min = sext(ty, 1 << (bits - 1));
            if sb == 0 || (sa == min && sb == -1) {
                return None;
            }
            (if op == BinaryOp::SDiv {
                sa / sb
            } else {
                sa % sb
            }) as u128
        }
        BinaryOp::And => a & b,
        BinaryOp::Or => a | b,
        BinaryOp::Xor => a ^ b,
        BinaryOp::Shl => a << amount(),
        BinaryOp::UShr => a >> amount(),
        BinaryOp::SShr => (sext(ty, a) >> amount()) as u128,
        BinaryOp::Rotl | BinaryOp::Rotr => {
            let n = amount() as u32;
            let n = if op == BinaryOp::Rotl {
                n
            } else {
                (bits - n) % bits
            };
            if n == 0 {
                a
            } else {
                (a << n) | (a >> (bits - n))
            }
        }
    };
    Some(r & ty.mask())
}

/// The value an atomic read-modify-write stores, given the old one.
pub fn atomic_rmw(op: AtomicRmwOp, ty: Type, old: u128, value: u128) -> u128 {
    let r = match op {
        AtomicRmwOp::Xchg => value,
        AtomicRmwOp::Add => old.wrapping_add(value),
        AtomicRmwOp::Sub => old.wrapping_sub(value),
        AtomicRmwOp::And => old & value,
        AtomicRmwOp::Or => old | value,
        AtomicRmwOp::Xor => old ^ value,
        AtomicRmwOp::SMin => {
            if sext(ty, old) <= sext(ty, value) {
                old
            } else {
                value
            }
        }
        AtomicRmwOp::SMax => {
            if sext(ty, old) >= sext(ty, value) {
                old
            } else {
                value
            }
        }
        AtomicRmwOp::UMin => old.min(value),
        AtomicRmwOp::UMax => old.max(value),
    };
    r & ty.mask()
}

/// The result of [`Op::Cmp`](opencpu_ir::Op::Cmp) on `a` and `b` of type
/// `ty`.
pub fn cmp(cond: IntCC, ty: Type, a: u128, b: u128) -> bool {
    let (sa, sb) = (sext(ty, a), sext(ty, b));
    match cond {
        IntCC::Eq => a == b,
        IntCC::Ne => a != b,
        IntCC::SLt => sa < sb,
        IntCC::SLe => sa <= sb,
        IntCC::SGt => sa > sb,
        IntCC::SGe => sa >= sb,
        IntCC::ULt => a < b,
        IntCC::ULe => a <= b,
        IntCC::UGt => a > b,
        IntCC::UGe => a >= b,
    }
}

/// The result of [`Op::Convert`](opencpu_ir::Op::Convert) of `x` from type
/// `from` to type `to`.
pub fn convert(op: ConvertOp, from: Type, to: Type, x: u128) -> u128 {
    match op {
        ConvertOp::Zext => x,
        ConvertOp::Sext => sext(from, x) as u128 & to.mask(),
        ConvertOp::Trunc => x & to.mask(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mul_high_matches_wide_arithmetic() {
        let samples = [
            0u128,
            1,
            2,
            0x7f,
            0x80,
            0xff,
            u64::MAX as u128,
            1 << 63,
            12345,
        ];
        for &a in &samples {
            for &b in &samples {
                let (a8, b8) = (a & 0xff, b & 0xff);
                assert_eq!(
                    binary(BinaryOp::SMulHi, Type::I8, a8, b8),
                    Some(((a8 as u8 as i8 as i32 * b8 as u8 as i8 as i32) >> 8) as u8 as u128)
                );
                assert_eq!(
                    binary(BinaryOp::SUMulHi, Type::I8, a8, b8),
                    Some(((a8 as u8 as i8 as i32 * b8 as i32) >> 8) as u8 as u128)
                );
                let (a64, b64) = (a as u64, b as u64);
                assert_eq!(
                    binary(BinaryOp::UMulHi, Type::I64, a64.into(), b64.into()),
                    Some(((a64 as u128 * b64 as u128) >> 64) as u64 as u128)
                );
            }
        }
        // 128-bit: (2^128 - 1)^2 = 2^256 - 2^129 + 1, high half 2^128 - 2.
        assert_eq!(umulhi128(u128::MAX, u128::MAX), u128::MAX - 1);
        // -1 * -1 = 1: high half 0. -1 (signed) * (2^128 - 1) (unsigned): high half -1.
        assert_eq!(
            binary(BinaryOp::SMulHi, Type::I128, u128::MAX, u128::MAX),
            Some(0)
        );
        assert_eq!(
            binary(BinaryOp::SUMulHi, Type::I128, u128::MAX, u128::MAX),
            Some(u128::MAX)
        );
    }

    #[test]
    fn division_preconditions() {
        assert_eq!(binary(BinaryOp::UDiv, Type::I32, 7, 0), None);
        assert_eq!(
            binary(BinaryOp::SRem, Type::I32, 0x8000_0000, 0xffff_ffff),
            None
        );
        assert_eq!(
            binary(BinaryOp::SDiv, Type::I32, 0xffff_fff9, 2),
            Some(0xffff_fffd)
        );
        assert_eq!(
            binary(BinaryOp::SRem, Type::I32, 0xffff_fff9, 2),
            Some(0xffff_ffff)
        );
    }

    #[test]
    fn shifts_and_rotations_wrap_the_amount() {
        assert_eq!(binary(BinaryOp::Shl, Type::I32, 1, 33), Some(2));
        assert_eq!(binary(BinaryOp::SShr, Type::I8, 0x80, 7), Some(0xff));
        assert_eq!(binary(BinaryOp::Rotl, Type::I8, 0x81, 1), Some(0x03));
        assert_eq!(binary(BinaryOp::Rotr, Type::I8, 0x81, 1), Some(0xc0));
        assert_eq!(binary(BinaryOp::Rotr, Type::I8, 0x81, 8), Some(0x81));
    }

    #[test]
    fn unary_ops() {
        assert_eq!(unary(UnaryOp::Clz, Type::I32, 1), 31);
        assert_eq!(unary(UnaryOp::Clz, Type::I32, 0), 32);
        assert_eq!(unary(UnaryOp::Ctz, Type::I16, 0), 16);
        assert_eq!(unary(UnaryOp::Bswap, Type::I32, 0x1122_3344), 0x4433_2211);
        assert_eq!(unary(UnaryOp::Neg, Type::I8, 1), 0xff);
        assert_eq!(unary(UnaryOp::Not, Type::Bool, 1), 0);
    }

    #[test]
    fn atomic_rmw_ops() {
        assert_eq!(atomic_rmw(AtomicRmwOp::Add, Type::I8, 0xff, 2), 1);
        assert_eq!(atomic_rmw(AtomicRmwOp::SMin, Type::I8, 0x80, 1), 0x80);
        assert_eq!(atomic_rmw(AtomicRmwOp::UMin, Type::I8, 0x80, 1), 1);
        assert_eq!(atomic_rmw(AtomicRmwOp::SMax, Type::I32, 0xffff_ffff, 0), 0);
        assert_eq!(atomic_rmw(AtomicRmwOp::Xchg, Type::I64, 5, 9), 9);
    }

    #[test]
    fn conversions() {
        assert_eq!(
            convert(ConvertOp::Sext, Type::I8, Type::I64, 0x80),
            0xffff_ffff_ffff_ff80
        );
        assert_eq!(convert(ConvertOp::Trunc, Type::I64, Type::I8, 0x1234), 0x34);
        assert!(cmp(IntCC::SLt, Type::I8, 0x80, 0x01));
        assert!(!cmp(IntCC::ULt, Type::I8, 0x80, 0x01));
    }
}
