//! Filling an [`Fs`] from a tar archive: how file system images reach the
//! guest.
//!
//! Supports POSIX ustar, GNU long names (`L`/`K` entries) and pax extended
//! headers (`path`, `linkpath`, `mtime`): what GNU tar, bsdtar and most
//! tools produce. Regular files, directories, symbolic and hard links are
//! extracted; other entry types (devices, FIFOs) are skipped.

use std::fmt;

use crate::fs::{Fs, NodeKind, ROOT, Timespec};

/// A malformed archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TarError(pub String);

impl fmt::Display for TarError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid tar archive: {}", self.0)
    }
}

impl std::error::Error for TarError {}

fn err<T>(msg: impl Into<String>) -> Result<T, TarError> {
    Err(TarError(msg.into()))
}

/// An octal header field, which may be NUL- or space-terminated.
fn octal(field: &[u8]) -> Result<u64, TarError> {
    let digits: Vec<u8> = field
        .iter()
        .copied()
        .skip_while(|&c| c == b' ')
        .take_while(|&c| (b'0'..=b'7').contains(&c))
        .collect();
    if digits.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(std::str::from_utf8(&digits).unwrap(), 8)
        .or_else(|_| err("octal field out of range"))
}

/// A NUL-terminated header string.
fn string(field: &[u8]) -> Vec<u8> {
    let end = field.iter().position(|&c| c == 0).unwrap_or(field.len());
    field[..end].to_vec()
}

/// `path=value` records of a pax extended header.
fn pax_records(data: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut records = Vec::new();
    let mut rest = data;
    while let Some(space) = rest.iter().position(|&c| c == b' ') {
        let Some(len) = std::str::from_utf8(&rest[..space])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
        else {
            break;
        };
        if len == 0 || len > rest.len() {
            break;
        }
        let record = &rest[space + 1..len];
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        if let Some(eq) = record.iter().position(|&c| c == b'=') {
            records.push((record[..eq].to_vec(), record[eq + 1..].to_vec()));
        }
        rest = &rest[len..];
    }
    records
}

impl Fs {
    /// A file system with [`Fs::new`]'s minimal tree plus the contents of a
    /// tar archive.
    pub fn from_tar(archive: &[u8]) -> Result<Fs, TarError> {
        let mut fs = Fs::new();
        fs.extract_tar(archive)?;
        Ok(fs)
    }

    /// Extracts a tar archive into this file system, replacing files that
    /// exist. Paths are taken relative to the root.
    pub fn extract_tar(&mut self, archive: &[u8]) -> Result<(), TarError> {
        let mut at = 0;
        let mut long_name: Option<Vec<u8>> = None;
        let mut long_link: Option<Vec<u8>> = None;
        let mut pax_mtime: Option<i64> = None;
        // Directory times are applied at the end, as tar does: creating the
        // entries inside a directory changes its modification time.
        let mut dir_times = Vec::new();
        while at + 512 <= archive.len() {
            let header = &archive[at..at + 512];
            if header.iter().all(|&b| b == 0) {
                break; // end-of-archive marker
            }
            let size = octal(&header[124..136])? as usize;
            let data_start = at + 512;
            let Some(data) = archive.get(data_start..data_start + size) else {
                return err("entry data past the end of the archive");
            };
            at = data_start + size.next_multiple_of(512);

            let typeflag = header[156];
            match typeflag {
                b'L' => {
                    long_name = Some(string(data));
                    continue;
                }
                b'K' => {
                    long_link = Some(string(data));
                    continue;
                }
                b'x' => {
                    for (key, value) in pax_records(data) {
                        match key.as_slice() {
                            b"path" => long_name = Some(value),
                            b"linkpath" => long_link = Some(value),
                            b"mtime" => {
                                pax_mtime = std::str::from_utf8(&value)
                                    .ok()
                                    .and_then(|s| s.split('.').next()?.parse().ok());
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                b'g' => continue, // pax global header
                _ => {}
            }

            let mut name = long_name.take().unwrap_or_else(|| {
                let prefix = string(&header[345..500]);
                let base = string(&header[0..100]);
                if prefix.is_empty() || &header[257..262] != b"ustar" {
                    base
                } else {
                    [prefix, b"/".to_vec(), base].concat()
                }
            });
            let link = long_link
                .take()
                .unwrap_or_else(|| string(&header[157..257]));
            let perm = octal(&header[100..108])? as u32 & 0o7777;
            let mtime = pax_mtime.take().unwrap_or(octal(&header[136..148])? as i64);

            // Normalize: relative to the root, no "./" prefix.
            while let Some(rest) = name.strip_prefix(b"./") {
                name = rest.to_vec();
            }
            while name.first() == Some(&b'/') {
                name.remove(0);
            }
            let trimmed = name.strip_suffix(b"/").unwrap_or(&name).to_vec();
            if trimmed.is_empty() || trimmed == b"." {
                if typeflag == b'5' {
                    dir_times.push((
                        ROOT,
                        Timespec {
                            sec: mtime,
                            nsec: 0,
                        },
                    ));
                }
                continue;
            }
            if trimmed.split(|&c| c == b'/').any(|part| part == b"..") {
                return err(format!(
                    "entry escapes the root: {}",
                    String::from_utf8_lossy(&name)
                ));
            }

            let (dir_path, base) = match trimmed.iter().rposition(|&c| c == b'/') {
                Some(i) => (&trimmed[..i], &trimmed[i + 1..]),
                None => (&b""[..], &trimmed[..]),
            };
            let dir = self
                .mkdir_all(dir_path, 0o755)
                .or_else(|_| err("a parent path is not a directory"))?;
            let existing = self.lookup(dir, base, false).ok();

            let ino = match typeflag {
                b'5' => match existing {
                    Some(ino) if self.node(ino).is_dir() => ino,
                    _ => {
                        if existing.is_some() {
                            let _ = self.unlink(dir, base, false);
                        }
                        self.mkdir(dir, base, perm)
                            .or_else(|_| err("cannot create directory"))?
                    }
                },
                b'2' => {
                    if existing.is_some() {
                        let _ = self.unlink(dir, base, false);
                    }
                    self.create(dir, base, NodeKind::Symlink(link), 0o777)
                        .or_else(|_| err("cannot create symbolic link"))?
                }
                b'1' => {
                    let target = self.lookup(ROOT, &link, false).or_else(|_| {
                        err(format!(
                            "hard link to a missing file: {}",
                            String::from_utf8_lossy(&link)
                        ))
                    })?;
                    if existing.is_some() {
                        let _ = self.unlink(dir, base, false);
                    }
                    self.link(dir, base, target)
                        .or_else(|_| err("cannot create hard link"))?;
                    continue;
                }
                b'0' | 0 | b'7' => {
                    if existing.is_some() {
                        let _ = self.unlink(dir, base, false);
                    }
                    self.create(
                        dir,
                        base,
                        NodeKind::File(std::rc::Rc::new(data.to_vec())),
                        perm,
                    )
                    .or_else(|_| err("cannot create file"))?
                }
                _ => continue, // devices, FIFOs
            };
            let node = self.node_mut(ino);
            node.perm = if typeflag == b'2' { 0o777 } else { perm };
            node.uid = octal(&header[108..116])? as u32;
            node.gid = octal(&header[116..124])? as u32;
            let t = Timespec {
                sec: mtime,
                nsec: 0,
            };
            node.atime = t;
            node.mtime = t;
            node.ctime = t;
            if typeflag == b'5' {
                dir_times.push((ino, t));
            }
        }
        for (ino, t) in dir_times {
            let node = self.node_mut(ino);
            node.atime = t;
            node.mtime = t;
            node.ctime = t;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ustar header for `name` with `data`.
    fn entry(name: &str, typeflag: u8, data: &[u8], link: &str) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000755");
        h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        h[136..147].copy_from_slice(b"00000000144"); // mtime 100
        h[156] = typeflag;
        h[157..157 + link.len()].copy_from_slice(link.as_bytes());
        h[257..263].copy_from_slice(b"ustar\0");
        let mut out = h;
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(512), 0);
        out
    }

    #[test]
    fn extracts_files_dirs_and_links() {
        let mut archive = Vec::new();
        archive.extend(entry("./etc/", b'5', b"", ""));
        archive.extend(entry("./etc/motd", b'0', b"welcome\n", ""));
        archive.extend(entry("./bin/sh", b'2', b"", "busybox"));
        archive.extend(entry("./etc/issue", b'1', b"", "etc/motd"));
        archive.extend([0u8; 1024]);

        let fs = Fs::from_tar(&archive).unwrap();
        assert_eq!(fs.read_file(b"/etc/motd").unwrap(), b"welcome\n");
        assert_eq!(fs.read_file(b"/etc/issue").unwrap(), b"welcome\n");
        let sh = fs.lookup(ROOT, b"/bin/sh", false).unwrap();
        assert!(matches!(&fs.node(sh).kind, NodeKind::Symlink(t) if t == b"busybox"));
        let motd = fs.lookup(ROOT, b"/etc/motd", true).unwrap();
        assert_eq!(fs.node(motd).nlink, 2);
        assert_eq!(fs.node(motd).mtime.sec, 100);
        // The minimal tree is still there.
        assert!(fs.lookup(ROOT, b"/dev/null", true).is_ok());
    }

    #[test]
    fn long_names_and_bad_archives() {
        let long = "d/".repeat(80) + "file";
        let mut archive = entry("././@LongLink", b'L', long.as_bytes(), "");
        archive.extend(entry("truncated", b'0', b"x", ""));
        let fs = Fs::from_tar(&archive).unwrap();
        assert_eq!(fs.read_file(format!("/{long}").as_bytes()).unwrap(), b"x");

        let escape = entry("../evil", b'0', b"x", "");
        assert!(Fs::from_tar(&escape).is_err());
        let mut cut = entry("a", b'0', b"xyz", "");
        cut.truncate(514);
        assert!(Fs::from_tar(&cut).is_err());
    }
}
