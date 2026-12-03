//! Guest address space: 4 KiB pages mapped on demand.

use std::collections::BTreeMap;

use opencpu_interp::{Memory, MemoryFault};

/// Page size of the guest, in bytes.
pub const PAGE_SIZE: u64 = 4096;

/// Rounds `x` down to a page boundary.
pub const fn page_floor(x: u64) -> u64 {
    x & !(PAGE_SIZE - 1)
}

/// Rounds `x` up to a page boundary, or `None` on overflow.
pub const fn page_ceil(x: u64) -> Option<u64> {
    match x.checked_add(PAGE_SIZE - 1) {
        Some(v) => Some(page_floor(v)),
        None => None,
    }
}

/// A sparse guest address space. Only mapped pages exist; touching anything
/// else faults, like a segmentation fault on real hardware.
///
/// Every mapped page is readable, writable and executable for now: page
/// permissions come with `mprotect` support.
#[derive(Clone, Debug, Default)]
pub struct GuestMemory {
    pages: BTreeMap<u64, Box<[u8; PAGE_SIZE as usize]>>,
}

impl GuestMemory {
    pub fn new() -> GuestMemory {
        GuestMemory::default()
    }

    /// Maps zeroed pages over `[start, start + len)` (rounded out to pages).
    /// Pages already mapped keep their contents.
    pub fn map(&mut self, start: u64, len: u64) {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return;
        };
        let mut page = page_floor(start);
        while page < end {
            self.pages
                .entry(page)
                .or_insert_with(|| Box::new([0; PAGE_SIZE as usize]));
            page += PAGE_SIZE;
        }
    }

    /// Unmaps the pages over `[start, start + len)` (rounded out to pages).
    pub fn unmap(&mut self, start: u64, len: u64) {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return;
        };
        let keys: Vec<u64> = self
            .pages
            .range(page_floor(start)..end)
            .map(|(k, _)| *k)
            .collect();
        for k in keys {
            self.pages.remove(&k);
        }
    }

    /// `true` if every page of `[start, start + len)` is unmapped.
    pub fn is_free(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return false;
        };
        self.pages.range(page_floor(start)..end).next().is_none()
    }

    /// Number of mapped pages.
    pub fn mapped_pages(&self) -> usize {
        self.pages.len()
    }

    /// Reads a little-endian 16-bit parcel, for instruction fetch.
    pub fn fetch_u16(&self, addr: u64) -> Option<u16> {
        let mut buf = [0u8; 2];
        self.copy_out(addr, &mut buf).ok()?;
        Some(u16::from_le_bytes(buf))
    }

    /// Reads a NUL-terminated string of at most `max` bytes (without the NUL).
    pub fn read_cstr(&self, addr: u64, max: usize) -> Result<Vec<u8>, MemoryFault> {
        let mut out = Vec::new();
        let mut byte = [0u8];
        for i in 0..max as u64 {
            self.copy_out(addr.wrapping_add(i), &mut byte)?;
            if byte[0] == 0 {
                return Ok(out);
            }
            out.push(byte[0]);
        }
        Err(MemoryFault)
    }

    fn copy_out(&self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryFault> {
        let mut done = 0;
        while done < buf.len() {
            let a = addr.checked_add(done as u64).ok_or(MemoryFault)?;
            let page = self.pages.get(&page_floor(a)).ok_or(MemoryFault)?;
            let off = (a - page_floor(a)) as usize;
            let n = (buf.len() - done).min(PAGE_SIZE as usize - off);
            buf[done..done + n].copy_from_slice(&page[off..off + n]);
            done += n;
        }
        Ok(())
    }

    fn copy_in(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault> {
        // Check first, so that a faulting write has no effect.
        let last = addr
            .checked_add(data.len().saturating_sub(1) as u64)
            .ok_or(MemoryFault)?;
        let mut page = page_floor(addr);
        while page <= last {
            if !self.pages.contains_key(&page) {
                return Err(MemoryFault);
            }
            page += PAGE_SIZE;
        }
        let mut done = 0;
        while done < data.len() {
            let a = addr + done as u64;
            let page = self.pages.get_mut(&page_floor(a)).expect("checked above");
            let off = (a - page_floor(a)) as usize;
            let n = (data.len() - done).min(PAGE_SIZE as usize - off);
            page[off..off + n].copy_from_slice(&data[done..done + n]);
            done += n;
        }
        Ok(())
    }
}

impl Memory for GuestMemory {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryFault> {
        self.copy_out(addr, buf)
    }

    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault> {
        self.copy_in(addr, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accesses_across_pages_and_faults() {
        let mut m = GuestMemory::new();
        m.map(0x1ff0, 0x20); // pages 0x1000 and 0x2000
        assert_eq!(m.mapped_pages(), 2);
        m.write(0x1ffe, &[1, 2, 3, 4]).unwrap();
        let mut buf = [0u8; 4];
        m.read(0x1ffe, &mut buf).unwrap();
        assert_eq!(buf, [1, 2, 3, 4]);
        // Straddling into an unmapped page faults and writes nothing.
        assert_eq!(m.write(0x2ffe, &[9, 9, 9, 9]), Err(MemoryFault));
        m.read(0x2ffe, &mut buf[..2]).unwrap();
        assert_eq!(buf[..2], [0, 0]);
        m.unmap(0x1000, 1);
        assert_eq!(m.read(0x1ffe, &mut buf), Err(MemoryFault));
        assert!(m.is_free(0x1000, 0x1000));
    }

    #[test]
    fn strings() {
        let mut m = GuestMemory::new();
        m.map(0, 4096);
        m.write(10, b"hi\0").unwrap();
        assert_eq!(m.read_cstr(10, 100).unwrap(), b"hi");
        assert_eq!(m.read_cstr(10, 2), Err(MemoryFault));
    }
}
