//! Guest address space.
//!
//! The address space is a set of **areas** (Linux's VMAs): ranges of pages
//! with permissions, created by the ELF loader, `mmap` and `brk`. An area
//! only reserves addresses: each 4 KiB page gets memory the first time it
//! is touched, zeroed or copied from the file the area maps. A program can
//! therefore reserve gigabytes (Go and Java do) and pay only for what it
//! uses.
//!
//! Pages live in an arena of frames, found through a hash table from page
//! number to frame and, on the fast path, through a small software TLB.
//! Private pages are reference-counted and copied on the first write after
//! a `fork` (copy-on-write); shared pages (`MAP_SHARED`) stay shared
//! between the processes that inherit them.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::rc::Rc;

use opencpu_interp::{Memory, MemoryFault};

use crate::fs::Ino;
use crate::hash::U64Map;

/// Page size of the guest, in bytes.
pub const PAGE_SIZE: u64 = 4096;
const PAGE: usize = PAGE_SIZE as usize;
const PAGE_SHIFT: u32 = 12;

type Page = [u8; PAGE];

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

/// Page permissions: `PROT_READ`, `PROT_WRITE` and `PROT_EXEC` bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prot(pub u8);

impl Prot {
    pub const READ: u8 = 1;
    pub const WRITE: u8 = 2;
    pub const EXEC: u8 = 4;
    pub const RW: Prot = Prot(Prot::READ | Prot::WRITE);
    pub const RX: Prot = Prot(Prot::READ | Prot::EXEC);

    /// The accesses the page allows: writable pages are readable too, as
    /// on RISC-V Linux.
    const fn effective(self) -> u8 {
        let p = self.0 & 7;
        if p & Prot::WRITE != 0 {
            p | Prot::READ
        } else {
            p
        }
    }
}

/// What fills an area's pages the first time they are touched.
#[derive(Clone, Debug)]
pub(crate) enum Backing {
    /// Zeroed pages.
    Anonymous,
    /// A file's bytes, from `offset` at the area's start. Bytes past the end
    /// of the file read as zero.
    File {
        ino: Ino,
        data: Rc<Vec<u8>>,
        offset: u64,
    },
}

/// A range of pages with the same permissions and backing.
#[derive(Clone, Debug)]
pub(crate) struct Area {
    pub end: u64,
    pub prot: Prot,
    /// `MAP_SHARED`: writes reach the file, and children share the pages.
    pub shared: bool,
    pub backing: Backing,
    /// Name in `/proc/self/maps`: a path, `[heap]`, `[stack]` or nothing.
    pub name: Rc<[u8]>,
}

impl Area {
    /// The part of this area (which starts at `start`) from `at` on.
    fn tail(&self, start: u64, at: u64) -> Area {
        let mut tail = self.clone();
        if let Backing::File { offset, .. } = &mut tail.backing {
            *offset += at - start;
        }
        tail
    }

    /// `true` if `next`, starting where this area ends, continues it.
    fn continued_by(&self, start: u64, next: &Area) -> bool {
        self.prot == next.prot
            && self.shared == next.shared
            && self.name == next.name
            && match (&self.backing, &next.backing) {
                (Backing::Anonymous, Backing::Anonymous) => true,
                (
                    Backing::File {
                        data: a,
                        offset: oa,
                        ..
                    },
                    Backing::File {
                        data: b,
                        offset: ob,
                        ..
                    },
                ) => Rc::ptr_eq(a, b) && oa + (self.end - start) == *ob,
                _ => false,
            }
    }

    /// The first contents of the page at `page` (an address in the area).
    fn fill(&self, start: u64, page: u64) -> Page {
        let mut bytes = [0u8; PAGE];
        if let Backing::File { data, offset, .. } = &self.backing {
            let from = offset.saturating_add(page - start);
            if let Ok(from) = usize::try_from(from)
                && from < data.len()
            {
                let n = (data.len() - from).min(PAGE);
                bytes[..n].copy_from_slice(&data[from..from + n]);
            }
        }
        bytes
    }
}

/// A shared page's contents to write back to its file.
#[derive(Clone, Debug)]
pub(crate) struct Writeback {
    pub ino: Ino,
    pub offset: u64,
    pub data: Box<Page>,
}

#[derive(Clone, Debug)]
enum Frame {
    /// Copied on the first write while another address space holds it.
    Private(Rc<Page>),
    Shared(Rc<RefCell<Page>>),
}

const TLB_SIZE: usize = 256;

#[derive(Clone, Copy, Debug)]
struct TlbEntry {
    /// Page number, or `u64::MAX` for an empty entry.
    vpn: u64,
    slot: u32,
    /// Allowed accesses ([`Prot::effective`]).
    prot: u8,
}

const EMPTY: TlbEntry = TlbEntry {
    vpn: u64::MAX,
    slot: 0,
    prot: 0,
};

/// A guest address space. Cloning it (for `fork`) shares the pages, which
/// are copied when either side writes to a private one.
#[derive(Clone, Debug)]
pub struct GuestMemory {
    areas: BTreeMap<u64, Area>,
    /// Page number to frame slot, for pages touched at least once.
    table: U64Map<u32>,
    frames: Vec<Option<Frame>>,
    free: Vec<u32>,
    tlb: Box<[TlbEntry; TLB_SIZE]>,
    /// Pages that translated blocks were read from. Writes to them take the
    /// slow path, which moves the page to `dirty_code`.
    code: U64Map<()>,
    /// Code pages written since they were translated: their blocks are
    /// stale once the guest synchronizes its instruction cache.
    dirty_code: Vec<u64>,
}

impl Default for GuestMemory {
    fn default() -> GuestMemory {
        GuestMemory {
            areas: BTreeMap::new(),
            table: U64Map::default(),
            frames: Vec::new(),
            free: Vec::new(),
            tlb: Box::new([EMPTY; TLB_SIZE]),
            code: U64Map::default(),
            dirty_code: Vec::new(),
        }
    }
}

/// Access kinds, as [`Prot`] bits; `ANY` ignores permissions (the loader
/// writing read-only segments).
const READ: u8 = Prot::READ;
const WRITE: u8 = Prot::WRITE;
const EXEC: u8 = Prot::EXEC;
const ANY: u8 = 0;

impl GuestMemory {
    pub fn new() -> GuestMemory {
        GuestMemory::default()
    }

    // ---- Areas ----------------------------------------------------------

    /// Maps anonymous, readable and writable memory over `[start, start +
    /// len)` (rounded out to pages), replacing what was there.
    pub fn map(&mut self, start: u64, len: u64) {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return;
        };
        let start = page_floor(start);
        self.map_area(
            start,
            end,
            Prot::RW,
            false,
            Backing::Anonymous,
            Rc::from(&b""[..]),
        );
    }

    /// Creates an area over `[start, end)` (page-aligned), replacing what
    /// was there. Returns the shared file pages that were dropped, to write
    /// back.
    pub(crate) fn map_area(
        &mut self,
        start: u64,
        end: u64,
        prot: Prot,
        shared: bool,
        backing: Backing,
        name: Rc<[u8]>,
    ) -> Vec<Writeback> {
        let writebacks = self.remove(start, end);
        self.areas.insert(
            start,
            Area {
                end,
                prot,
                shared,
                backing,
                name,
            },
        );
        self.merge_around(start);
        writebacks
    }

    /// Removes the areas over `[start, start + len)` (rounded out to pages).
    /// Returns the shared file pages to write back.
    pub(crate) fn unmap(&mut self, start: u64, len: u64) -> Vec<Writeback> {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return Vec::new();
        };
        self.remove(page_floor(start), end)
    }

    /// `true` if no area overlaps `[start, start + len)`.
    pub fn is_free(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return false;
        };
        let start = page_floor(start);
        self.areas
            .range(..end)
            .next_back()
            .is_none_or(|(_, a)| a.end <= start)
    }

    /// The highest free, page-aligned range of `len` bytes within `[floor,
    /// below)`.
    pub(crate) fn find_free(&self, len: u64, floor: u64, below: u64) -> Option<u64> {
        let mut top = below;
        for (&start, area) in self.areas.range(..below).rev() {
            if area.end < top && top - area.end >= len && top - len >= floor {
                return Some(top - len);
            }
            top = top.min(start);
            if top < floor.saturating_add(len) {
                return None;
            }
        }
        (top >= floor.saturating_add(len)).then(|| top - len)
    }

    /// Changes the permissions of `[start, start + len)`. Fails if part of
    /// the range is not mapped (`ENOMEM`), leaving it unchanged.
    pub(crate) fn protect(&mut self, start: u64, len: u64, prot: Prot) -> Result<(), ()> {
        let end = start.checked_add(len).and_then(page_ceil).ok_or(())?;
        if !self.covered(start, end) {
            return Err(());
        }
        self.split(start);
        self.split(end);
        for (_, area) in self.areas.range_mut(start..end) {
            area.prot = prot;
        }
        self.merge_around(end);
        self.merge_around(start);
        self.flush_tlb();
        Ok(())
    }

    /// `mremap`: resizes the mapping at `[old, old + old_len)`, which must
    /// lie in one area, moving it (with its pages) as `mode` allows.
    pub(crate) fn remap(
        &mut self,
        old: u64,
        old_len: u64,
        new_len: u64,
        mode: Remap,
    ) -> Result<(u64, Vec<Writeback>), MremapError> {
        let old_end = old.checked_add(old_len).ok_or(MremapError::Fault)?;
        let (&area_start, area) = self
            .areas
            .range(..=old)
            .next_back()
            .filter(|(_, a)| a.end >= old_end && old < a.end)
            .ok_or(MremapError::Fault)?;
        let area = area.clone();
        let mut writebacks = Vec::new();
        let new = match mode {
            Remap::Fixed(new) => {
                let new_end = new.checked_add(new_len).ok_or(MremapError::Invalid)?;
                if new < old_end && old < new_end {
                    return Err(MremapError::Invalid);
                }
                writebacks = self.remove(new, new_end);
                new
            }
            _ if new_len <= old_len => {
                let wb = self.remove(old + new_len, old_end);
                return Ok((old, wb));
            }
            _ if area.end == old_end && self.is_free(old_end, new_len - old_len) => {
                let tail = area.tail(area_start, old_end);
                self.areas.insert(
                    old_end,
                    Area {
                        end: old + new_len,
                        ..tail
                    },
                );
                self.merge_around(old_end);
                return Ok((old, Vec::new()));
            }
            Remap::InPlace => return Err(MremapError::NoMemory),
            Remap::MayMove { floor, below } => self
                .find_free(new_len, floor, below)
                .ok_or(MremapError::NoMemory)?,
        };
        // A shrinking move keeps only the first `new_len` bytes.
        let kept = old_len.min(new_len);
        if kept < old_len {
            writebacks.extend(self.remove(old + kept, old_end));
        }
        let old_end = old + kept;
        // Move the pages, then the area.
        for i in 0..kept >> PAGE_SHIFT {
            if let Some(slot) = self.table.remove(&((old >> PAGE_SHIFT) + i)) {
                self.table.insert((new >> PAGE_SHIFT) + i, slot);
            }
        }
        let moved = area.tail(area_start, old);
        writebacks.extend(self.remove(old, old_end));
        self.areas.insert(
            new,
            Area {
                end: new + new_len,
                ..moved
            },
        );
        self.merge_around(new);
        Ok((new, writebacks))
    }

    /// `madvise(MADV_DONTNEED)`: forgets the private pages of the range,
    /// which read as new (zero, or the file's bytes) when touched again.
    /// Shared pages keep their contents.
    pub(crate) fn discard(&mut self, start: u64, len: u64) {
        let Some(end) = start.checked_add(len).and_then(page_ceil) else {
            return;
        };
        let start = page_floor(start);
        let private: Vec<(u64, u64)> = self
            .areas_in(start, end)
            .filter(|(_, _, a)| !a.shared)
            .map(|(s, e, _)| (s, e))
            .collect();
        for (s, e) in private {
            self.drop_pages(s, e);
        }
        self.flush_tlb();
    }

    /// The shared file pages of `[start, start + len)`, to write back
    /// (`msync`), or of the whole address space with `None`.
    pub(crate) fn dirty_shared(&self, range: Option<(u64, u64)>) -> Vec<Writeback> {
        let (start, end) = range.unwrap_or((0, u64::MAX));
        let mut out = Vec::new();
        for (s, e, area) in self.areas_in(start, end) {
            self.collect_writebacks(s, e, area_start(self, s), area, &mut out);
        }
        out
    }

    /// The text of `/proc/self/maps`.
    pub(crate) fn maps(&self) -> Vec<u8> {
        let mut out = String::new();
        for (&start, area) in &self.areas {
            let p = area.prot.0;
            let flag = |bit, c| if p & bit != 0 { c } else { '-' };
            let (offset, ino) = match &area.backing {
                Backing::File { offset, ino, .. } => (*offset, *ino),
                Backing::Anonymous => (0, 0),
            };
            let line = format!(
                "{start:08x}-{:08x} {}{}{}{} {offset:08x} 00:00 {ino}",
                area.end,
                flag(Prot::READ, 'r'),
                flag(Prot::WRITE, 'w'),
                flag(Prot::EXEC, 'x'),
                if area.shared { 's' } else { 'p' },
            );
            out.push_str(&line);
            if !area.name.is_empty() {
                // Linux pads the line to 73 columns, then adds a space.
                let _ = write!(
                    out,
                    "{:width$}",
                    "",
                    width = 73usize.saturating_sub(line.len()) + 1
                );
                out.push_str(&String::from_utf8_lossy(&area.name));
            }
            out.push('\n');
        }
        out.into_bytes()
    }

    /// `true` if part of `[start, start + len)` is executable (cached
    /// translations of it must go when it changes).
    pub(crate) fn has_exec(&self, start: u64, len: u64) -> bool {
        let end = start
            .checked_add(len)
            .and_then(page_ceil)
            .unwrap_or(u64::MAX);
        self.areas_in(page_floor(start), end)
            .any(|(_, _, a)| a.prot.0 & Prot::EXEC != 0)
    }

    /// `true` if areas cover all of `[start, end)` without holes.
    pub(crate) fn is_covered(&self, start: u64, end: u64) -> bool {
        self.covered(start, end)
    }

    /// Number of pages that have memory (touched at least once).
    pub fn mapped_pages(&self) -> usize {
        self.table.len()
    }

    /// Bytes of address space the areas reserve, touched or not.
    pub fn reserved_bytes(&self) -> u64 {
        self.areas.iter().map(|(&start, a)| a.end - start).sum()
    }

    /// The areas overlapping `[start, end)`, clipped to it, as `(start,
    /// end, area)`.
    fn areas_in(&self, start: u64, end: u64) -> impl Iterator<Item = (u64, u64, &Area)> {
        let first = self
            .areas
            .range(..=start)
            .next_back()
            .filter(|(_, a)| a.end > start)
            .map(|(&s, _)| s)
            .unwrap_or(start);
        self.areas
            .range(first..end)
            .map(move |(&s, a)| (s.max(start), a.end.min(end), a))
    }

    /// `true` if areas cover all of `[start, end)` without holes.
    fn covered(&self, start: u64, end: u64) -> bool {
        let mut at = start;
        for (s, e, _) in self.areas_in(start, end) {
            if s > at {
                return false;
            }
            at = e;
        }
        at >= end
    }

    /// Splits the area containing `at` (strictly inside it) in two.
    fn split(&mut self, at: u64) {
        let Some((&start, area)) = self.areas.range(..at).next_back() else {
            return;
        };
        if area.end <= at {
            return;
        }
        let tail = area.tail(start, at);
        self.areas.get_mut(&start).expect("found above").end = at;
        self.areas.insert(at, tail);
    }

    /// Joins the area starting at `at` with its neighbors where they
    /// continue each other.
    fn merge_around(&mut self, at: u64) {
        // With the next one.
        if let Some(area) = self.areas.get(&at)
            && let Some(next) = self.areas.get(&area.end)
            && area.continued_by(at, next)
        {
            let end = next.end;
            let next_start = area.end;
            self.areas.remove(&next_start);
            self.areas.get_mut(&at).expect("present").end = end;
        }
        // With the previous one.
        if let Some(area) = self.areas.get(&at)
            && let Some((&prev_start, prev)) = self.areas.range(..at).next_back()
            && prev.end == at
            && prev.continued_by(prev_start, area)
        {
            let end = area.end;
            self.areas.remove(&at);
            self.areas.get_mut(&prev_start).expect("present").end = end;
        }
    }

    /// Removes the areas and pages of `[start, end)`.
    fn remove(&mut self, start: u64, end: u64) -> Vec<Writeback> {
        if start >= end {
            return Vec::new();
        }
        self.split(start);
        self.split(end);
        let starts: Vec<u64> = self.areas.range(start..end).map(|(&s, _)| s).collect();
        let mut writebacks = Vec::new();
        for s in starts {
            let area = self.areas.remove(&s).expect("listed above");
            if area.shared {
                self.collect_writebacks(s, area.end, s, &area, &mut writebacks);
            }
        }
        self.drop_pages(start, end);
        self.flush_tlb();
        writebacks
    }

    /// Writebacks for the touched pages of `[start, end)` in `area` (which
    /// starts at `area_start`), if it is a shared file mapping.
    fn collect_writebacks(
        &self,
        start: u64,
        end: u64,
        area_start: u64,
        area: &Area,
        out: &mut Vec<Writeback>,
    ) {
        let Backing::File { ino, offset, .. } = &area.backing else {
            return;
        };
        if !area.shared {
            return;
        }
        let mut page = start;
        while page < end {
            if let Some(&slot) = self.table.get(&(page >> PAGE_SHIFT)) {
                out.push(Writeback {
                    ino: *ino,
                    offset: offset + (page - area_start),
                    data: Box::new(self.with_page(slot, |p| *p)),
                });
            }
            page += PAGE_SIZE;
        }
    }

    /// Frees the frames of the touched pages in `[start, end)`.
    fn drop_pages(&mut self, start: u64, end: u64) {
        let (first, last) = (start >> PAGE_SHIFT, end >> PAGE_SHIFT);
        if last - first <= self.table.len() as u64 {
            for vpn in first..last {
                if let Some(slot) = self.table.remove(&vpn) {
                    self.frames[slot as usize] = None;
                    self.free.push(slot);
                }
            }
        } else {
            let frames = &mut self.frames;
            let free = &mut self.free;
            self.table.retain(|&vpn, &mut slot| {
                let keep = vpn < first || vpn >= last;
                if !keep {
                    frames[slot as usize] = None;
                    free.push(slot);
                }
                keep
            });
        }
    }

    fn flush_tlb(&mut self) {
        self.tlb.fill(EMPTY);
    }

    // ---- Code pages -----------------------------------------------------

    /// Records that blocks were translated from pages `first..=last` (page
    /// numbers), so that writing to them is noticed.
    pub(crate) fn mark_code(&mut self, first: u64, last: u64) {
        for vpn in first..=last {
            if self.code.insert(vpn, ()).is_none() {
                let e = &mut self.tlb[vpn as usize & (TLB_SIZE - 1)];
                if e.vpn == vpn {
                    e.prot &= !WRITE;
                }
            }
        }
    }

    /// The code pages written since they were translated (page numbers),
    /// for `fence.i`, which must drop their blocks.
    pub(crate) fn take_dirty_code(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.dirty_code)
    }

    /// A write to page `vpn`: if blocks were translated from it, it is now
    /// dirty.
    fn written(&mut self, vpn: u64) {
        if self.code.remove(&vpn).is_some() {
            self.dirty_code.push(vpn);
        }
    }

    // ---- Pages ----------------------------------------------------------

    /// The frame slot of page `vpn` for an access of kind `access`.
    #[inline]
    fn slot(&mut self, vpn: u64, access: u8) -> Result<u32, MemoryFault> {
        let e = self.tlb[vpn as usize & (TLB_SIZE - 1)];
        if e.vpn == vpn && e.prot & access == access {
            return Ok(e.slot);
        }
        self.slot_slow(vpn, access)
    }

    #[inline(never)]
    fn slot_slow(&mut self, vpn: u64, access: u8) -> Result<u32, MemoryFault> {
        let addr = vpn.checked_mul(PAGE_SIZE).ok_or(MemoryFault)?;
        let (&start, area) = self
            .areas
            .range(..=addr)
            .next_back()
            .filter(|(_, a)| addr < a.end)
            .ok_or(MemoryFault)?;
        let mut prot = area.prot.effective();
        if prot & access != access {
            return Err(MemoryFault);
        }
        if access & WRITE != 0 {
            // `written`, on fields `area` does not borrow.
            if self.code.remove(&vpn).is_some() {
                self.dirty_code.push(vpn);
            }
        } else if self.code.contains_key(&vpn) {
            // Keep writes to translated code off the fast path.
            prot &= !WRITE;
        }
        let slot = match self.table.get(&vpn) {
            Some(&slot) => slot,
            None => {
                let bytes = area.fill(start, addr);
                let frame = if area.shared {
                    Frame::Shared(Rc::new(RefCell::new(bytes)))
                } else {
                    Frame::Private(Rc::new(bytes))
                };
                let slot = match self.free.pop() {
                    Some(slot) => {
                        self.frames[slot as usize] = Some(frame);
                        slot
                    }
                    None => {
                        self.frames.push(Some(frame));
                        u32::try_from(self.frames.len() - 1).map_err(|_| MemoryFault)?
                    }
                };
                self.table.insert(vpn, slot);
                slot
            }
        };
        self.tlb[vpn as usize & (TLB_SIZE - 1)] = TlbEntry { vpn, slot, prot };
        Ok(slot)
    }

    #[inline]
    fn with_page<R>(&self, slot: u32, f: impl FnOnce(&Page) -> R) -> R {
        match self.frames[slot as usize].as_ref().expect("live slot") {
            Frame::Private(page) => f(page),
            Frame::Shared(page) => f(&page.borrow()),
        }
    }

    #[inline]
    fn with_page_mut<R>(&mut self, slot: u32, f: impl FnOnce(&mut Page) -> R) -> R {
        match self.frames[slot as usize].as_mut().expect("live slot") {
            Frame::Private(page) => f(Rc::make_mut(page)),
            Frame::Shared(page) => f(&mut page.borrow_mut()),
        }
    }

    fn copy_out(&mut self, addr: u64, buf: &mut [u8], access: u8) -> Result<(), MemoryFault> {
        let mut done = 0;
        while done < buf.len() {
            let a = addr.checked_add(done as u64).ok_or(MemoryFault)?;
            let slot = self.slot(a >> PAGE_SHIFT, access)?;
            let off = (a & (PAGE_SIZE - 1)) as usize;
            let n = (buf.len() - done).min(PAGE - off);
            self.with_page(slot, |p| {
                buf[done..done + n].copy_from_slice(&p[off..off + n])
            });
            done += n;
        }
        Ok(())
    }

    fn copy_in(&mut self, addr: u64, data: &[u8], access: u8) -> Result<(), MemoryFault> {
        if data.is_empty() {
            return Ok(());
        }
        // Check every page first, so that a faulting write has no effect.
        let last = addr.checked_add(data.len() as u64 - 1).ok_or(MemoryFault)?;
        for vpn in addr >> PAGE_SHIFT..=last >> PAGE_SHIFT {
            self.slot(vpn, access)?;
            if access == ANY {
                // The loader's writes skip the permission checks, and with
                // them the slow path that notices writes to code.
                self.written(vpn);
            }
        }
        let mut done = 0;
        while done < data.len() {
            let a = addr + done as u64;
            let slot = self.slot(a >> PAGE_SHIFT, access)?;
            let off = (a & (PAGE_SIZE - 1)) as usize;
            let n = (data.len() - done).min(PAGE - off);
            self.with_page_mut(slot, |p| {
                p[off..off + n].copy_from_slice(&data[done..done + n])
            });
            done += n;
        }
        Ok(())
    }

    /// Writes `data` at `addr` whatever the page permissions (the loader
    /// filling read-only segments). The pages must be in an area.
    pub(crate) fn poke(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault> {
        self.copy_in(addr, data, ANY)
    }

    /// Runs `f` on page `vpn` without changing the address space: an
    /// untouched page is filled in a temporary copy. For reads from `&self`
    /// (system call arguments, instruction fetch).
    fn view_page<R>(
        &self,
        vpn: u64,
        access: u8,
        f: impl FnOnce(&Page) -> R,
    ) -> Result<R, MemoryFault> {
        let e = self.tlb[vpn as usize & (TLB_SIZE - 1)];
        if e.vpn == vpn && e.prot & access == access {
            return Ok(self.with_page(e.slot, f));
        }
        let addr = vpn.checked_mul(PAGE_SIZE).ok_or(MemoryFault)?;
        let (&start, area) = self
            .areas
            .range(..=addr)
            .next_back()
            .filter(|(_, a)| addr < a.end)
            .ok_or(MemoryFault)?;
        if area.prot.effective() & access != access {
            return Err(MemoryFault);
        }
        Ok(match self.table.get(&vpn) {
            Some(&slot) => self.with_page(slot, f),
            None => f(&area.fill(start, addr)),
        })
    }

    /// Reads a little-endian 16-bit instruction parcel from executable
    /// memory.
    pub fn fetch_u16(&self, addr: u64) -> Option<u16> {
        let off = (addr & (PAGE_SIZE - 1)) as usize;
        if off < PAGE - 1 {
            return self
                .view_page(addr >> PAGE_SHIFT, EXEC, |p| {
                    u16::from_le_bytes([p[off], p[off + 1]])
                })
                .ok();
        }
        let lo = self.view_page(addr >> PAGE_SHIFT, EXEC, |p| p[off]).ok()?;
        let hi = self
            .view_page((addr >> PAGE_SHIFT) + 1, EXEC, |p| p[0])
            .ok()?;
        Some(u16::from_le_bytes([lo, hi]))
    }

    /// Reads a NUL-terminated string of at most `max` bytes (without the NUL).
    pub fn read_cstr(&self, addr: u64, max: usize) -> Result<Vec<u8>, MemoryFault> {
        let mut out = Vec::new();
        let mut a = addr;
        while out.len() < max {
            let off = (a & (PAGE_SIZE - 1)) as usize;
            let n = (PAGE - off).min(max - out.len());
            let nul = self.view_page(a >> PAGE_SHIFT, READ, |p| {
                let chunk = &p[off..off + n];
                match chunk.iter().position(|&c| c == 0) {
                    Some(i) => {
                        out.extend_from_slice(&chunk[..i]);
                        true
                    }
                    None => {
                        out.extend_from_slice(chunk);
                        false
                    }
                }
            })?;
            if nul {
                return Ok(out);
            }
            a = a.checked_add(n as u64).ok_or(MemoryFault)?;
        }
        Err(MemoryFault)
    }
}

/// The start of the area containing `addr`.
fn area_start(mem: &GuestMemory, addr: u64) -> u64 {
    mem.areas
        .range(..=addr)
        .next_back()
        .map_or(addr, |(&s, _)| s)
}

/// Where `mremap` may put the mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Remap {
    /// Only resize in place.
    InPlace,
    /// Move it if needed, to the highest free range in `[floor, below)`.
    MayMove { floor: u64, below: u64 },
    /// Move it to this address, replacing what is there.
    Fixed(u64),
}

/// Why `mremap` failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MremapError {
    /// The old range is not one mapping (`EFAULT`).
    Fault,
    /// No room (`ENOMEM`).
    NoMemory,
    /// The new range overlaps the old one (`EINVAL`).
    Invalid,
}

impl Memory for GuestMemory {
    fn read(&mut self, addr: u64, buf: &mut [u8]) -> Result<(), MemoryFault> {
        self.copy_out(addr, buf, READ)
    }

    fn write(&mut self, addr: u64, data: &[u8]) -> Result<(), MemoryFault> {
        self.copy_in(addr, data, WRITE)
    }

    #[inline]
    fn load(&mut self, addr: u64, size: usize) -> Result<u64, MemoryFault> {
        let off = (addr & (PAGE_SIZE - 1)) as usize;
        if off + size <= PAGE {
            let slot = self.slot(addr >> PAGE_SHIFT, READ)?;
            return Ok(self.with_page(slot, |p| {
                let mut b = [0u8; 8];
                b[..size].copy_from_slice(&p[off..off + size]);
                u64::from_le_bytes(b)
            }));
        }
        let mut b = [0u8; 8];
        self.copy_out(addr, &mut b[..size], READ)?;
        Ok(u64::from_le_bytes(b))
    }

    #[inline]
    fn store(&mut self, addr: u64, size: usize, value: u64) -> Result<(), MemoryFault> {
        let off = (addr & (PAGE_SIZE - 1)) as usize;
        if off + size <= PAGE {
            let slot = self.slot(addr >> PAGE_SHIFT, WRITE)?;
            self.with_page_mut(slot, |p| {
                p[off..off + size].copy_from_slice(&value.to_le_bytes()[..size]);
            });
            return Ok(());
        }
        self.copy_in(addr, &value.to_le_bytes()[..size], WRITE)
    }
}

// ---- Snapshots ----------------------------------------------------------

use crate::snapshot::{Kind, Reader, Result as SnapResult, Writer};

/// A page's contents: one byte for a page of zeros, else its bytes.
fn save_page(w: &mut Writer, page: &Page) {
    if page.iter().all(|&b| b == 0) {
        w.u8(0);
    } else {
        w.u8(1);
        w.buf.extend_from_slice(page);
    }
}

fn load_page(r: &mut Reader) -> SnapResult<Page> {
    Ok(if r.bool()? {
        r.array::<PAGE>()?
    } else {
        [0; PAGE]
    })
}

/// A file's contents, shared by every mapping and file that holds them.
pub(crate) fn save_blob(w: &mut Writer, data: &Rc<Vec<u8>>) -> SnapResult<()> {
    let unchanged = w.unchanged.get(&(Rc::as_ptr(data) as usize)).copied();
    w.shared(Kind::Blob, data, |w, d| {
        match unchanged {
            // A file of the image, as read: by number.
            Some((entry, _)) => {
                w.u8(1);
                w.u32(entry);
            }
            None => {
                w.u8(0);
                w.bytes(d);
            }
        }
        Ok(())
    })
}

pub(crate) fn load_blob(r: &mut Reader) -> SnapResult<Rc<Vec<u8>>> {
    r.shared(Kind::Blob, |r| match r.u8()? {
        0 => Ok(Rc::new(r.bytes()?)),
        1 => {
            let entry = r.u32()?;
            r.image_entry(entry)
        }
        _ => Err(crate::snapshot::SnapshotError::Format("bad blob".into())),
    })
}

impl GuestMemory {
    /// The file contents mapped in this address space.
    pub(crate) fn mapped_files(&self) -> impl Iterator<Item = &Rc<Vec<u8>>> {
        self.areas.values().filter_map(|a| match &a.backing {
            Backing::File { data, .. } => Some(data),
            Backing::Anonymous => None,
        })
    }

    /// Writes the areas and the pages touched so far; pages shared with
    /// other address spaces stay shared.
    pub(crate) fn save(&self, w: &mut Writer) -> SnapResult<()> {
        w.usize(self.areas.len());
        for (&start, a) in &self.areas {
            w.u64(start);
            w.u64(a.end);
            w.u8(a.prot.0);
            w.bool(a.shared);
            match &a.backing {
                Backing::Anonymous => w.u8(0),
                Backing::File { ino, data, offset } => {
                    w.u8(1);
                    w.usize(*ino);
                    save_blob(w, data)?;
                    w.u64(*offset);
                }
            }
            w.bytes(&a.name);
        }
        let mut pages: Vec<(u64, u32)> = self.table.iter().map(|(&v, &s)| (v, s)).collect();
        pages.sort_unstable();
        w.usize(pages.len());
        for (vpn, slot) in pages {
            w.u64(vpn);
            match self.frames[slot as usize].as_ref().expect("mapped page") {
                Frame::Private(page) => {
                    w.u8(0);
                    w.shared(Kind::Page, page, |w, p| {
                        save_page(w, p);
                        Ok(())
                    })?;
                }
                Frame::Shared(page) => {
                    w.u8(1);
                    w.shared(Kind::SharedPage, page, |w, p| {
                        save_page(w, &p.borrow());
                        Ok(())
                    })?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<GuestMemory> {
        let mut mem = GuestMemory::new();
        for _ in 0..r.len()? {
            let start = r.u64()?;
            let end = r.u64()?;
            let prot = Prot(r.u8()?);
            let shared = r.bool()?;
            let backing = match r.u8()? {
                0 => Backing::Anonymous,
                1 => Backing::File {
                    ino: r.usize()?,
                    data: load_blob(r)?,
                    offset: r.u64()?,
                },
                _ => {
                    return Err(crate::snapshot::SnapshotError::Format(
                        "bad memory area".into(),
                    ));
                }
            };
            let name: Rc<[u8]> = Rc::from(r.bytes()?);
            mem.areas.insert(
                start,
                Area {
                    end,
                    prot,
                    shared,
                    backing,
                    name,
                },
            );
        }
        for _ in 0..r.len()? {
            let vpn = r.u64()?;
            let frame = match r.u8()? {
                0 => Frame::Private(r.shared(Kind::Page, |r| Ok(Rc::new(load_page(r)?)))?),
                1 => Frame::Shared(r.shared(Kind::SharedPage, |r| {
                    Ok(Rc::new(RefCell::new(load_page(r)?)))
                })?),
                _ => {
                    return Err(crate::snapshot::SnapshotError::Format("bad page".into()));
                }
            };
            let slot = mem.frames.len() as u32;
            mem.frames.push(Some(frame));
            mem.table.insert(vpn, slot);
        }
        Ok(mem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(bytes: &[u8]) -> Backing {
        Backing::File {
            ino: 7,
            data: Rc::new(bytes.to_vec()),
            offset: 0,
        }
    }

    #[test]
    fn accesses_across_pages_and_faults() {
        let mut m = GuestMemory::new();
        m.map(0x1ff0, 0x20); // pages 0x1000 and 0x2000
        assert_eq!(m.mapped_pages(), 0, "pages are created on first touch");
        m.write(0x1ffe, &[1, 2, 3, 4]).unwrap();
        assert_eq!(m.mapped_pages(), 2);
        let mut buf = [0u8; 4];
        m.read(0x1ffe, &mut buf).unwrap();
        assert_eq!(buf, [1, 2, 3, 4]);
        assert_eq!(m.load(0x1ffe, 4), Ok(0x0403_0201));
        // Straddling into an unmapped page faults and writes nothing.
        assert_eq!(m.write(0x2ffe, &[9, 9, 9, 9]), Err(MemoryFault));
        m.read(0x2ffe, &mut buf[..2]).unwrap();
        assert_eq!(buf[..2], [0, 0]);
        m.unmap(0x1000, 1);
        assert_eq!(m.read(0x1ffe, &mut buf), Err(MemoryFault));
        assert!(m.is_free(0x1000, 0x1000));
        assert!(!m.is_free(0x1000, 0x1001));
    }

    #[test]
    fn strings() {
        let mut m = GuestMemory::new();
        m.map(0, 2 * PAGE_SIZE);
        m.write(10, b"hi\0").unwrap();
        assert_eq!(m.read_cstr(10, 100).unwrap(), b"hi");
        assert_eq!(m.read_cstr(10, 2), Err(MemoryFault));
        m.write(PAGE_SIZE - 2, b"abcd\0").unwrap();
        assert_eq!(m.read_cstr(PAGE_SIZE - 2, 100).unwrap(), b"abcd");
    }

    #[test]
    fn permissions() {
        let mut m = GuestMemory::new();
        m.map_area(
            0x1000,
            0x3000,
            Prot::RX,
            false,
            file(&[0x13, 0, 0, 0]),
            Rc::from(&b"/bin/x"[..]),
        );
        assert_eq!(m.fetch_u16(0x1000), Some(0x13));
        assert_eq!(m.store(0x1000, 1, 0), Err(MemoryFault));
        m.poke(0x1000, &[0x73]).unwrap();
        assert_eq!(m.load(0x1000, 1), Ok(0x73));
        m.protect(0x2000, 0x1000, Prot(0)).unwrap();
        assert_eq!(m.load(0x2000, 1), Err(MemoryFault));
        assert_eq!(m.load(0x1fff, 1), Ok(0));
        m.protect(0x2000, 0x1000, Prot::RW).unwrap();
        assert_eq!(m.fetch_u16(0x2000), None);
        m.store(0x2000, 8, 5).unwrap();
        assert!(
            m.protect(0x2000, 0x2000, Prot::RW).is_err(),
            "hole after 0x3000"
        );
        let maps = String::from_utf8(m.maps()).unwrap();
        assert_eq!(
            maps,
            format!(
                "00001000-00002000 r-xp 00000000 00:00 7{}/bin/x\n\
                 00002000-00003000 rw-p 00001000 00:00 7{}/bin/x\n",
                " ".repeat(35),
                " ".repeat(35)
            )
        );
    }

    #[test]
    fn copy_on_write_after_clone() {
        let mut parent = GuestMemory::new();
        parent.map(0, PAGE_SIZE);
        parent.store(0, 8, 1).unwrap();
        let mut child = parent.clone();
        child.store(0, 8, 2).unwrap();
        assert_eq!(parent.load(0, 8), Ok(1));
        parent.store(0, 8, 3).unwrap();
        assert_eq!(child.load(0, 8), Ok(2));
        // Shared pages stay shared.
        parent.map_area(
            PAGE_SIZE,
            2 * PAGE_SIZE,
            Prot::RW,
            true,
            Backing::Anonymous,
            Rc::from(&b""[..]),
        );
        parent.store(PAGE_SIZE, 8, 4).unwrap();
        let mut child = parent.clone();
        child.store(PAGE_SIZE, 8, 5).unwrap();
        assert_eq!(parent.load(PAGE_SIZE, 8), Ok(5));
    }

    #[test]
    fn free_space_remap_and_discard() {
        let mut m = GuestMemory::new();
        m.map(0x10000, 0x1000);
        assert_eq!(m.find_free(0x2000, 0x1000, 0x20000), Some(0x1e000));
        assert_eq!(m.find_free(0x10000, 0x1000, 0x20000), None);
        assert_eq!(m.find_free(0xf000, 0x1000, 0x20000), Some(0x11000));
        m.store(0x10000, 8, 9).unwrap();
        // Grows in place.
        let (at, _) = m.remap(0x10000, 0x1000, 0x3000, Remap::InPlace).unwrap();
        assert_eq!(at, 0x10000);
        assert_eq!(m.areas.len(), 1);
        // Must move: something sits right after.
        m.map(0x13000, 0x1000);
        assert_eq!(
            m.remap(0x10000, 0x3000, 0x4000, Remap::InPlace)
                .map(|r| r.0),
            Err(MremapError::NoMemory)
        );
        let anywhere = Remap::MayMove {
            floor: 0,
            below: 0x40000,
        };
        let (at, _) = m.remap(0x10000, 0x3000, 0x4000, anywhere).unwrap();
        assert_eq!(at, 0x3c000);
        assert_eq!(m.load(at, 8), Ok(9));
        assert_eq!(m.load(0x10000, 8), Err(MemoryFault));
        m.discard(at, 0x1000);
        assert_eq!(m.load(at, 8), Ok(0));
        // Moving to a fixed address, shrinking.
        m.store(at + 0x1000, 8, 7).unwrap();
        let (to, _) = m.remap(at, 0x4000, 0x2000, Remap::Fixed(0x1000)).unwrap();
        assert_eq!(to, 0x1000);
        assert_eq!(m.load(0x2000, 8), Ok(7));
        assert!(m.is_free(at, 0x4000));
    }

    #[test]
    fn shared_file_writeback() {
        let mut m = GuestMemory::new();
        m.map_area(
            0x1000,
            0x3000,
            Prot::RW,
            true,
            file(b"hello"),
            Rc::from(&b"/f"[..]),
        );
        assert_eq!(m.load(0x1000, 1), Ok(u64::from(b'h')));
        m.store(0x1000, 1, u64::from(b'J')).unwrap();
        let wb = m.dirty_shared(None);
        assert_eq!(wb.len(), 1, "only touched pages");
        assert_eq!(
            (wb[0].ino, wb[0].offset, &wb[0].data[..5]),
            (7, 0, &b"Jello"[..])
        );
        let wb = m.unmap(0x1000, 0x2000);
        assert_eq!(wb.len(), 1);
    }
}
