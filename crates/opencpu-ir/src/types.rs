//! Value types.

use core::fmt;

/// The type of an IR value.
///
/// Integers carry no signedness: operations say how they interpret their
/// operands (`UDiv` vs `SDiv`, `ULt` vs `SLt`). `Bool` is the result of
/// comparisons and the condition of `select`, branches and traps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Type {
    Bool,
    I8,
    I16,
    I32,
    I64,
    I128,
}

impl Type {
    /// Width in bits (1 for `Bool`).
    pub const fn bits(self) -> u32 {
        match self {
            Type::Bool => 1,
            Type::I8 => 8,
            Type::I16 => 16,
            Type::I32 => 32,
            Type::I64 => 64,
            Type::I128 => 128,
        }
    }

    /// Size in bytes when stored in a register or in memory. `None` for
    /// `Bool`, which has no memory representation.
    pub const fn bytes(self) -> Option<u8> {
        match self {
            Type::Bool => None,
            Type::I8 => Some(1),
            Type::I16 => Some(2),
            Type::I32 => Some(4),
            Type::I64 => Some(8),
            Type::I128 => Some(16),
        }
    }

    /// `true` for the integer types (everything but `Bool`).
    pub const fn is_int(self) -> bool {
        !matches!(self, Type::Bool)
    }

    /// The integer type of `bytes` bytes, if there is one.
    pub const fn int_of_bytes(bytes: u8) -> Option<Type> {
        match bytes {
            1 => Some(Type::I8),
            2 => Some(Type::I16),
            4 => Some(Type::I32),
            8 => Some(Type::I64),
            16 => Some(Type::I128),
            _ => None,
        }
    }

    /// The mask of the bits a value of this type uses.
    pub const fn mask(self) -> u128 {
        match self.bits() {
            128 => u128::MAX,
            n => (1 << n) - 1,
        }
    }

    /// The type's name in the text format.
    pub const fn name(self) -> &'static str {
        match self {
            Type::Bool => "bool",
            Type::I8 => "i8",
            Type::I16 => "i16",
            Type::I32 => "i32",
            Type::I64 => "i64",
            Type::I128 => "i128",
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
