//! Floating-point semantics for [`Op::Float`](opencpu_ir::Op::Float).
//!
//! Arithmetic is IEEE 754 with every rounding mode and exact exception
//! flags, computed in software (`rustc_apfloat`, LLVM's APFloat), so results
//! do not depend on the host's FPU. On top of IEEE: NaN results are
//! canonical, minimum/maximum follow IEEE 754-2019 minimumNumber, and
//! conversions to integers saturate, as RISC-V defines.

use core::cmp::Ordering;

use opencpu_ir::{FloatFlags, FloatFormat, FloatOp};
use rustc_apfloat::ieee::{Double, IeeeFloat, Semantics, Single};
use rustc_apfloat::{Float, FloatConvert, Round, Status, StatusAnd};

/// Bits 64 and up of the result hold the flags.
const FLAGS_SHIFT: u32 = 64;

fn round(rm: u8) -> Round {
    match rm {
        1 => Round::TowardZero,
        2 => Round::TowardNegative,
        3 => Round::TowardPositive,
        4 => Round::NearestTiesToAway,
        _ => Round::NearestTiesToEven,
    }
}

fn flags(status: Status) -> u8 {
    let mut f = 0;
    if status.contains(Status::INVALID_OP) {
        f |= FloatFlags::NV;
    }
    if status.contains(Status::DIV_BY_ZERO) {
        f |= FloatFlags::DZ;
    }
    if status.contains(Status::OVERFLOW) {
        f |= FloatFlags::OF;
    }
    if status.contains(Status::UNDERFLOW) {
        f |= FloatFlags::UF;
    }
    if status.contains(Status::INEXACT) {
        f |= FloatFlags::NX;
    }
    f
}

/// Evaluates `op` and returns `value | flags << 64`.
pub(crate) fn eval(op: FloatOp, fmt: FloatFormat, args: [u128; 3], rm: u8) -> u128 {
    let (value, flags) = match fmt {
        FloatFormat::F32 => eval_in::<Single>(op, args, rm),
        FloatFormat::F64 => eval_in::<Double>(op, args, rm),
    };
    value | (u128::from(flags) << FLAGS_SHIFT)
}

/// Format parameters the generic code needs.
/// Single precision with a 15-bit exponent: rounds like binary32 but
/// without its exponent limit, to tell whether a result overflowed.
struct WideSingleS;
impl Semantics for WideSingleS {
    const BITS: usize = 39;
    const EXP_BITS: usize = 15;
}
type WideSingle = IeeeFloat<WideSingleS>;

/// Double precision with a 15-bit exponent.
struct WideDoubleS;
impl Semantics for WideDoubleS {
    const BITS: usize = 68;
    const EXP_BITS: usize = 15;
}
type WideDouble = IeeeFloat<WideDoubleS>;

trait Format:
    Float
    + FloatConvert<Single>
    + FloatConvert<Double>
    + FloatConvert<WideSingle>
    + FloatConvert<Self::Wide>
{
    /// The same precision with a much wider exponent range.
    type Wide: Float + FloatConvert<Self>;
    /// Total width in bits.
    const WIDTH: u32;
    /// Fraction bits (without the implicit one).
    const FRAC: u32;
    const CANONICAL_NAN: u128;
}

impl Format for Single {
    type Wide = WideSingle;
    const WIDTH: u32 = 32;
    const FRAC: u32 = 23;
    const CANONICAL_NAN: u128 = 0x7fc0_0000;
}

impl Format for Double {
    type Wide = WideDouble;
    const WIDTH: u32 = 64;
    const FRAC: u32 = 52;
    const CANONICAL_NAN: u128 = 0x7ff8_0000_0000_0000;
}

/// The bits of `x`, with any NaN made canonical.
fn bits<F: Format>(x: F) -> u128 {
    if x.is_nan() {
        F::CANONICAL_NAN
    } else {
        x.to_bits()
    }
}

/// IEEE 754 overflow: the result rounded with an unbounded exponent exceeds
/// the largest finite number. APFloat only flags it when the result becomes
/// infinite; with a rounding mode that stops at the largest finite number,
/// recompute in the wide format to tell.
fn with_overflow<F: Format>(r: StatusAnd<F>, wide: impl FnOnce() -> F::Wide) -> StatusAnd<F> {
    let at_limit = !r.value.is_nan() && r.value.abs().bitwise_eq(F::largest());
    if at_limit && r.status.contains(Status::INEXACT) && !r.status.contains(Status::OVERFLOW) {
        let mut loses = false;
        let limit: F::Wide = F::largest().convert(&mut loses).value;
        if wide().abs().partial_cmp(&limit) == Some(Ordering::Greater) {
            return StatusAnd {
                status: r.status | Status::OVERFLOW,
                value: r.value,
            };
        }
    }
    r
}

/// `x` in the wide format (exact).
fn widen<F: Format>(x: F) -> F::Wide {
    let mut loses = false;
    x.convert(&mut loses).value
}

/// A rounded result: canonical bits and flags.
fn rounded<F: Format>(r: StatusAnd<F>) -> (u128, u8) {
    (bits(r.value), flags(r.status))
}

fn eval_in<F: Format>(op: FloatOp, args: [u128; 3], rm: u8) -> (u128, u8) {
    let mask = |b: u32| {
        if b == 128 {
            u128::MAX
        } else {
            (1u128 << b) - 1
        }
    };
    let fl = |i: usize| F::from_bits(args[i] & mask(F::WIDTH));
    let r = round(rm);
    match op {
        FloatOp::Add => rounded(with_overflow(fl(0).add_r(fl(1), r), || {
            widen(fl(0)).add_r(widen(fl(1)), r).value
        })),
        FloatOp::Sub => rounded(with_overflow(fl(0).sub_r(fl(1), r), || {
            widen(fl(0)).sub_r(widen(fl(1)), r).value
        })),
        FloatOp::Mul => rounded(with_overflow(fl(0).mul_r(fl(1), r), || {
            widen(fl(0)).mul_r(widen(fl(1)), r).value
        })),
        FloatOp::Div => rounded(with_overflow(fl(0).div_r(fl(1), r), || {
            widen(fl(0)).div_r(widen(fl(1)), r).value
        })),
        FloatOp::Sqrt => sqrt::<F>(fl(0), r),
        FloatOp::MulAdd | FloatOp::MulSub | FloatOp::NegMulSub | FloatOp::NegMulAdd => {
            let (a, b, c) = (fl(0), fl(1), fl(2));
            // ∞ × 0 is invalid even when the addend is a quiet NaN.
            if (a.is_infinite() && b.is_zero()) || (a.is_zero() && b.is_infinite()) {
                return (F::CANONICAL_NAN, FloatFlags::NV);
            }
            let a = if matches!(op, FloatOp::NegMulSub | FloatOp::NegMulAdd) {
                -a
            } else {
                a
            };
            let c = if matches!(op, FloatOp::MulSub | FloatOp::NegMulAdd) {
                -c
            } else {
                c
            };
            rounded(with_overflow(a.mul_add_r(b, c, r), || {
                widen(a).mul_add_r(widen(b), widen(c), r).value
            }))
        }
        FloatOp::Min | FloatOp::Max => min_max::<F>(fl(0), fl(1), op == FloatOp::Max),
        FloatOp::Eq | FloatOp::Lt | FloatOp::Le => compare::<F>(op, fl(0), fl(1)),
        FloatOp::ToI32 | FloatOp::ToU32 | FloatOp::ToI64 | FloatOp::ToU64 => {
            to_int::<F>(op, fl(0), r)
        }
        FloatOp::FromI32 => from_int::<F>(i128::from(args[0] as u32 as i32), r),
        FloatOp::FromU32 => from_int::<F>(i128::from(args[0] as u32), r),
        FloatOp::FromI64 => from_int::<F>(i128::from(args[0] as u64 as i64), r),
        FloatOp::FromU64 => from_int::<F>(i128::from(args[0] as u64), r),
        FloatOp::ToF32 => {
            let mut loses = false;
            let c: StatusAnd<Single> = fl(0).convert_r(r, &mut loses);
            rounded(with_overflow(c, || {
                let w: StatusAnd<WideSingle> = fl(0).convert_r(r, &mut loses);
                w.value
            }))
        }
        FloatOp::ToF64 => {
            let mut loses = false;
            let c: StatusAnd<Double> = fl(0).convert_r(r, &mut loses);
            rounded(c)
        }
        FloatOp::Class => (class::<F>(args[0] & mask(F::WIDTH)), 0),
    }
}

/// minimumNumber / maximumNumber: a NaN operand is ignored (two NaNs give
/// the canonical NaN), −0 orders below +0, signaling NaNs raise invalid.
fn min_max<F: Format>(a: F, b: F, max: bool) -> (u128, u8) {
    let nv = if a.is_signaling() || b.is_signaling() {
        FloatFlags::NV
    } else {
        0
    };
    let pick = match (a.is_nan(), b.is_nan()) {
        (true, true) => return (F::CANONICAL_NAN, nv),
        (true, false) => b,
        (false, true) => a,
        (false, false) => {
            let a_first = match a.partial_cmp(&b) {
                Some(Ordering::Less) => !max,
                Some(Ordering::Greater) => max,
                // Equal: only ±0 differ; min takes the negative one.
                _ => a.is_negative() != max,
            };
            if a_first { a } else { b }
        }
    };
    (pick.to_bits(), nv)
}

fn compare<F: Format>(op: FloatOp, a: F, b: F) -> (u128, u8) {
    if a.is_nan() || b.is_nan() {
        let signaling = a.is_signaling() || b.is_signaling();
        let nv = if op != FloatOp::Eq || signaling {
            FloatFlags::NV
        } else {
            0
        };
        return (0, nv);
    }
    let ord = a.partial_cmp(&b).expect("not NaN");
    let r = match op {
        FloatOp::Eq => ord == Ordering::Equal,
        FloatOp::Lt => ord == Ordering::Less,
        _ => ord != Ordering::Greater,
    };
    (u128::from(r), 0)
}

/// Float to integer, rounded by `r`, saturating on overflow and NaN with
/// the invalid flag; the result is sign-extended to 64 bits.
fn to_int<F: Format>(op: FloatOp, x: F, r: Round) -> (u128, u8) {
    let (min, max): (i128, i128) = match op {
        FloatOp::ToI32 => (i128::from(i32::MIN), i128::from(i32::MAX)),
        FloatOp::ToU32 => (0, i128::from(u32::MAX)),
        FloatOp::ToI64 => (i128::from(i64::MIN), i128::from(i64::MAX)),
        _ => (0, i128::from(u64::MAX)),
    };
    let wide_to_bits = |v: i128| -> u128 {
        // 32-bit results are sign-extended (RV64 `fcvt.w[u]`).
        match op {
            FloatOp::ToI32 | FloatOp::ToU32 => (v as i32 as i64 as u64).into(),
            _ => (v as u64).into(),
        }
    };
    if x.is_nan() {
        return (wide_to_bits(max), FloatFlags::NV);
    }
    if x.is_infinite() {
        let v = if x.is_negative() { min } else { max };
        return (wide_to_bits(v), FloatFlags::NV);
    }
    let StatusAnd { status, value } = x.round_to_integral(r);
    // An integral value of a binary format fits in i128 unless it is huge;
    // those are out of range anyway.
    let mut exact = true;
    let wide = value.to_i128_r(128, Round::TowardZero, &mut exact);
    let v = if wide.status.contains(Status::INVALID_OP) {
        if value.is_negative() {
            i128::MIN
        } else {
            i128::MAX
        }
    } else {
        wide.value
    };
    if v < min || v > max {
        let v = if v < min { min } else { max };
        return (wide_to_bits(v), FloatFlags::NV);
    }
    let nx = if status.contains(Status::INEXACT) {
        FloatFlags::NX
    } else {
        0
    };
    (wide_to_bits(v), nx)
}

fn from_int<F: Format>(v: i128, r: Round) -> (u128, u8) {
    rounded(F::from_i128_r(v, r))
}

/// Correctly rounded square root, from an exact integer square root.
fn sqrt<F: Format>(x: F, r: Round) -> (u128, u8) {
    if x.is_nan() {
        let nv = if x.is_signaling() { FloatFlags::NV } else { 0 };
        return (F::CANONICAL_NAN, nv);
    }
    if x.is_zero() || (x.is_infinite() && !x.is_negative()) {
        return (x.to_bits(), 0); // ±0 and +∞ are their own roots
    }
    if x.is_negative() {
        return (F::CANONICAL_NAN, FloatFlags::NV);
    }
    // x = m × 2^e with an integer significand m.
    let b = x.to_bits();
    let biased = (b >> F::FRAC) as i32 & ((1 << (F::WIDTH - 1 - F::FRAC)) - 1);
    let frac = b & ((1 << F::FRAC) - 1);
    let bias = (1 << (F::WIDTH - 2 - F::FRAC)) - 1;
    let (mut m, mut e) = if biased == 0 {
        (frac, 1 - bias - F::FRAC as i32) // subnormal
    } else {
        (frac | (1 << F::FRAC), biased - bias - F::FRAC as i32)
    };
    if e % 2 != 0 {
        m <<= 1;
        e -= 1;
    }
    // Scale m by 4^k so the root has a few more bits than the significand.
    let want_bits = 2 * (F::FRAC + 4);
    let have = 128 - m.leading_zeros();
    let k = want_bits.saturating_sub(have).div_ceil(2);
    let n = m << (2 * k);
    let root = isqrt(n);
    let sticky = u128::from(root * root != n);
    // (root << 1 | sticky) rounds the same way as the exact root, and the
    // final scaling is exact: square roots are never subnormal.
    let StatusAnd { status, value } = F::from_u128_r((root << 1) | sticky, r);
    let scaled = value.scalbn(e / 2 - k as i32 - 1);
    let nx = if status.contains(Status::INEXACT) || sticky != 0 {
        FloatFlags::NX
    } else {
        0
    };
    (scaled.to_bits(), nx)
}

/// ⌊√n⌋.
fn isqrt(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    // Newton's method from an over-estimate.
    let mut x = 1u128 << (128 - n.leading_zeros()).div_ceil(2);
    loop {
        let y = (x + n / x) / 2;
        if y >= x {
            return x;
        }
        x = y;
    }
}

/// RISC-V `fclass`: one bit set, 0 = −∞ … 7 = +∞, 8 = signaling NaN,
/// 9 = quiet NaN.
fn class<F: Format>(b: u128) -> u128 {
    let sign = b >> (F::WIDTH - 1) & 1 == 1;
    let exp_mask = (1u128 << (F::WIDTH - 1 - F::FRAC)) - 1;
    let exp = (b >> F::FRAC) & exp_mask;
    let frac = b & ((1 << F::FRAC) - 1);
    let bit = match (exp, frac) {
        (e, 0) if e == exp_mask => {
            if sign {
                0
            } else {
                7
            }
        }
        (e, f) if e == exp_mask => {
            if f >> (F::FRAC - 1) == 1 {
                9
            } else {
                8
            }
        }
        (0, 0) => {
            if sign {
                3
            } else {
                4
            }
        }
        (0, _) => {
            if sign {
                2
            } else {
                5
            }
        }
        _ => {
            if sign {
                1
            } else {
                6
            }
        }
    };
    1 << bit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f64_op(op: FloatOp, a: f64, b: f64, rm: u8) -> (f64, u8) {
        let r = eval(
            op,
            FloatFormat::F64,
            [a.to_bits().into(), b.to_bits().into(), 0],
            rm,
        );
        (f64::from_bits(r as u64), (r >> 64) as u8)
    }

    fn f32_op(op: FloatOp, a: f32, b: f32, rm: u8) -> (f32, u8) {
        let r = eval(
            op,
            FloatFormat::F32,
            [a.to_bits().into(), b.to_bits().into(), 0],
            rm,
        );
        (f32::from_bits(r as u32), (r >> 64) as u8)
    }

    #[test]
    fn arithmetic_and_flags() {
        assert_eq!(f64_op(FloatOp::Add, 1.0, 2.0, 0), (3.0, 0));
        assert_eq!(
            f64_op(FloatOp::Add, 0.1, 0.2, 0),
            (0.1 + 0.2, FloatFlags::NX)
        );
        assert_eq!(
            f64_op(FloatOp::Div, 1.0, 0.0, 0),
            (f64::INFINITY, FloatFlags::DZ)
        );
        let (nan, fl) = f64_op(FloatOp::Sub, f64::INFINITY, f64::INFINITY, 0);
        assert_eq!((nan.to_bits(), fl), (0x7ff8_0000_0000_0000, FloatFlags::NV));
        assert_eq!(
            f64_op(FloatOp::Mul, f64::MAX, 2.0, 0),
            (f64::INFINITY, FloatFlags::OF | FloatFlags::NX)
        );
        // Rounding toward zero instead of up to +∞.
        assert_eq!(
            f64_op(FloatOp::Mul, f64::MAX, 2.0, 1),
            (f64::MAX, FloatFlags::OF | FloatFlags::NX)
        );
        // 1/3 rounded down and up differ by one ulp.
        let (down, _) = f32_op(FloatOp::Div, 1.0, 3.0, 2);
        let (up, _) = f32_op(FloatOp::Div, 1.0, 3.0, 3);
        assert_eq!(up.to_bits() - down.to_bits(), 1);
    }

    #[test]
    fn square_roots_match_the_host() {
        for x in [
            0.0f64,
            1.0,
            2.0,
            3.0,
            0.5,
            1e-310,
            123_456.789,
            f64::MAX,
            4.0,
            1e300,
        ] {
            let (r, fl) = f64_op(FloatOp::Sqrt, x, 0.0, 0);
            assert_eq!(r.to_bits(), x.sqrt().to_bits(), "sqrt({x})");
            assert_eq!(fl != 0, r * r != x || x == 1e-310, "flags of sqrt({x})");
        }
        for x in [2.0f32, 1e-40, 3.0e38, 0.25] {
            let (r, _) = f32_op(FloatOp::Sqrt, x, 0.0, 0);
            assert_eq!(r.to_bits(), x.sqrt().to_bits(), "sqrt({x})");
        }
        let (nan, fl) = f64_op(FloatOp::Sqrt, -1.0, 0.0, 0);
        assert!(nan.is_nan());
        assert_eq!(fl, FloatFlags::NV);
        assert_eq!(
            f64_op(FloatOp::Sqrt, -0.0, 0.0, 0).0.to_bits(),
            (-0.0f64).to_bits()
        );
    }

    #[test]
    fn min_max_compare_and_class() {
        let snan = f64::from_bits(0x7ff0_0000_0000_0001);
        assert_eq!(f64_op(FloatOp::Min, f64::NAN, 1.0, 0), (1.0, 0));
        assert_eq!(f64_op(FloatOp::Min, snan, 1.0, 0), (1.0, FloatFlags::NV));
        assert_eq!(
            f64_op(FloatOp::Min, -0.0, 0.0, 0).0.to_bits(),
            (-0.0f64).to_bits()
        );
        assert_eq!(f64_op(FloatOp::Max, -0.0, 0.0, 0).0.to_bits(), 0);
        assert_eq!(f64_op(FloatOp::Eq, f64::NAN, 1.0, 0), (0.0, 0));
        assert_eq!(f64_op(FloatOp::Lt, f64::NAN, 1.0, 0), (0.0, FloatFlags::NV));
        assert_eq!(f64_op(FloatOp::Le, 1.0, 1.0, 0).0.to_bits(), 1);
        let class = |x: f64| {
            eval(
                FloatOp::Class,
                FloatFormat::F64,
                [x.to_bits().into(), 0, 0],
                0,
            )
        };
        assert_eq!(class(f64::NEG_INFINITY), 1);
        assert_eq!(class(-0.0), 1 << 3);
        assert_eq!(class(1e-310), 1 << 5);
        assert_eq!(class(snan), 1 << 8);
        assert_eq!(class(f64::NAN), 1 << 9);
    }

    #[test]
    fn integer_conversions() {
        let to = |op, x: f64, rm| {
            let r = eval(op, FloatFormat::F64, [x.to_bits().into(), 0, 0], rm);
            (r as u64, (r >> 64) as u8)
        };
        assert_eq!(to(FloatOp::ToI32, 2.5, 0), (2, FloatFlags::NX));
        assert_eq!(to(FloatOp::ToI32, 2.5, 4), (3, FloatFlags::NX));
        assert_eq!(to(FloatOp::ToI32, -2.5, 2), (-3i64 as u64, FloatFlags::NX));
        assert_eq!(
            to(FloatOp::ToI32, 3e9, 0),
            (i32::MAX as u64, FloatFlags::NV)
        );
        assert_eq!(
            to(FloatOp::ToI32, f64::NAN, 0),
            (i32::MAX as u64, FloatFlags::NV)
        );
        // fcvt.wu of a huge value: all ones, sign-extended.
        assert_eq!(to(FloatOp::ToU32, 1e10, 0), (u64::MAX, FloatFlags::NV));
        assert_eq!(to(FloatOp::ToU32, -0.5, 1), (0, FloatFlags::NX));
        assert_eq!(to(FloatOp::ToU32, -1.0, 1), (0, FloatFlags::NV));
        assert_eq!(
            to(FloatOp::ToI64, -1e30, 0),
            (i64::MIN as u64, FloatFlags::NV)
        );
        assert_eq!(to(FloatOp::ToU64, 1e19, 0), (10_000_000_000_000_000_000, 0));

        let from = |op, v: u64, rm| {
            let r = eval(op, FloatFormat::F32, [v.into(), 0, 0], rm);
            (f32::from_bits(r as u32), (r >> 64) as u8)
        };
        assert_eq!(from(FloatOp::FromI32, -7i32 as u32 as u64, 0), (-7.0, 0));
        assert_eq!(
            from(FloatOp::FromU64, u64::MAX, 0),
            (1.8446744e19, FloatFlags::NX)
        );
        assert_eq!(
            from(FloatOp::FromI64, (1 << 24) + 1, 1),
            (16_777_216.0, FloatFlags::NX)
        );
    }
}
