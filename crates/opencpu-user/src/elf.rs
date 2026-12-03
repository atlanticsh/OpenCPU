//! Loading RISC-V ELF64 executables and their dynamic loader.

use std::fmt;

use opencpu_interp::Memory;

use crate::memory::{GuestMemory, page_ceil};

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

/// Maps the executable's `PT_LOAD` segments into `mem`.
pub fn load(elf: &[u8], mem: &mut GuestMemory) -> Result<LoadedElf, LoadError> {
    load_at(elf, mem, PIE_BASE)
}

/// Maps an ELF file's `PT_LOAD` segments into `mem`, placing a
/// position-independent one (`ET_DYN`) at `dyn_base`.
pub(crate) fn load_at(elf: &[u8], mem: &mut GuestMemory, dyn_base: u64) -> Result<LoadedElf, LoadError> {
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
    for i in 0..phnum as usize {
        let ph = phoff + i * phent as usize;
        let kind = u32_at(ph)?;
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
                mem.map(vaddr_loaded, memsz.max(filesz));
                mem.write(vaddr_loaded, data)
                    .map_err(|_| LoadError::BadSegment)?;
                // Program headers inside this segment: their guest address.
                let ph_bytes = phent * phnum;
                if phdr == 0
                    && (phoff as u64) >= offset
                    && phoff as u64 + ph_bytes <= offset + filesz
                {
                    phdr = vaddr_loaded + (phoff as u64 - offset);
                }
                let seg_end = vaddr_loaded
                    .checked_add(memsz)
                    .and_then(page_ceil)
                    .ok_or(LoadError::BadSegment)?;
                end = end.max(seg_end);
            }
            _ => {}
        }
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
