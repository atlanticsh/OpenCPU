//! The translation cache: the blocks a process has translated, found by
//! guest address, indexed by the pages their code comes from, and linked to
//! the blocks they jump to.
//!
//! Blocks live in a slab. A [`Link`] names a slot and the generation of the
//! block in it, so a link to a block that was invalidated (its slot freed or
//! reused) is simply found stale: invalidation never has to visit the blocks
//! that jump to the one it drops.
//!
//! Linking ("chaining") lets the dispatcher go from one block to the next
//! without looking the next one up by address: a block that ends in a jump
//! or branch to a constant address remembers the block found there, and one
//! that ends in an indirect jump remembers the last block it went to.
//!
//! Invalidation is by page: `munmap`, `mprotect` and `mremap` drop the
//! blocks of the pages they change, and `fence.i` drops the blocks of the
//! pages written since they were translated
//! ([`GuestMemory::take_dirty_code`](crate::memory::GuestMemory::take_dirty_code)).

use opencpu_ir::{Block, Terminator};

use crate::hash::U64Map;
use crate::memory::PAGE_SIZE;

/// A reference to a cached block that may have been invalidated since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    slot: u32,
    generation: u32,
}

impl Link {
    pub const NONE: Link = Link {
        slot: u32::MAX,
        generation: 0,
    };
}

/// A translated block and its links.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub block: Block,
    generation: u32,
    /// The first and last page its code was read from (the same page for
    /// most blocks).
    pages: [u64; 2],
    /// The blocks at the constant targets of its terminator: a jump's
    /// target, or a branch's taken and not-taken targets.
    next: [Link; 2],
    /// For an indirect jump: the last target and the block found there.
    indirect: (u64, Link),
    /// Its shared block ([`Jit::shared`](crate::jit::Jit)), once it ran
    /// interpreted with a JIT present.
    pub shared: Option<u32>,
    /// Its table slot, once compiled (or adopted from another process).
    pub slot: Option<u32>,
}

impl Entry {
    /// Which of [`Entry::next`] follows when the block goes to `target`.
    fn next_index(&self, target: u64) -> Option<usize> {
        match self.block.terminator {
            Terminator::Jump { target: t, .. } if t == target => Some(0),
            Terminator::Branch { taken, .. } if taken == target => Some(0),
            Terminator::Branch { not_taken, .. } if not_taken == target => Some(1),
            _ => None,
        }
    }
}

/// A process's translated blocks.
#[derive(Clone, Debug, Default)]
pub(crate) struct Translations {
    slots: Vec<Option<Entry>>,
    /// Generations of the slots, kept when a slot is emptied so that a
    /// reused slot never matches an old link.
    generations: Vec<u32>,
    free: Vec<u32>,
    by_pc: U64Map<u32>,
    /// Page number to the blocks whose code is on that page.
    by_page: U64Map<Vec<u32>>,
    /// Blocks translated so far (including dropped ones), for statistics.
    translated: u64,
    /// The process's JIT context (its lookup table), once it has one.
    pub ctx: Option<u32>,
    /// Addresses of compiled blocks dropped since the lookup table was last
    /// updated: their entries must go before compiled code runs again.
    pub dead: Vec<u64>,
}

impl Translations {
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.by_pc.len()
    }

    pub fn translated(&self) -> u64 {
        self.translated
    }

    /// The block a link points to, if it is still cached.
    pub fn follow(&self, link: Link) -> Option<&Entry> {
        let entry = self.slots.get(link.slot as usize)?.as_ref()?;
        (entry.generation == link.generation).then_some(entry)
    }

    /// The block a link points to, to update, if it is still cached.
    pub fn follow_mut(&mut self, link: Link) -> Option<&mut Entry> {
        let entry = self.slots.get_mut(link.slot as usize)?.as_mut()?;
        (entry.generation == link.generation).then_some(entry)
    }

    /// The blocks a child process starts with (`fork`): the same, without
    /// the parent's context, adopting compiled code as they run.
    pub fn for_child(&self) -> Translations {
        let mut t = self.clone();
        t.ctx = None;
        t.dead.clear();
        for e in t.slots.iter_mut().flatten() {
            e.slot = None;
        }
        t
    }

    /// After the JIT started over: no context and nothing compiled or
    /// shared.
    pub fn forget_jit(&mut self) {
        self.ctx = None;
        self.dead.clear();
        for e in self.slots.iter_mut().flatten() {
            e.slot = None;
            e.shared = None;
        }
    }

    /// The block at `pc`, if translated.
    pub fn find(&self, pc: u64) -> Option<Link> {
        let &slot = self.by_pc.get(&pc)?;
        Some(Link {
            slot,
            generation: self.generations[slot as usize],
        })
    }

    /// Caches `block`, translated from the code at `block.start`, replacing
    /// any block already there.
    pub fn insert(&mut self, block: Block) -> Link {
        if let Some(&old) = self.by_pc.get(&block.start) {
            self.remove(old);
        }
        let pages = block_pages(&block);
        let slot = match self.free.pop() {
            Some(slot) => slot,
            None => {
                self.slots.push(None);
                self.generations.push(0);
                (self.slots.len() - 1) as u32
            }
        };
        let generation = self.generations[slot as usize];
        self.by_pc.insert(block.start, slot);
        for page in pages_of(pages) {
            self.by_page.entry(page).or_default().push(slot);
        }
        self.slots[slot as usize] = Some(Entry {
            block,
            generation,
            pages,
            next: [Link::NONE; 2],
            indirect: (u64::MAX, Link::NONE),
            shared: None,
            slot: None,
        });
        self.translated += 1;
        Link { slot, generation }
    }

    /// The block `from` went to `target` last time, if it is still cached
    /// and still at `target`.
    pub fn successor(&self, from: Link, target: u64) -> Option<Link> {
        let entry = self.follow(from)?;
        let link = match entry.next_index(target) {
            Some(i) => entry.next[i],
            None if entry.indirect.0 == target => entry.indirect.1,
            None => return None,
        };
        let next = self.follow(link)?;
        (next.block.start == target).then_some(link)
    }

    /// Records that block `from` went to block `to` at `target`.
    pub fn chain(&mut self, from: Link, target: u64, to: Link) {
        let Some(Some(entry)) = self.slots.get_mut(from.slot as usize) else {
            return;
        };
        if entry.generation != from.generation {
            return;
        }
        match entry.next_index(target) {
            Some(i) => entry.next[i] = to,
            None => entry.indirect = (target, to),
        }
    }

    /// Drops every block whose code is on a page in `[start, end)`.
    pub fn invalidate_range(&mut self, start: u64, end: u64) {
        let (first, last) = (start / PAGE_SIZE, end.div_ceil(PAGE_SIZE));
        if last.saturating_sub(first) > self.by_page.len() as u64 {
            let pages: Vec<u64> = self
                .by_page
                .keys()
                .copied()
                .filter(|p| (first..last).contains(p))
                .collect();
            for page in pages {
                self.invalidate_page(page);
            }
        } else {
            for page in first..last {
                self.invalidate_page(page);
            }
        }
    }

    /// Drops every block whose code is on page `page` (a page number).
    pub fn invalidate_page(&mut self, page: u64) {
        let Some(slots) = self.by_page.remove(&page) else {
            return;
        };
        for slot in slots {
            self.remove(slot);
        }
    }

    /// Drops everything, and returns the JIT context to free.
    pub fn clear(&mut self) -> Option<u32> {
        let (translated, ctx) = (self.translated, self.ctx);
        *self = Translations {
            translated,
            ..Translations::default()
        };
        ctx
    }

    fn remove(&mut self, slot: u32) {
        let Some(entry) = self.slots[slot as usize].take() else {
            return;
        };
        self.by_pc.remove(&entry.block.start);
        if entry.slot.is_some() {
            self.dead.push(entry.block.start);
        }
        for page in pages_of(entry.pages) {
            if let Some(slots) = self.by_page.get_mut(&page) {
                slots.retain(|&s| s != slot);
                if slots.is_empty() {
                    self.by_page.remove(&page);
                }
            }
        }
        self.generations[slot as usize] = self.generations[slot as usize].wrapping_add(1);
        self.free.push(slot);
    }
}

/// The first and last page numbers of a block's code.
pub(crate) fn block_pages(block: &Block) -> [u64; 2] {
    let first = block.start / PAGE_SIZE;
    let end = block
        .insts
        .last()
        .map_or(block.start, |i| i.addr + u64::from(i.len) - 1);
    [first, end / PAGE_SIZE]
}

fn pages_of(pages: [u64; 2]) -> impl Iterator<Item = u64> {
    let [first, last] = pages;
    std::iter::once(first).chain((last != first).then_some(last))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencpu_lift_riscv::lift_block;

    /// A block of `n` 4-byte `addi` instructions at `pc`, then a jump.
    fn block_at(pc: u64, n: usize) -> Block {
        // addi a0, a0, 1
        lift_block(pc, n, |a| Some(if a % 4 == 0 { 0x0513 } else { 0x0015 }))
    }

    #[test]
    fn links_go_stale_when_a_block_is_invalidated() {
        let mut t = Translations::default();
        let a = t.insert(block_at(0x1000, 2));
        let b = t.insert(block_at(0x1008, 2));
        t.chain(a, 0x1008, b);
        assert_eq!(t.successor(a, 0x1008), Some(b));
        t.invalidate_range(0x1000, 0x2000);
        assert_eq!(t.successor(a, 0x1008), None);
        assert_eq!(t.find(0x1008), None);
        // The slot is reused with a new generation: old links stay stale.
        let c = t.insert(block_at(0x1008, 2));
        assert_ne!(c, b);
        assert!(t.follow(b).is_none());
        assert_eq!(t.translated(), 3);
    }

    #[test]
    fn a_block_across_two_pages_is_dropped_with_either() {
        let mut t = Translations::default();
        t.insert(block_at(0x1ffc, 2));
        t.insert(block_at(0x3000, 1));
        t.invalidate_page(2);
        assert_eq!(t.find(0x1ffc), None);
        assert!(t.find(0x3000).is_some());
        assert_eq!(t.len(), 1);
    }
}
