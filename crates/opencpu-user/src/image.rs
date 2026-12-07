//! File system images read on demand: a directory tree whose file contents
//! stay where they are (a file on this machine, a URL) until a program
//! opens them.
//!
//! A tar archive must be read whole before anything runs, and keeps every
//! file in memory. An image is laid out to be read in pieces, by offset
//! (an HTTP range request in the browser):
//!
//! ```text
//! header   64 bytes: "OCPUIMG\0", version, chunk size, index length, id
//! index    zstd: the chunk table and the whole tree (names, kinds,
//!          permissions, owners, times, symbolic links, where each
//!          file's contents are)
//! chunks   zstd, each on its own: the files' contents, one after
//!          another in tree order, cut every `chunk_size` bytes
//! ```
//!
//! Mounting needs only the header and the index (tens of kilobytes for a
//! Python installation); files become [`NodeKind::Stored`] and are read
//! when opened, executed or mapped. Small files share chunks, so the
//! modules of a package come in one request. The host fetches chunks
//! ([`Host::image_read`]); while one is on its way the system call waits
//! and is tried again, so nothing blocks the host.
//!
//! A file read from the image stays the image's until it is written:
//! snapshots and saved file systems ([`Fs::save_files`]) refer to such
//! files by number instead of carrying their bytes, so they hold only
//! what changed.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::Read;
use std::rc::Rc;

use sha2::{Digest, Sha256};

use crate::errno::*;
use crate::fs::{Fs, Ino, NodeKind, ROOT, Timespec};
use crate::host::Host;

const MAGIC: &[u8; 8] = b"OCPUIMG\0";
const VERSION: u32 = 1;
/// Bytes of the header, before the index.
pub const HEADER_LEN: usize = 64;
/// Uncompressed bytes per chunk: small enough that a file costs little
/// more than itself to fetch, large enough to compress well.
const CHUNK_SIZE: u32 = 256 * 1024;
/// Decompressed chunks kept, so that neighbouring small files do not
/// decompress their chunk again.
const DECODED_KEPT: usize = 8;

/// Returned by loads whose chunks are on their way: the system call waits
/// and runs again.
pub(crate) const PENDING: i64 = i64::MIN + 1;

/// Why bytes are not a usable image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageError(pub String);

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid image: {}", self.0)
    }
}

impl std::error::Error for ImageError {}

fn bad<T>(why: &str) -> Result<T, ImageError> {
    Err(ImageError(why.to_string()))
}

#[derive(Clone, Copy, Debug)]
struct Chunk {
    /// From the start of the image.
    offset: u64,
    len: u32,
    raw_len: u32,
}

#[derive(Clone, Debug)]
enum RecordKind {
    Dir,
    File {
        entry: u32,
    },
    Symlink(Vec<u8>),
    /// Another name for the file of an earlier record.
    HardLink(u32),
}

#[derive(Clone, Debug)]
struct Record {
    parent: u32,
    name: Vec<u8>,
    kind: RecordKind,
    perm: u32,
    uid: u32,
    gid: u32,
    mtime: Timespec,
}

/// An image's index: what [`mount`](Image::mount) builds a tree from, and
/// where each file's contents are. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Image {
    id: [u8; 32],
    chunk_size: u64,
    chunks: Rc<[Chunk]>,
    /// Each file's contents: where they start in the uncompressed stream,
    /// and their length.
    entries: Rc<[(u64, u64)]>,
    records: Rc<[Record]>,
}

/// Little-endian reading of the index.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], ImageError> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| ImageError("truncated index".into()))?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, ImageError> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, ImageError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, ImageError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, ImageError> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_bytes(out: &mut Vec<u8>, v: &[u8]) {
    put_u32(out, v.len() as u32);
    out.extend_from_slice(v);
}

fn decompress(data: &[u8], expected: usize) -> Option<Vec<u8>> {
    let mut source = data;
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(&mut source).ok()?;
    let mut out = Vec::with_capacity(expected);
    decoder.read_to_end(&mut out).ok()?;
    (out.len() == expected).then_some(out)
}

impl Image {
    /// How many bytes from the start of an image hold its header and
    /// index, from at least its first [`HEADER_LEN`] bytes: what to fetch
    /// before [`open`](Self::open).
    pub fn index_end(header: &[u8]) -> Result<usize, ImageError> {
        if header.len() < HEADER_LEN || &header[..8] != MAGIC {
            return bad("missing the OCPUIMG header");
        }
        let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
        if version != VERSION {
            return bad(&format!("format version {version}, expected {VERSION}"));
        }
        let index_len = u64::from_le_bytes(header[16..24].try_into().unwrap());
        usize::try_from(index_len)
            .ok()
            .and_then(|n| n.checked_add(HEADER_LEN))
            .ok_or_else(|| ImageError("index too large".into()))
    }

    /// Reads the index from the image's first bytes (at least
    /// [`index_end`](Self::index_end) of them; the whole image will do).
    pub fn open(start: &[u8]) -> Result<Image, ImageError> {
        let end = Image::index_end(start)?;
        if start.len() < end {
            return bad("truncated index");
        }
        let chunk_size = u64::from(u32::from_le_bytes(start[12..16].try_into().unwrap()));
        let raw_len = u64::from_le_bytes(start[24..32].try_into().unwrap());
        let id: [u8; 32] = start[32..64].try_into().unwrap();
        let raw_len = usize::try_from(raw_len)
            .ok()
            .filter(|&n| n <= 1 << 30)
            .ok_or_else(|| ImageError("index too large".into()))?;
        let index = decompress(&start[HEADER_LEN..end], raw_len)
            .ok_or_else(|| ImageError("corrupt index".into()))?;
        let c = &mut Cursor {
            data: &index,
            pos: 0,
        };
        if chunk_size == 0 {
            return bad("chunk size 0");
        }
        let data_start = end as u64;
        let mut chunks = Vec::new();
        for _ in 0..c.u32()? {
            chunks.push(Chunk {
                offset: data_start + c.u64()?,
                len: c.u32()?,
                raw_len: c.u32()?,
            });
        }
        let stream_len: u64 = chunks.iter().map(|c| u64::from(c.raw_len)).sum();
        let mut entries = Vec::new();
        let mut records = Vec::new();
        let count = c.u32()?;
        for i in 0..count {
            let parent = c.u32()?;
            if parent >= i.max(1) {
                return bad("record before its directory");
            }
            let name = c.bytes()?;
            let kind = match c.u8()? {
                0 => RecordKind::Dir,
                1 => {
                    let at = c.u64()?;
                    let len = c.u64()?;
                    if at.checked_add(len).is_none_or(|e| e > stream_len) {
                        return bad("file past the end of the data");
                    }
                    entries.push((at, len));
                    RecordKind::File {
                        entry: entries.len() as u32 - 1,
                    }
                }
                2 => RecordKind::Symlink(c.bytes()?),
                3 => {
                    let target = c.u32()?;
                    if target >= i
                        || !matches!(
                            records.get(target as usize),
                            Some(Record {
                                kind: RecordKind::File { .. },
                                ..
                            })
                        )
                    {
                        return bad("hard link to a missing file");
                    }
                    RecordKind::HardLink(target)
                }
                _ => return bad("unknown record kind"),
            };
            let perm = c.u32()?;
            let uid = c.u32()?;
            let gid = c.u32()?;
            let mtime = Timespec {
                sec: c.u64()? as i64,
                nsec: c.u64()? as i64,
            };
            if i == 0 && !matches!(kind, RecordKind::Dir) {
                return bad("the root is not a directory");
            }
            if i > 0
                && (name.is_empty()
                    || name.contains(&b'/')
                    || name == b"."
                    || name == b".."
                    || !matches!(records[parent as usize].kind, RecordKind::Dir))
            {
                return bad("bad name");
            }
            records.push(Record {
                parent,
                name,
                kind,
                perm,
                uid,
                gid,
                mtime,
            });
        }
        if records.is_empty() {
            return bad("no root");
        }
        Ok(Image {
            id,
            chunk_size,
            chunks: chunks.into(),
            entries: entries.into(),
            records: records.into(),
        })
    }

    /// The image's identity: SHA-256 of everything after the header. A
    /// snapshot or saved file system made over an image needs the same
    /// image back.
    pub fn id(&self) -> [u8; 32] {
        self.id
    }

    /// [`id`](Self::id) in hexadecimal.
    pub fn id_hex(&self) -> String {
        hex(&self.id)
    }

    /// Number of files (not counting other names of the same file).
    pub fn files(&self) -> usize {
        self.entries.len()
    }

    /// Their total size, uncompressed.
    pub fn bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.1).sum()
    }

    /// The minimal tree ([`Fs::new`]) with the image's over it, as a tar
    /// archive would be unpacked: same-named files are replaced,
    /// directories merged. Files are read when first needed.
    pub fn mount(&self) -> Fs {
        let mut fs = Fs::new();
        let mut inos: Vec<Ino> = Vec::with_capacity(self.records.len());
        for (i, r) in self.records.iter().enumerate() {
            if i == 0 {
                inos.push(ROOT);
                continue;
            }
            let dir = inos[r.parent as usize];
            let existing = fs.lookup(dir, &r.name, false).ok();
            let replace = |fs: &mut Fs| {
                if let Some(ino) = existing {
                    let rmdir = fs.node(ino).is_dir();
                    let _ = fs.unlink(dir, &r.name, rmdir);
                }
            };
            let ino = match &r.kind {
                RecordKind::Dir => match existing {
                    Some(ino) if fs.node(ino).is_dir() => ino,
                    _ => {
                        replace(&mut fs);
                        fs.mkdir(dir, &r.name, r.perm).expect("checked name")
                    }
                },
                RecordKind::File { entry } => {
                    replace(&mut fs);
                    let size = self.entries[*entry as usize].1;
                    let kind = NodeKind::Stored {
                        entry: *entry,
                        size,
                    };
                    fs.create(dir, &r.name, kind, r.perm).expect("checked name")
                }
                RecordKind::Symlink(target) => {
                    replace(&mut fs);
                    fs.create(dir, &r.name, NodeKind::Symlink(target.clone()), 0o777)
                        .expect("checked name")
                }
                RecordKind::HardLink(target) => {
                    replace(&mut fs);
                    let target = inos[*target as usize];
                    fs.link(dir, &r.name, target).expect("checked name");
                    target
                }
            };
            inos.push(ino);
        }
        // Metadata last: creating a name changes its directory's times.
        for (r, &ino) in self.records.iter().zip(&inos) {
            if matches!(r.kind, RecordKind::HardLink(_)) {
                continue;
            }
            let node = fs.node_mut(ino);
            node.perm = r.perm;
            node.uid = r.uid;
            node.gid = r.gid;
            node.atime = r.mtime;
            node.mtime = r.mtime;
            node.ctime = r.mtime;
        }
        fs.now = Timespec::default();
        fs.image = Some(Store::new(self.clone()));
        fs.generation = 0;
        fs
    }

    /// Builds an image of `fs`'s whole tree (devices and sockets left
    /// out), compressing each piece with `compress`, which must produce a
    /// zstd frame (`ruzstd`'s encoder, or zstd itself at a high level for
    /// smaller downloads). Every file must be in memory (a tree unpacked
    /// from a tar archive, say), not still in another image.
    pub fn build(
        fs: &Fs,
        mut compress: impl FnMut(&[u8]) -> Vec<u8>,
    ) -> Result<Vec<u8>, ImageError> {
        let mut index = Vec::new();
        let mut records = Vec::new();
        let mut stream = Vec::new();
        let mut first_name: HashMap<Ino, u32> = HashMap::new();
        let record = |records: &mut Vec<u8>, parent: u32, name: &[u8], kind: u8| {
            put_u32(records, parent);
            put_bytes(records, name);
            records.push(kind);
        };
        let meta = |records: &mut Vec<u8>, fs: &Fs, ino: Ino| {
            let n = fs.node(ino);
            put_u32(records, n.perm);
            put_u32(records, n.uid);
            put_u32(records, n.gid);
            put_u64(records, n.mtime.sec as u64);
            put_u64(records, n.mtime.nsec as u64);
        };
        record(&mut records, 0, b"", 0);
        meta(&mut records, fs, ROOT);
        let mut count: u32 = 1;
        // Depth first, in name order: a directory's files sit together.
        // Directories being walked: their record, and the names left.
        type Walk = (u32, Vec<(Vec<u8>, Ino)>);
        let mut stack: Vec<Walk> = vec![(0, fs.list(ROOT).unwrap_or_default())];
        while let Some((dir_rec, entries)) = stack.last_mut() {
            let dir_rec = *dir_rec;
            if entries.is_empty() {
                stack.pop();
                continue;
            }
            let (name, ino) = entries.remove(0);
            let node = fs.node(ino);
            match &node.kind {
                NodeKind::Dir { .. } => {
                    record(&mut records, dir_rec, &name, 0);
                    meta(&mut records, fs, ino);
                    let children = fs.list(ino).unwrap_or_default();
                    stack.push((count, children));
                }
                NodeKind::File(data) => {
                    if let Some(&first) = first_name.get(&ino) {
                        record(&mut records, dir_rec, &name, 3);
                        put_u32(&mut records, first);
                        meta(&mut records, fs, ino);
                    } else {
                        record(&mut records, dir_rec, &name, 1);
                        put_u64(&mut records, stream.len() as u64);
                        put_u64(&mut records, data.len() as u64);
                        meta(&mut records, fs, ino);
                        stream.extend_from_slice(data);
                        if node.nlink > 1 {
                            first_name.insert(ino, count);
                        }
                    }
                }
                NodeKind::Stored { .. } => {
                    return bad("a file is still in another image");
                }
                NodeKind::Symlink(target) => {
                    record(&mut records, dir_rec, &name, 2);
                    put_bytes(&mut records, target);
                    meta(&mut records, fs, ino);
                }
                NodeKind::Device(_) | NodeKind::Socket => continue,
            }
            count += 1;
        }

        let mut data = Vec::new();
        let mut table = Vec::new();
        let pieces: Vec<&[u8]> = stream.chunks(CHUNK_SIZE as usize).collect();
        put_u32(&mut table, pieces.len() as u32);
        for piece in pieces {
            let packed = compress(piece);
            put_u64(&mut table, data.len() as u64);
            put_u32(&mut table, packed.len() as u32);
            put_u32(&mut table, piece.len() as u32);
            data.extend_from_slice(&packed);
        }
        index.extend_from_slice(&table);
        put_u32(&mut index, count);
        index.extend_from_slice(&records);
        let packed_index = compress(&index);

        let mut hasher = Sha256::new();
        hasher.update(&packed_index);
        hasher.update(&data);
        let id: [u8; 32] = hasher.finalize().into();

        let mut out = Vec::with_capacity(HEADER_LEN + packed_index.len() + data.len());
        out.extend_from_slice(MAGIC);
        put_u32(&mut out, VERSION);
        put_u32(&mut out, CHUNK_SIZE);
        put_u64(&mut out, packed_index.len() as u64);
        put_u64(&mut out, index.len() as u64);
        out.extend_from_slice(&id);
        out.extend_from_slice(&packed_index);
        out.extend_from_slice(&data);
        Ok(out)
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The image a mounted tree came from, and what has been read of it.
#[derive(Clone)]
pub(crate) struct Store {
    pub image: Image,
    /// Contents read so far, by file. A file whose node still holds the
    /// same `Rc` has not been written (writes copy, since this table
    /// holds a second reference), so it can be saved by number.
    pub read: HashMap<u32, Rc<Vec<u8>>>,
    decoded: VecDeque<(u32, Rc<Vec<u8>>)>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("image", &self.image.id_hex())
            .field("read", &self.read.len())
            .finish()
    }
}

impl Store {
    pub fn new(image: Image) -> Store {
        Store {
            image,
            read: HashMap::new(),
            decoded: VecDeque::new(),
        }
    }

    /// The contents of file `entry`, or [`PENDING`] while chunks are
    /// still on their way (all of them asked for at once), or `-EIO`.
    pub fn entry(&mut self, entry: u32, host: &mut dyn Host) -> Result<Rc<Vec<u8>>, i64> {
        if let Some(data) = self.read.get(&entry) {
            return Ok(Rc::clone(data));
        }
        let &(at, len) = self.image.entries.get(entry as usize).ok_or(EIO)?;
        let mut out = Vec::new();
        if len > 0 {
            let cs = self.image.chunk_size;
            let (first, last) = (at / cs, (at + len - 1) / cs);
            // Ask for every missing chunk before waiting for any; chunks
            // already decoded are held here, since decoding the others
            // may push them out of the cache.
            enum Piece {
                Decoded(Rc<Vec<u8>>),
                Packed(Vec<u8>),
                Missing,
            }
            let mut pieces = Vec::new();
            for c in first..=last {
                let c = c as u32;
                if let Some(raw) = self.cached(c) {
                    pieces.push(Piece::Decoded(raw));
                    continue;
                }
                let chunk = *self.image.chunks.get(c as usize).ok_or(EIO)?;
                pieces.push(match host.image_read(chunk.offset, chunk.len) {
                    Some(bytes) => Piece::Packed(bytes),
                    None => Piece::Missing,
                });
            }
            if pieces.iter().any(|p| matches!(p, Piece::Missing)) {
                return Err(PENDING);
            }
            out.reserve(len as usize);
            for (i, piece) in pieces.into_iter().enumerate() {
                let c = first as u32 + i as u32;
                let raw = match piece {
                    Piece::Decoded(raw) => raw,
                    Piece::Packed(bytes) => self.decode(c, &bytes)?,
                    Piece::Missing => unreachable!("checked above"),
                };
                let chunk_start = u64::from(c) * cs;
                let from = at.max(chunk_start) - chunk_start;
                let to = (at + len).min(chunk_start + raw.len() as u64) - chunk_start;
                out.extend_from_slice(raw.get(from as usize..to as usize).ok_or(EIO)?);
            }
        }
        let data = Rc::new(out);
        self.read.insert(entry, Rc::clone(&data));
        Ok(data)
    }

    pub fn has_entry(&self, entry: u32, size: u64) -> bool {
        self.image.entries.get(entry as usize).map(|e| e.1) == Some(size)
    }

    fn cached(&self, chunk: u32) -> Option<Rc<Vec<u8>>> {
        self.decoded
            .iter()
            .find(|(n, _)| *n == chunk)
            .map(|(_, d)| Rc::clone(d))
    }

    fn decode(&mut self, c: u32, packed: &[u8]) -> Result<Rc<Vec<u8>>, i64> {
        let chunk = self.image.chunks[c as usize];
        if packed.len() != chunk.len as usize {
            return Err(EIO);
        }
        let raw = Rc::new(decompress(packed, chunk.raw_len as usize).ok_or(EIO)?);
        if self.decoded.len() >= DECODED_KEPT {
            self.decoded.pop_front();
        }
        self.decoded.push_back((c, Rc::clone(&raw)));
        Ok(raw)
    }

    /// File contents still as read from the image, by address: what
    /// snapshots write by number.
    pub fn unchanged(&self) -> HashMap<usize, (u32, u64)> {
        self.read
            .iter()
            .map(|(&e, d)| (Rc::as_ptr(d) as usize, (e, d.len() as u64)))
            .collect()
    }
}

impl Fs {
    /// The image this tree was mounted from, if any.
    pub fn image(&self) -> Option<&Image> {
        self.image.as_ref().map(|s| &s.image)
    }

    /// Reads file `ino` from the image if it is still there; `PENDING`
    /// while its chunks are on their way.
    pub(crate) fn read_in(&mut self, ino: Ino, host: &mut dyn Host) -> Result<(), i64> {
        let NodeKind::Stored { entry, .. } = self.node(ino).kind else {
            return Ok(());
        };
        let store = self.image.as_mut().ok_or(EIO)?;
        let data = match store.entry(entry, host) {
            Ok(data) => data,
            Err(e) => {
                if e == PENDING {
                    self.pending = Some(ino);
                }
                return Err(e);
            }
        };
        if self.loads.is_some() {
            let path = self.path_of_node(ino);
            if let Some(loads) = &mut self.loads {
                loads.push(crate::process::ImageLoad {
                    path,
                    bytes: data.len() as u64,
                    pid: self.reader,
                });
            }
        }
        // Not `node_mut`: reading is not a change.
        self.set_kind_quietly(ino, NodeKind::File(data));
        Ok(())
    }

    /// Like [`read_in`](Self::read_in), for contents already read (mapped in
    /// memory after a restore): without asking the host.
    pub(crate) fn load_read(&mut self, ino: Ino) {
        if let NodeKind::Stored { entry, .. } = self.node(ino).kind
            && let Some(data) = self.image.as_ref().and_then(|s| s.read.get(&entry))
        {
            let data = Rc::clone(data);
            self.set_kind_quietly(ino, NodeKind::File(data));
        }
    }

    /// Makes sure the program at `path` (from directory `cwd`) can start
    /// without waiting: its file, the interpreters of `#!` scripts, and
    /// the dynamic loader an ELF file names, read from the image. `false`
    /// while chunks are on their way (the host has been asked for them):
    /// call again once they are here. Errors (a missing file) are left
    /// for the start itself to report.
    pub fn prepare_program(&mut self, cwd: Ino, path: &[u8], host: &mut dyn Host) -> bool {
        let mut path = path.to_vec();
        for _ in 0..5 {
            let Ok(ino) = self.lookup(cwd, &path, true) else {
                return true;
            };
            match self.read_in(ino, host) {
                Ok(()) => {}
                Err(PENDING) => return false,
                Err(_) => return true,
            }
            let NodeKind::File(data) = &self.node(ino).kind else {
                return true;
            };
            if let Some(rest) = data.strip_prefix(b"#!") {
                let line = rest.split(|&c| c == b'\n').next().unwrap_or(rest);
                let line = &line[..line.len().min(254)];
                match line
                    .split(|c| c.is_ascii_whitespace())
                    .find(|w| !w.is_empty())
                {
                    Some(interp) => path = interp.to_vec(),
                    None => return true,
                }
            } else {
                let Some(interp) = crate::elf::interp_of(data) else {
                    return true;
                };
                let Ok(ino) = self.lookup(cwd, &interp, true) else {
                    return true;
                };
                return self.read_in(ino, host) != Err(PENDING);
            }
        }
        true
    }

    /// Counts changes to the tree, for hosts that save it when it changed.
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves an image from memory, or holds chunks back to test waiting.
    pub(crate) struct Served {
        pub bytes: Vec<u8>,
        pub hold: bool,
        pub asked: Vec<(u64, u32)>,
    }

    impl Host for Served {
        fn write(&mut self, _: i32, data: &[u8]) -> i64 {
            data.len() as i64
        }
        fn read(&mut self, _: i32, _: &mut [u8]) -> i64 {
            0
        }
        fn is_tty(&mut self, _: i32) -> bool {
            false
        }
        fn clock(&mut self, _: i32) -> Option<(i64, i64)> {
            Some((0, 0))
        }
        fn random(&mut self, buf: &mut [u8]) {
            buf.fill(1);
        }
        fn image_read(&mut self, offset: u64, len: u32) -> Option<Vec<u8>> {
            self.asked.push((offset, len));
            if self.hold {
                return None;
            }
            let at = offset as usize;
            self.bytes.get(at..at + len as usize).map(<[u8]>::to_vec)
        }
    }

    fn fast(data: &[u8]) -> Vec<u8> {
        ruzstd::encoding::compress_to_vec(data, ruzstd::encoding::CompressionLevel::Fastest)
    }

    fn sample() -> Fs {
        let mut fs = Fs::empty();
        fs.write_file(b"etc/motd", b"hello\n", 0o644).unwrap();
        let big: Vec<u8> = (0..700_000u32).map(|i| (i * 7 % 251) as u8).collect();
        fs.write_file(b"usr/lib/big.so", &big, 0o755).unwrap();
        fs.write_file(b"usr/lib/empty", b"", 0o600).unwrap();
        let lib = fs.lookup(ROOT, b"/usr/lib", true).unwrap();
        let big_ino = fs.lookup(ROOT, b"/usr/lib/big.so", true).unwrap();
        fs.link(lib, b"big2.so", big_ino).unwrap();
        fs.create(lib, b"link", NodeKind::Symlink(b"big.so".to_vec()), 0o777)
            .unwrap();
        fs
    }

    #[test]
    fn round_trip_on_demand() {
        let bytes = Image::build(&sample(), fast).unwrap();
        let end = Image::index_end(&bytes[..HEADER_LEN]).unwrap();
        let image = Image::open(&bytes[..end]).unwrap();
        assert_eq!(image.files(), 3);
        let mut fs = image.mount();
        // The minimal tree is still there, with the image over it.
        assert!(fs.lookup(ROOT, b"/dev/null", true).is_ok());
        let motd = fs.lookup(ROOT, b"/etc/motd", true).unwrap();
        assert!(matches!(
            fs.node(motd).kind,
            NodeKind::Stored { size: 6, .. }
        ));
        assert_eq!(fs.node(motd).size(), 6);
        assert_eq!(fs.node(motd).perm, 0o644);

        let mut host = Served {
            bytes,
            hold: true,
            asked: Vec::new(),
        };
        let big = fs.lookup(ROOT, b"/usr/lib/link", true).unwrap();
        assert_eq!(fs.read_in(big, &mut host), Err(PENDING));
        assert_eq!(host.asked.len(), 3, "every chunk asked for at once");
        host.hold = false;
        fs.read_in(big, &mut host).unwrap();
        let NodeKind::File(data) = &fs.node(big).kind else {
            panic!("not read")
        };
        assert_eq!(data.len(), 700_000);
        assert_eq!(data[699_999], (699_999u32 * 7 % 251) as u8);
        let other = fs.lookup(ROOT, b"/usr/lib/big2.so", true).unwrap();
        assert_eq!(other, big, "hard links stay one file");
        fs.read_in(motd, &mut host).unwrap();
        assert_eq!(fs.read_file(b"/etc/motd").unwrap(), b"hello\n");
        let empty = fs.lookup(ROOT, b"/usr/lib/empty", true).unwrap();
        fs.read_in(empty, &mut host).unwrap();
        assert_eq!(fs.read_file(b"/usr/lib/empty").unwrap(), b"");
        assert_eq!(fs.generation(), 0, "reading changes nothing");
    }

    #[test]
    fn rejects_damage() {
        let bytes = Image::build(&sample(), fast).unwrap();
        assert!(Image::open(&bytes[..10]).is_err());
        let mut bad = bytes.clone();
        bad[HEADER_LEN + 3] ^= 0xff;
        assert!(Image::open(&bad).is_err());
    }
}
