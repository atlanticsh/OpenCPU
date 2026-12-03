//! Guest memory.

use alloc::vec::Vec;

use opencpu_ir::{Endian, MemFlags, Type};

/// A guest memory access could not be performed (unmapped address,
/// protection).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryFault;

/// Guest memory, addressed by guest address.
///
/// An access either completes entirely or faults without effect.
pub trait Memory {
    /// Fills `buf` with the bytes at `addr`.
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryFault>;
    /// Writes `data` at `addr`.
    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault>;

    /// Reads a little-endian value of `size` bytes (1 to 8), zero-extended.
    /// Implementations can override it with a faster path than [`read`](Memory::read).
    fn load(&mut self, addr: u64, size: usize) -> Result<u64, MemoryFault> {
        let mut buf = [0u8; 8];
        self.read(addr, &mut buf[..size])?;
        Ok(u64::from_le_bytes(buf))
    }

    /// Writes the low `size` bytes (1 to 8) of `value`, little-endian.
    fn store(&mut self, addr: u64, size: usize, value: u64) -> Result<(), MemoryFault> {
        self.write(addr, &value.to_le_bytes()[..size])
    }
}

/// One contiguous, readable and writable region of guest memory starting at
/// `base`. Accesses outside it fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatMemory {
    base: u64,
    bytes: Vec<u8>,
}

impl FlatMemory {
    /// `size` zeroed bytes starting at guest address `base`.
    pub fn new(base: u64, size: usize) -> FlatMemory {
        FlatMemory {
            base,
            bytes: alloc::vec![0; size],
        }
    }

    pub fn base(&self) -> u64 {
        self.base
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.bytes
    }

    fn range(&self, addr: u64, len: usize) -> Result<core::ops::Range<usize>, MemoryFault> {
        let start = usize::try_from(addr.wrapping_sub(self.base)).map_err(|_| MemoryFault)?;
        let end = start.checked_add(len).ok_or(MemoryFault)?;
        if addr < self.base || end > self.bytes.len() {
            return Err(MemoryFault);
        }
        Ok(start..end)
    }

    /// Reads a little-endian 16-bit parcel, for instruction fetch.
    pub fn fetch_u16(&self, addr: u64) -> Option<u16> {
        let r = self.range(addr, 2).ok()?;
        Some(u16::from_le_bytes([
            self.bytes[r.start],
            self.bytes[r.start + 1],
        ]))
    }
}

impl Memory for FlatMemory {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryFault> {
        let r = self.range(addr, buf.len())?;
        buf.copy_from_slice(&self.bytes[r]);
        Ok(())
    }

    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault> {
        let r = self.range(addr, data.len())?;
        self.bytes[r].copy_from_slice(data);
        Ok(())
    }
}

pub(crate) fn load(
    mem: &mut dyn Memory,
    addr: u64,
    ty: Type,
    flags: MemFlags,
) -> Result<u128, MemoryFault> {
    let len = usize::from(ty.bytes().expect("load of an integer type"));
    if len <= 8 {
        let x = mem.load(addr, len)?;
        return Ok(u128::from(if flags.endian == Endian::Big {
            x.swap_bytes() >> (64 - 8 * len)
        } else {
            x
        }));
    }
    let mut buf = [0u8; 16];
    mem.read(addr, &mut buf[..len])?;
    if flags.endian == Endian::Big {
        buf[..len].reverse();
    }
    Ok(u128::from_le_bytes(buf))
}

pub(crate) fn store(
    mem: &mut dyn Memory,
    addr: u64,
    ty: Type,
    value: u128,
    flags: MemFlags,
) -> Result<(), MemoryFault> {
    let len = usize::from(ty.bytes().expect("store of an integer type"));
    if len <= 8 {
        let x = value as u64;
        let x = if flags.endian == Endian::Big {
            x.swap_bytes() >> (64 - 8 * len)
        } else {
            x
        };
        return mem.store(addr, len, x);
    }
    let mut buf = value.to_le_bytes();
    if flags.endian == Endian::Big {
        buf[..len].reverse();
    }
    mem.write(addr, &buf[..len])
}
