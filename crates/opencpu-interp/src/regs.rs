//! Guest register storage.

use alloc::vec::Vec;

use opencpu_ir::{RegId, RegInfo, Type};

/// The guest's registers, laid out one after another in the order of the
/// guest's [`RegInfo`] table, each in little-endian byte order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegFile {
    table: &'static [RegInfo],
    offsets: Vec<usize>,
    bytes: Vec<u8>,
}

impl RegFile {
    /// All registers zero.
    pub fn new(table: &'static [RegInfo]) -> RegFile {
        let mut offsets = Vec::with_capacity(table.len());
        let mut total = 0;
        for info in table {
            offsets.push(total);
            total += usize::from(info.size);
        }
        RegFile {
            table,
            offsets,
            bytes: alloc::vec![0; total],
        }
    }

    /// `true` if this register file was made for `table`.
    pub(crate) fn matches(&self, table: &[RegInfo]) -> bool {
        core::ptr::eq(self.table, table) || self.table == table
    }

    /// Reads a whole register, zero-extended to `u128`.
    pub fn get(&self, reg: RegId) -> u128 {
        let info = self.table[usize::from(reg.0)];
        let ty = Type::int_of_bytes(info.size).expect("register size is an integer type");
        self.read(reg, 0, ty)
    }

    /// Writes a whole register; bits beyond its size are ignored.
    pub fn set(&mut self, reg: RegId, value: u128) {
        let info = self.table[usize::from(reg.0)];
        let ty = Type::int_of_bytes(info.size).expect("register size is an integer type");
        self.write(reg, 0, ty, value);
    }

    /// Byte position and length of an access of `ty` at `offset` in `reg`.
    pub(crate) fn span(&self, reg: RegId, offset: u8, ty: Type) -> (usize, usize) {
        let len = usize::from(ty.bytes().expect("register access of an integer type"));
        (self.offsets[usize::from(reg.0)] + usize::from(offset), len)
    }

    pub(crate) fn read(&self, reg: RegId, offset: u8, ty: Type) -> u128 {
        let (pos, len) = self.span(reg, offset, ty);
        let mut buf = [0u8; 16];
        buf[..len].copy_from_slice(&self.bytes[pos..pos + len]);
        u128::from_le_bytes(buf)
    }

    pub(crate) fn write(&mut self, reg: RegId, offset: u8, ty: Type, value: u128) {
        let (pos, len) = self.span(reg, offset, ty);
        self.bytes[pos..pos + len].copy_from_slice(&value.to_le_bytes()[..len]);
    }

    /// The raw register bytes, for snapshots.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Sets every register from raw bytes laid out as [`RegFile::bytes`]
    /// (a snapshot, or registers a compiled block left in memory).
    ///
    /// # Panics
    ///
    /// If `bytes` is not exactly as long as the register file.
    pub fn set_bytes(&mut self, bytes: &[u8]) {
        self.bytes.copy_from_slice(bytes);
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}
