//! Loading RISC-V ELF64 executables and their dynamic loader.

use std::fmt;

use std::rc::Rc;

use crate::memory::{Backing, GuestMemory, Prot, page_ceil, page_floor};

/// Why an executable could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// Not an ELF file, or a truncated one.
    NotElf,
    /// An ELF file, but not a 64-bit little-endian RISC-V executable.
    WrongArchitecture,
    /// The dynamic loader the executable names (`PT_INTERP`) is missing or
    /// is not a static ELF itself.
    Interpreter(Vec<u8>),
    /// Not an executable (`ET_EXEC` or a static `ET_DYN`).
    NotExecutable,
    /// A segment's bytes lie outside the file.
    BadSegment,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            LoadError::NotElf => "not an ELF file",
            LoadError::WrongArchitecture => "not a 64-bit little-endian RISC-V executable",
            LoadError::Interpreter(path) => {
                return write!(
                    f,
                    "cannot load the dynamic loader {}",
                    String::from_utf8_lossy(path)
                );
            }
            LoadError::NotExecutable => "not an executable",
            LoadError::BadSegment => "a program segment lies outside the file",
        })
    }
}

impl std::error::Error for LoadError {}

/// What the loader learned about the executable, for the initial stack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadedElf {
    /// Entry point.
    pub entry: u64,
    /// Guest address of the program headers (`AT_PHDR`), 0 if not loaded.
    pub phdr: u64,
    /// Size of one program header (`AT_PHENT`).
    pub phent: u64,
    /// Number of program headers (`AT_PHNUM`).
    pub phnum: u64,
    /// First page after the highest segment: where the heap (`brk`) starts.
    pub end: u64,
    /// Where an `ET_DYN` file was placed (0 for `ET_EXEC`).
    pub base: u64,
    /// The dynamic loader it asks for (`PT_INTERP`), if any.
    pub interp: Option<Vec<u8>>,
}

const PT_LOAD: u32 = 1;
const PT_INTERP: u32 = 3;
const PT_PHDR: u32 = 6;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_RISCV: u16 = 243;
/// Where position-independent executables are loaded.
pub(crate) const PIE_BASE: u64 = 0x10_0000_0000;

/// Where the dynamic loader is placed: above the `mmap` area, below the
/// stack.
pub(crate) const INTERP_BASE: u64 = 0x30_0000_0000;

/// The dynamic loader an ELF file asks for (`PT_INTERP`), if it is one
/// and asks for one: what must be at hand before it can start.
pub(crate) fn interp_of(elf: &[u8]) -> Option<Vec<u8>> {
    let u16_at = |o: usize| Some(u16::from_le_bytes(elf.get(o..o + 2)?.try_into().ok()?));
    let u32_at = |o: usize| Some(u32::from_le_bytes(elf.get(o..o + 4)?.try_into().ok()?));
    let u64_at = |o: usize| Some(u64::from_le_bytes(elf.get(o..o + 8)?.try_into().ok()?));
    if elf.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let phoff = usize::try_from(u64_at(32)?).ok()?;
    let phent = usize::from(u16_at(54)?);
    for i in 0..usize::from(u16_at(56)?) {
        let ph = phoff.checked_add(i.checked_mul(phent)?)?;
        if u32_at(ph)? == PT_INTERP {
            let offset = usize::try_from(u64_at(ph + 8)?).ok()?;
            let size = usize::try_from(u64_at(ph + 32)?).ok()?;
            let path = elf.get(offset..offset.checked_add(size)?)?;
            let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
            return Some(path[..len].to_vec());
        }
    }
    None
}

/// Maps an ELF file's `PT_LOAD` segments into `mem` with their
/// permissions, placing a position-independent one (`ET_DYN`) at
/// `dyn_base`. `name` names the areas in `/proc/self/maps`.
pub(crate) fn load_at(
    elf: &[u8],
    mem: &mut GuestMemory,
    dyn_base: u64,
    name: Rc<[u8]>,
) -> Result<LoadedElf, LoadError> {
    let bytes = |o: usize, n: usize| {
        o.checked_add(n)
            .and_then(|end| elf.get(o..end))
            .ok_or(LoadError::NotElf)
    };
    let u16_at = |o| bytes(o, 2).map(|b| u16::from_le_bytes(b.try_into().unwrap()));
    let u32_at = |o| bytes(o, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let u64_at = |o| bytes(o, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()));

    if bytes(0, 4)? != b"\x7fELF" {
        return Err(LoadError::NotElf);
    }
    // ELFCLASS64, little-endian, RISC-V.
    if bytes(4, 2)? != [2, 1] || u16_at(18)? != EM_RISCV {
        return Err(LoadError::WrongArchitecture);
    }
    let elf_type = u16_at(16)?;
    if !matches!(elf_type, ET_EXEC | ET_DYN) {
        return Err(LoadError::NotExecutable);
    }
    // Position-independent files are placed at a fixed base, as the kernel
    // places them at ELF_ET_DYN_BASE.
    let base = if elf_type == ET_DYN { dyn_base } else { 0 };

    let entry = base + u64_at(24)?;
    let phoff = u64_at(32)? as usize;
    let phent = u64::from(u16_at(54)?);
    let phnum = u64::from(u16_at(56)?);

    let mut phdr = 0;
    let mut end = 0;
    let mut interp = None;
    // Segments are mapped first and filled afterwards, so that a page two
    // segments share keeps both segments' bytes.
    let mut contents = Vec::new();
    let mut last: Option<(u64, Prot)> = None;
    for i in 0..phnum as usize {
        let ph = phoff + i * phent as usize;
        let kind = u32_at(ph)?;
        let flags = u32_at(ph + 4)?;
        let offset = u64_at(ph + 8)?;
        let vaddr = u64_at(ph + 16)?;
        let vaddr_loaded = base.wrapping_add(vaddr);
        let filesz = u64_at(ph + 32)?;
        let memsz = u64_at(ph + 40)?;
        match kind {
            PT_INTERP => {
                let path = usize::try_from(offset)
                    .ok()
                    .zip(usize::try_from(filesz).ok())
                    .and_then(|(o, n)| elf.get(o..o.checked_add(n)?))
                    .ok_or(LoadError::BadSegment)?;
                let len = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                interp = Some(path[..len].to_vec());
            }
            PT_PHDR => phdr = base + vaddr,
            PT_LOAD => {
                let data = usize::try_from(offset)
                    .ok()
                    .zip(usize::try_from(filesz).ok())
                    .and_then(|(o, n)| elf.get(o..o.checked_add(n)?))
                    .ok_or(LoadError::BadSegment)?;
                // PF_X = 1, PF_W = 2, PF_R = 4.
                let prot = Prot(
                    (if flags & 4 != 0 { Prot::READ } else { 0 })
                        | (if flags & 2 != 0 { Prot::WRITE } else { 0 })
                        | (if flags & 1 != 0 { Prot::EXEC } else { 0 }),
                );
                let start = page_floor(vaddr_loaded);
                let seg_end = vaddr_loaded
                    .checked_add(memsz.max(filesz))
                    .and_then(page_ceil)
                    .ok_or(LoadError::BadSegment)?;
                let mut from = start;
                if let Some((prev_end, prev_prot)) = last
                    && start < prev_end
                {
                    // The previous segment's last page: allow both.
                    from = prev_end.min(seg_end);
                    mem.protect(start, from - start, Prot(prev_prot.0 | prot.0))
                        .map_err(|_| LoadError::BadSegment)?;
                }
                if from < seg_end {
                    mem.map_area(from, seg_end, prot, false, Backing::Anonymous, name.clone());
                }
                last = Some((seg_end, prot));
                contents.push((vaddr_loaded, data));
                // Program headers inside this segment: their guest address.
                let ph_bytes = phent * phnum;
                if phdr == 0
                    && (phoff as u64) >= offset
                    && phoff as u64 + ph_bytes <= offset + filesz
                {
                    phdr = vaddr_loaded + (phoff as u64 - offset);
                }
                end = end.max(seg_end);
            }
            _ => {}
        }
    }
    for (at, data) in contents {
        mem.poke(at, data).map_err(|_| LoadError::BadSegment)?;
    }
    Ok(LoadedElf {
        entry,
        phdr,
        phent,
        phnum,
        end,
        base,
        interp,
    })
}
