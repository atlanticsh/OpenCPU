//! An in-memory file system: the guest's whole directory tree.
//!
//! Inodes live in a table and are referenced by number ([`Ino`]). A
//! directory maps names to inodes and remembers its parent; several names
//! may point to the same file (hard links). Files keep their contents in
//! memory. Device files (`/dev/null`, `/dev/tty`…) have no contents: reads
//! and writes on them are handled by the system calls.
//!
//! Permission bits are checked as Linux checks them, for the user the
//! running system call acts as ([`Fs::who`], set by the process around each
//! call; the host's own calls act as root): searching a directory needs its
//! `x` bit, and [`Fs::permitted`] answers the rest for the system calls.
//! New inodes belong to that user.

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::errno::*;

/// An inode number. The root directory is [`ROOT`].
pub type Ino = usize;

/// The root directory's inode.
pub const ROOT: Ino = 1;

/// A time as seconds and nanoseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: i64,
}

/// Special files whose behavior the system calls provide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// `/dev/null`: reads see end of file, writes are discarded.
    Null,
    /// `/dev/zero`: reads see zeros.
    Zero,
    /// `/dev/random` and `/dev/urandom`.
    Random,
    /// `/dev/tty`: the process's terminal.
    Tty,
    /// `/dev/ptmx`: opening it makes a new pseudo-terminal.
    Ptmx,
    /// `/dev/pts/N`: the terminal side of pseudo-terminal `N`.
    PtySlave(u32),
}

impl Device {
    /// The `(major, minor)` device numbers Linux uses.
    pub const fn numbers(self) -> (u32, u32) {
        match self {
            Device::Null => (1, 3),
            Device::Zero => (1, 5),
            Device::Random => (1, 9),
            Device::Tty => (5, 0),
            Device::Ptmx => (5, 2),
            Device::PtySlave(n) => (136 + (n >> 20), n & 0xf_ffff),
        }
    }
}

/// What an inode is.
#[derive(Clone, Debug)]
pub enum NodeKind {
    /// Shared with the `mmap`s of the file, and copied when written while
    /// mapped.
    File(Rc<Vec<u8>>),
    Dir {
        entries: BTreeMap<Vec<u8>, Ino>,
        parent: Ino,
    },
    Symlink(Vec<u8>),
    /// A file of the image the tree was mounted from, not read yet: it
    /// becomes [`File`](Self::File) when opened (see [`crate::Image`]).
    Stored {
        entry: u32,
        size: u64,
    },
    Device(Device),
    /// A Unix socket bound to this path; the socket itself is found
    /// through the process's socket names.
    Socket,
}

/// An inode: what it is, plus its metadata.
#[derive(Clone, Debug)]
pub struct Node {
    pub kind: NodeKind,
    /// Permission bits (`0o755`…), without the file type.
    pub perm: u32,
    pub uid: u32,
    pub gid: u32,
    /// Number of names (hard links) pointing to it.
    pub nlink: u32,
    pub atime: Timespec,
    pub mtime: Timespec,
    pub ctime: Timespec,
}

// Bits of `st_mode` beyond the permissions.
pub const S_ISUID: u32 = 0o4000;
pub const S_ISGID: u32 = 0o2000;
pub const S_ISVTX: u32 = 0o1000;

// Access a permission check asks for.
pub const MAY_EXEC: u32 = 1;
pub const MAY_WRITE: u32 = 2;
pub const MAY_READ: u32 = 4;

/// Who a file system operation acts for: the file system user and group
/// ids of a process (`fsuid`, `fsgid`) and its supplementary groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Who {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
}

impl Who {
    /// The superuser, who passes every check but the execute bits.
    pub fn root() -> Who {
        Who::default()
    }

    /// A user with one group, as a login gives them.
    pub fn user(uid: u32, gid: u32) -> Who {
        Who {
            uid,
            gid,
            groups: vec![gid],
        }
    }

    pub fn in_group(&self, gid: u32) -> bool {
        self.gid == gid || self.groups.contains(&gid)
    }
}

// File type bits of `st_mode`.
pub const S_IFREG: u32 = 0o100000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFSOCK: u32 = 0o140000;

impl Node {
    /// `st_mode`: file type and permissions.
    pub fn mode(&self) -> u32 {
        let kind = match self.kind {
            NodeKind::File(_) | NodeKind::Stored { .. } => S_IFREG,
            NodeKind::Dir { .. } => S_IFDIR,
            NodeKind::Symlink(_) => S_IFLNK,
            NodeKind::Device(_) => S_IFCHR,
            NodeKind::Socket => S_IFSOCK,
        };
        kind | self.perm
    }

    /// `st_size`.
    pub fn size(&self) -> u64 {
        match &self.kind {
            NodeKind::File(data) => data.len() as u64,
            NodeKind::Stored { size, .. } => *size,
            NodeKind::Symlink(data) => data.len() as u64,
            // As tmpfs reports it: 20 bytes per entry, counting . and ..
            NodeKind::Dir { entries, .. } => (entries.len() as u64 + 2) * 20,
            NodeKind::Device(_) | NodeKind::Socket => 0,
        }
    }

    /// `d_type` for `getdents64`.
    pub fn dirent_type(&self) -> u8 {
        match self.kind {
            NodeKind::File(_) | NodeKind::Stored { .. } => 8, // DT_REG
            NodeKind::Dir { .. } => 4,                        // DT_DIR
            NodeKind::Symlink(_) => 10,                       // DT_LNK
            NodeKind::Device(_) => 2,                         // DT_CHR
            NodeKind::Socket => 12,                           // DT_SOCK
        }
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Dir { .. })
    }

    /// Whether `who` may access this inode as `mask` asks ([`MAY_READ`],
    /// [`MAY_WRITE`], [`MAY_EXEC`]), by its owner, group and other bits.
    /// Root may do anything but execute a file no one may execute.
    pub fn permitted(&self, who: &Who, mask: u32) -> bool {
        if who.uid == 0 {
            return mask & MAY_EXEC == 0 || self.is_dir() || self.perm & 0o111 != 0;
        }
        let bits = if who.uid == self.uid {
            self.perm >> 6
        } else if who.in_group(self.gid) {
            self.perm >> 3
        } else {
            self.perm
        } & 7;
        bits & mask == mask
    }
}

/// Symbolic links followed in one lookup before giving up with `ELOOP`.
const MAX_SYMLINKS: usize = 40;
/// Longest path accepted (`PATH_MAX`).
pub const PATH_MAX: usize = 4096;
/// Longest file name accepted (`NAME_MAX`).
const NAME_MAX: usize = 255;

/// The guest's file system.
#[derive(Clone, Debug)]
pub struct Fs {
    /// Indexed by [`Ino`]; slot 0 is unused so that inode numbers start at 1.
    nodes: Vec<Option<Node>>,
    /// The time new inodes are stamped with, set by the process from the
    /// host's clock before each change.
    pub(crate) now: Timespec,
    /// The image the tree was mounted from.
    pub(crate) image: Option<crate::image::Store>,
    /// Bumped by every change (see [`generation`](Self::generation)).
    pub(crate) generation: u64,
    /// Who the operations act for: permission checks and the owner of
    /// new inodes. Root unless a system call is running.
    pub who: Who,
    /// The file the last read from the image waits for (its pieces are on
    /// their way): what a machine reports it waits on.
    pub(crate) pending: Option<Ino>,
    /// Files read in from the image, when a machine records them.
    pub(crate) loads: Option<Vec<crate::process::ImageLoad>>,
    /// The process a read from the image is for, while a system call runs.
    pub(crate) reader: Option<u32>,
}

impl Default for Fs {
    fn default() -> Fs {
        Fs::new()
    }
}

impl Fs {
    /// An empty root directory.
    pub fn empty() -> Fs {
        let root = Node {
            kind: NodeKind::Dir {
                entries: BTreeMap::new(),
                parent: ROOT,
            },
            perm: 0o755,
            uid: 0,
            gid: 0,
            nlink: 2,
            atime: Timespec::default(),
            mtime: Timespec::default(),
            ctime: Timespec::default(),
        };
        Fs {
            nodes: vec![None, Some(root)],
            now: Timespec::default(),
            image: None,
            generation: 0,
            who: Who::root(),
            pending: None,
            loads: None,
            reader: None,
        }
    }

    /// The minimal tree every process gets: `/dev` with `null`, `zero`,
    /// `random`, `urandom`, `tty`, `ptmx` and `pts`, a world-writable
    /// `/tmp`, `/root`, `/home/user` (the user's, uid 1000),
    /// `/etc/passwd` and `/etc/group` with those two users,
    /// `/etc/resolv.conf` and `/etc/hosts` for the network, and `/proc`
    /// (filled by the process: see `procfs`).
    pub fn new() -> Fs {
        let mut fs = Fs::empty();
        let dev = fs.mkdir(ROOT, b"dev", 0o755).expect("fresh tree");
        for (name, device) in [
            (&b"null"[..], Device::Null),
            (b"zero", Device::Zero),
            (b"random", Device::Random),
            (b"urandom", Device::Random),
            (b"tty", Device::Tty),
            (b"ptmx", Device::Ptmx),
        ] {
            fs.create(dev, name, NodeKind::Device(device), 0o666)
                .expect("fresh tree");
        }
        fs.mkdir(dev, b"pts", 0o755).expect("fresh tree");
        fs.mkdir(ROOT, b"tmp", 0o1777).expect("fresh tree");
        fs.mkdir(ROOT, b"root", 0o700).expect("fresh tree");
        let home = fs.mkdir(ROOT, b"home", 0o755).expect("fresh tree");
        let user = fs.mkdir(home, b"user", 0o755).expect("fresh tree");
        let node = fs.node_mut(user);
        node.uid = crate::process::UID as u32;
        node.gid = crate::process::UID as u32;
        // The network's names: qemu's user-mode DNS address (which the host
        // answers through its own resolver) and this machine's names.
        let etc = fs.mkdir(ROOT, b"etc", 0o755).expect("fresh tree");
        for (name, text) in [
            (&b"resolv.conf"[..], &b"nameserver 10.0.2.3\n"[..]),
            (b"hosts", b"127.0.0.1\tlocalhost\n::1\t\tlocalhost\n"),
            (
                b"passwd",
                b"root:x:0:0:root:/root:/bin/sh\nuser:x:1000:1000:user:/home/user:/bin/sh\n",
            ),
            (b"group", b"root:x:0:root\nuser:x:1000:user\n"),
        ] {
            fs.create(etc, name, NodeKind::File(Rc::new(text.to_vec())), 0o644)
                .expect("fresh tree");
        }
        let proc = fs.mkdir(ROOT, b"proc", 0o555).expect("fresh tree");
        crate::procfs::populate(&mut fs, proc);
        fs
    }

    /// The inode `ino`.
    ///
    /// # Panics
    ///
    /// If `ino` does not exist.
    pub fn node(&self, ino: Ino) -> &Node {
        self.nodes[ino].as_ref().expect("live inode")
    }

    /// Whether inode `ino` exists.
    pub(crate) fn exists(&self, ino: Ino) -> bool {
        self.nodes.get(ino).is_some_and(Option::is_some)
    }

    pub(crate) fn node_mut(&mut self, ino: Ino) -> &mut Node {
        self.generation += 1;
        self.nodes[ino].as_mut().expect("live inode")
    }

    /// Drops inode `ino`, which has no name left and which nothing may
    /// refer to again (a `/proc` placeholder of a reaped process).
    pub(crate) fn forget(&mut self, ino: Ino) {
        if self.nodes[ino].as_ref().is_some_and(|n| n.nlink == 0) {
            self.nodes[ino] = None;
        }
    }

    /// Replaces what `ino` holds without counting it as a change (a file
    /// read from the image).
    pub(crate) fn set_kind_quietly(&mut self, ino: Ino, kind: NodeKind) {
        self.nodes[ino].as_mut().expect("live inode").kind = kind;
    }

    fn entries(&self, dir: Ino) -> Result<&BTreeMap<Vec<u8>, Ino>, i64> {
        match &self.node(dir).kind {
            NodeKind::Dir { entries, .. } => Ok(entries),
            _ => Err(ENOTDIR),
        }
    }

    fn entries_mut(&mut self, dir: Ino) -> Result<&mut BTreeMap<Vec<u8>, Ino>, i64> {
        match &mut self.node_mut(dir).kind {
            NodeKind::Dir { entries, .. } => Ok(entries),
            _ => Err(ENOTDIR),
        }
    }

    /// The parent of directory `dir` (the root is its own parent).
    pub fn parent(&self, dir: Ino) -> Ino {
        match self.node(dir).kind {
            NodeKind::Dir { parent, .. } => parent,
            _ => dir,
        }
    }

    /// Names in a directory, in order, without `.` and `..`.
    pub fn list(&self, dir: Ino) -> Result<Vec<(Vec<u8>, Ino)>, i64> {
        Ok(self
            .entries(dir)?
            .iter()
            .map(|(name, &ino)| (name.clone(), ino))
            .collect())
    }

    fn touch(&mut self, ino: Ino) {
        let now = self.now;
        let node = self.node_mut(ino);
        node.mtime = now;
        node.ctime = now;
    }

    /// Adds a new inode named `name` in `dir`.
    pub fn create(&mut self, dir: Ino, name: &[u8], kind: NodeKind, perm: u32) -> Result<Ino, i64> {
        check_name(name)?;
        if self.entries(dir)?.contains_key(name) {
            return Err(EEXIST);
        }
        let is_dir = matches!(kind, NodeKind::Dir { .. });
        // A set-group-ID directory gives new inodes its group, and new
        // directories its set-group-ID bit.
        let parent = self.node(dir);
        let (gid, perm) = if parent.perm & S_ISGID != 0 {
            (parent.gid, perm | if is_dir { S_ISGID } else { 0 })
        } else {
            (self.who.gid, perm)
        };
        let node = Node {
            kind,
            perm: perm & 0o7777,
            uid: self.who.uid,
            gid,
            nlink: if is_dir { 2 } else { 1 },
            atime: self.now,
            mtime: self.now,
            ctime: self.now,
        };
        let ino = self.nodes.len();
        self.nodes.push(Some(node));
        self.generation += 1;
        self.entries_mut(dir)?.insert(name.to_vec(), ino);
        if is_dir {
            self.node_mut(dir).nlink += 1;
        }
        self.touch(dir);
        Ok(ino)
    }

    /// Adds a new inode with no name, such as a file that is only reachable
    /// through the descriptor that opens it.
    pub(crate) fn create_unnamed(&mut self, kind: NodeKind, perm: u32) -> Ino {
        let node = Node {
            kind,
            perm: perm & 0o7777,
            uid: self.who.uid,
            gid: self.who.gid,
            nlink: 0,
            atime: self.now,
            mtime: self.now,
            ctime: self.now,
        };
        self.nodes.push(Some(node));
        self.generation += 1;
        self.nodes.len() - 1
    }

    /// Creates a directory `name` in `dir`.
    pub fn mkdir(&mut self, dir: Ino, name: &[u8], perm: u32) -> Result<Ino, i64> {
        let kind = NodeKind::Dir {
            entries: BTreeMap::new(),
            parent: dir,
        };
        self.create(dir, name, kind, perm)
    }

    /// Adds a name for an existing inode (a hard link). Not for directories.
    pub fn link(&mut self, dir: Ino, name: &[u8], target: Ino) -> Result<(), i64> {
        check_name(name)?;
        if self.node(target).is_dir() {
            return Err(EPERM);
        }
        if self.entries(dir)?.contains_key(name) {
            return Err(EEXIST);
        }
        self.entries_mut(dir)?.insert(name.to_vec(), target);
        self.node_mut(target).nlink += 1;
        self.touch(dir);
        let now = self.now;
        self.node_mut(target).ctime = now;
        Ok(())
    }

    /// Removes the name `name` from `dir`. `rmdir` selects directories (which
    /// must be empty) instead of other files.
    pub fn unlink(&mut self, dir: Ino, name: &[u8], rmdir: bool) -> Result<(), i64> {
        if name == b"." || name == b".." {
            return Err(if rmdir { EINVAL } else { EISDIR });
        }
        let ino = *self.entries(dir)?.get(name).ok_or(ENOENT)?;
        let node = self.node(ino);
        match (&node.kind, rmdir) {
            (NodeKind::Dir { entries, .. }, true) if !entries.is_empty() => return Err(ENOTEMPTY),
            (NodeKind::Dir { .. }, false) => return Err(EISDIR),
            (NodeKind::Dir { .. }, true) => {}
            (_, true) => return Err(ENOTDIR),
            (_, false) => {}
        }
        let is_dir = node.is_dir();
        self.entries_mut(dir)?.remove(name);
        if is_dir {
            self.node_mut(dir).nlink -= 1;
            self.node_mut(ino).nlink = 0;
        } else {
            self.node_mut(ino).nlink -= 1;
        }
        let now = self.now;
        self.node_mut(ino).ctime = now;
        self.touch(dir);
        // The inode stays in the table: an open file keeps working after
        // its last name is gone, as on Linux.
        Ok(())
    }

    /// Moves `old_dir/old_name` to `new_dir/new_name`, replacing a file there
    /// (or an empty directory, if the source is a directory).
    pub fn rename(
        &mut self,
        old_dir: Ino,
        old_name: &[u8],
        new_dir: Ino,
        new_name: &[u8],
        no_replace: bool,
    ) -> Result<(), i64> {
        check_name(new_name)?;
        if [old_name, new_name]
            .iter()
            .any(|n| *n == b"." || *n == b"..")
        {
            return Err(EINVAL);
        }
        let ino = *self.entries(old_dir)?.get(old_name).ok_or(ENOENT)?;
        let moving_dir = self.node(ino).is_dir();
        if moving_dir && self.is_ancestor(ino, new_dir) {
            return Err(EINVAL); // into itself
        }
        if let Some(&existing) = self.entries(new_dir)?.get(new_name) {
            if existing == ino {
                return Ok(());
            }
            if no_replace {
                return Err(EEXIST);
            }
            match (moving_dir, self.node(existing).is_dir()) {
                (true, true) => self.unlink(new_dir, new_name, true)?,
                (false, false) => self.unlink(new_dir, new_name, false)?,
                (true, false) => return Err(ENOTDIR),
                (false, true) => return Err(EISDIR),
            }
        }
        self.entries_mut(old_dir)?.remove(old_name);
        self.entries_mut(new_dir)?.insert(new_name.to_vec(), ino);
        if moving_dir && old_dir != new_dir {
            if let NodeKind::Dir { parent, .. } = &mut self.node_mut(ino).kind {
                *parent = new_dir;
            }
            self.node_mut(old_dir).nlink -= 1;
            self.node_mut(new_dir).nlink += 1;
        }
        let now = self.now;
        self.node_mut(ino).ctime = now;
        self.touch(old_dir);
        self.touch(new_dir);
        Ok(())
    }

    /// `true` if `dir` is `ancestor` or lies below it.
    fn is_ancestor(&self, ancestor: Ino, mut dir: Ino) -> bool {
        loop {
            if dir == ancestor {
                return true;
            }
            let parent = self.parent(dir);
            if parent == dir {
                return false;
            }
            dir = parent;
        }
    }

    /// Resolves `path` starting at directory `start` (absolute paths start at
    /// the root). The last component is followed if it is a symbolic link
    /// and `follow` is set.
    pub fn lookup(&self, start: Ino, path: &[u8], follow: bool) -> Result<Ino, i64> {
        let mut links = 0;
        self.walk(start, path, follow, &mut links)
    }

    fn walk(&self, start: Ino, path: &[u8], follow: bool, links: &mut usize) -> Result<Ino, i64> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        if path.len() >= PATH_MAX {
            return Err(ENAMETOOLONG);
        }
        let mut dir = if path[0] == b'/' { ROOT } else { start };
        let must_be_dir = path.ends_with(b"/");
        let parts: Vec<&[u8]> = path
            .split(|&c| c == b'/')
            .filter(|p| !p.is_empty())
            .collect();
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            if !self.node(dir).is_dir() {
                return Err(ENOTDIR);
            }
            if !self.node(dir).permitted(&self.who, MAY_EXEC) {
                return Err(EACCES);
            }
            let next = match *part {
                b"." => dir,
                b".." => self.parent(dir),
                name => {
                    if name.len() > NAME_MAX {
                        return Err(ENAMETOOLONG);
                    }
                    *self.entries(dir)?.get(name).ok_or(ENOENT)?
                }
            };
            if let NodeKind::Symlink(target) = &self.node(next).kind
                && (!last || follow || must_be_dir)
            {
                *links += 1;
                if *links > MAX_SYMLINKS {
                    return Err(ELOOP);
                }
                dir = self.walk(dir, target, true, links)?;
            } else {
                dir = next;
            }
        }
        if must_be_dir && !self.node(dir).is_dir() {
            return Err(ENOTDIR);
        }
        Ok(dir)
    }

    /// Splits `path` into the directory that holds its last component and
    /// that component's name, for calls that create or remove names. Fails
    /// with `ENOENT` for paths like `/` or `..` that name no entry.
    pub fn lookup_parent(&self, start: Ino, path: &[u8]) -> Result<(Ino, Vec<u8>), i64> {
        if path.is_empty() {
            return Err(ENOENT);
        }
        let trimmed = trim_trailing_slashes(path);
        let (dir_part, name) = match trimmed.iter().rposition(|&c| c == b'/') {
            Some(0) => (&b"/"[..], &trimmed[1..]),
            Some(i) => (&trimmed[..i], &trimmed[i + 1..]),
            None => (&b"."[..], trimmed),
        };
        let dir = self.lookup(start, dir_part, true)?;
        if !self.node(dir).is_dir() {
            return Err(ENOTDIR);
        }
        if !self.node(dir).permitted(&self.who, MAY_EXEC) {
            return Err(EACCES);
        }
        if name.is_empty() {
            return Err(EEXIST); // the root
        }
        Ok((dir, name.to_vec()))
    }

    /// An absolute path of inode `ino`; for a file, the tree is searched
    /// (with hard links, any one of its names).
    pub fn path_of_node(&self, ino: Ino) -> Vec<u8> {
        if self.node(ino).is_dir() {
            return self.path_of(ino);
        }
        // Files do not know their directory: search the tree.
        let mut dirs = vec![ROOT];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = self.entries(dir) else {
                continue;
            };
            for (name, &child) in entries.iter() {
                if child == ino {
                    let mut path = self.path_of(dir);
                    if path != b"/" {
                        path.push(b'/');
                    }
                    path.extend_from_slice(name);
                    return path;
                }
                if self.node(child).is_dir() && name != b"." && name != b".." {
                    dirs.push(child);
                }
            }
        }
        b"(deleted)".to_vec()
    }

    /// A directory holding `ino` and its name there (for a file with
    /// several names, any one), if it has one.
    pub fn name_of(&self, ino: Ino) -> Option<(Ino, Vec<u8>)> {
        if ino == ROOT {
            return None;
        }
        if self.node(ino).is_dir() {
            let parent = self.parent(ino);
            let (name, _) = self
                .entries(parent)
                .ok()?
                .iter()
                .find(|&(_, &i)| i == ino)?;
            return Some((parent, name.clone()));
        }
        let mut dirs = vec![ROOT];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = self.entries(dir) else {
                continue;
            };
            for (name, &child) in entries.iter() {
                if child == ino {
                    return Some((dir, name.clone()));
                }
                if self.node(child).is_dir() {
                    dirs.push(child);
                }
            }
        }
        None
    }

    /// The absolute path of directory `dir`.
    pub fn path_of(&self, dir: Ino) -> Vec<u8> {
        let mut parts = Vec::new();
        let mut cur = dir;
        while cur != ROOT {
            let parent = self.parent(cur);
            let Some((name, _)) = self
                .entries(parent)
                .ok()
                .and_then(|e| e.iter().find(|&(_, &ino)| ino == cur))
            else {
                break; // removed directory
            };
            parts.push(name.clone());
            cur = parent;
        }
        let mut path = Vec::new();
        for part in parts.iter().rev() {
            path.push(b'/');
            path.extend_from_slice(part);
        }
        if path.is_empty() {
            path.push(b'/');
        }
        path
    }

    /// Creates the directories of `path` that do not exist yet (`mkdir -p`).
    pub fn mkdir_all(&mut self, path: &[u8], perm: u32) -> Result<Ino, i64> {
        let mut dir = ROOT;
        for part in path.split(|&c| c == b'/').filter(|p| !p.is_empty()) {
            dir = match self.entries(dir)?.get(part) {
                Some(&ino) => ino,
                None => self.mkdir(dir, part, perm)?,
            };
        }
        Ok(dir)
    }

    /// Writes a whole file at `path`, creating missing directories.
    pub fn write_file(&mut self, path: &[u8], data: &[u8], perm: u32) -> Result<Ino, i64> {
        let (dir_path, name) = match path.iter().rposition(|&c| c == b'/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => (&b""[..], path),
        };
        let dir = self.mkdir_all(dir_path, 0o755)?;
        match self.entries(dir)?.get(name) {
            Some(&ino) => {
                self.node_mut(ino).kind = NodeKind::File(Rc::new(data.to_vec()));
                self.node_mut(ino).perm = perm;
                Ok(ino)
            }
            None => self.create(dir, name, NodeKind::File(Rc::new(data.to_vec())), perm),
        }
    }

    /// Reads a whole file at an absolute `path`. A file still in the
    /// image ([`NodeKind::Stored`]) is `EAGAIN`: it must be read in first
    /// ([`prepare_program`](Self::prepare_program)).
    pub fn read_file(&self, path: &[u8]) -> Result<&[u8], i64> {
        match &self.node(self.lookup(ROOT, path, true)?).kind {
            NodeKind::File(data) => Ok(data),
            NodeKind::Stored { .. } => Err(EAGAIN),
            NodeKind::Dir { .. } => Err(EISDIR),
            _ => Err(EINVAL),
        }
    }
}

fn check_name(name: &[u8]) -> Result<(), i64> {
    if name.is_empty() || name.contains(&b'/') {
        return Err(ENOENT);
    }
    if name.len() > NAME_MAX {
        return Err(ENAMETOOLONG);
    }
    Ok(())
}

fn trim_trailing_slashes(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && path[end - 1] == b'/' {
        end -= 1;
    }
    &path[..end]
}

// ---- Snapshots ----------------------------------------------------------

use crate::memory::{load_blob, save_blob};
use crate::snapshot::{Reader, Result as SnapResult, SnapshotError, Writer};

fn save_time(w: &mut Writer, t: Timespec) {
    w.i64(t.sec);
    w.i64(t.nsec);
}

fn load_time(r: &mut Reader) -> SnapResult<Timespec> {
    Ok(Timespec {
        sec: r.i64()?,
        nsec: r.i64()?,
    })
}

impl Fs {
    /// Saves the tree alone (no processes), to mount again later with
    /// [`load_files`](Self::load_files): how a browser keeps a user's
    /// files between visits. Over an image, files still as in the image
    /// are saved by number, so this holds what changed plus the tree's
    /// names, about a hundred bytes per file.
    pub fn save_files(&self) -> Vec<u8> {
        // What processes put in `/proc` is theirs: a new system makes it
        // again.
        let mut tree = self.clone();
        crate::procfs::clear(&mut tree);
        let mut w = crate::snapshot::begin(&tree, crate::snapshot::FILES);
        tree.save_nodes(&mut w, true)
            .expect("a tree alone always saves");
        w.buf
    }

    /// Mounts a tree saved by [`save_files`](Self::save_files), over the
    /// image it was made over if any (the same image:
    /// [`SnapshotError::NeedsImage`] otherwise).
    pub fn load_files(data: &[u8], image: Option<&crate::Image>) -> Result<Fs, SnapshotError> {
        let data = crate::snapshot::unpack(data)?;
        let r = &mut crate::snapshot::begin_read(&data, image, crate::snapshot::FILES)?;
        let mut fs = Fs::load(r)?;
        if !r.at_end() {
            return Err(SnapshotError::Format("trailing bytes".into()));
        }
        fs.image = r.image.take();
        Ok(fs)
    }

    /// Writes every node; file contents mapped in memory are written once.
    pub(crate) fn save(&self, w: &mut Writer) -> SnapResult<()> {
        self.save_nodes(w, false)
    }

    /// `named_only`: without processes, files with no name left (removed,
    /// or `/proc` views made for an `open`) are of no use.
    fn save_nodes(&self, w: &mut Writer, named_only: bool) -> SnapResult<()> {
        save_time(w, self.now);
        w.usize(self.nodes.len());
        for (ino, node) in self.nodes.iter().enumerate() {
            let Some(n) = node
                .as_ref()
                .filter(|n| !named_only || n.nlink > 0 || ino == ROOT)
            else {
                w.u8(0);
                continue;
            };
            match &n.kind {
                NodeKind::File(data) => match w.unchanged.get(&(Rc::as_ptr(data) as usize)) {
                    // Still as in the image: saved by number, read again
                    // when opened.
                    Some(&(entry, size)) => {
                        w.u8(6);
                        w.u32(entry);
                        w.u64(size);
                    }
                    None => {
                        w.u8(1);
                        save_blob(w, data)?;
                    }
                },
                NodeKind::Stored { entry, size } => {
                    w.u8(6);
                    w.u32(*entry);
                    w.u64(*size);
                }
                NodeKind::Dir { entries, parent } => {
                    w.u8(2);
                    w.usize(*parent);
                    w.usize(entries.len());
                    for (name, ino) in entries {
                        w.bytes(name);
                        w.usize(*ino);
                    }
                }
                NodeKind::Symlink(target) => {
                    w.u8(3);
                    w.bytes(target);
                }
                NodeKind::Device(d) => {
                    w.u8(4);
                    w.u8(match d {
                        Device::Null => 0,
                        Device::Zero => 1,
                        Device::Random => 2,
                        Device::Tty => 3,
                        Device::Ptmx => 4,
                        // Only the name: a restored system has no
                        // terminal behind it, and drops it (see `pty`).
                        Device::PtySlave(_) => 5,
                    });
                    if let Device::PtySlave(n) = d {
                        w.u32(*n);
                    }
                }
                NodeKind::Socket => w.u8(5),
            }
            w.u32(n.perm);
            w.u32(n.uid);
            w.u32(n.gid);
            w.u32(n.nlink);
            save_time(w, n.atime);
            save_time(w, n.mtime);
            save_time(w, n.ctime);
        }
        Ok(())
    }

    pub(crate) fn load(r: &mut Reader) -> SnapResult<Fs> {
        let bad = || SnapshotError::Format("bad file system node".into());
        let now = load_time(r)?;
        let count = r.len()?;
        let mut nodes = Vec::with_capacity(count);
        for _ in 0..count {
            let kind = match r.u8()? {
                0 => {
                    nodes.push(None);
                    continue;
                }
                1 => NodeKind::File(load_blob(r)?),
                2 => {
                    let parent = r.usize()?;
                    let mut entries = BTreeMap::new();
                    for _ in 0..r.len()? {
                        let name = r.bytes()?;
                        entries.insert(name, r.usize()?);
                    }
                    NodeKind::Dir { entries, parent }
                }
                3 => NodeKind::Symlink(r.bytes()?),
                4 => NodeKind::Device(match r.u8()? {
                    0 => Device::Null,
                    1 => Device::Zero,
                    2 => Device::Random,
                    3 => Device::Tty,
                    4 => Device::Ptmx,
                    5 => Device::PtySlave(r.u32()?),
                    _ => return Err(bad()),
                }),
                5 => NodeKind::Socket,
                6 => {
                    let entry = r.u32()?;
                    let size = r.u64()?;
                    if !r.has_image_entry(entry, size) {
                        return Err(bad());
                    }
                    NodeKind::Stored { entry, size }
                }
                _ => return Err(bad()),
            };
            nodes.push(Some(Node {
                kind,
                perm: r.u32()?,
                uid: r.u32()?,
                gid: r.u32()?,
                nlink: r.u32()?,
                atime: load_time(r)?,
                mtime: load_time(r)?,
                ctime: load_time(r)?,
            }));
        }
        Ok(Fs {
            nodes,
            now,
            // Set by the caller, once everything that reads from the
            // image is loaded.
            image: None,
            generation: 0,
            who: Who::root(),
            pending: None,
            loads: None,
            reader: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_lookup_and_remove() {
        let mut fs = Fs::new();
        let home = fs.lookup(ROOT, b"/home", true).unwrap();
        let docs = fs.mkdir(home, b"docs", 0o755).unwrap();
        fs.write_file(b"/home/docs/a.txt", b"hi", 0o644).unwrap();
        let a = fs
            .lookup(ROOT, b"/home/./docs/../docs/a.txt", true)
            .unwrap();
        assert_eq!(fs.node(a).size(), 2);
        assert_eq!(fs.lookup(docs, b"a.txt/", true), Err(ENOTDIR));
        assert_eq!(fs.lookup(ROOT, b"/nope/a", true), Err(ENOENT));
        assert_eq!(fs.unlink(home, b"docs", true), Err(ENOTEMPTY));
        fs.unlink(docs, b"a.txt", false).unwrap();
        fs.unlink(home, b"docs", true).unwrap();
        assert_eq!(fs.lookup(ROOT, b"/home/docs", true), Err(ENOENT));
        assert_eq!(fs.path_of(home), b"/home");
    }

    #[test]
    fn symlinks_and_loops() {
        let mut fs = Fs::new();
        fs.write_file(b"/etc/motd", b"welcome", 0o644).unwrap();
        let etc = fs.lookup(ROOT, b"/etc", true).unwrap();
        fs.create(etc, b"link", NodeKind::Symlink(b"motd".to_vec()), 0o777)
            .unwrap();
        fs.create(ROOT, b"e", NodeKind::Symlink(b"/etc".to_vec()), 0o777)
            .unwrap();
        let motd = fs.lookup(ROOT, b"/etc/motd", true).unwrap();
        assert_eq!(fs.lookup(ROOT, b"/e/link", true), Ok(motd));
        let link = fs.lookup(ROOT, b"/e/link", false).unwrap();
        assert!(matches!(fs.node(link).kind, NodeKind::Symlink(_)));
        fs.create(ROOT, b"loop", NodeKind::Symlink(b"/loop".to_vec()), 0o777)
            .unwrap();
        assert_eq!(fs.lookup(ROOT, b"/loop", true), Err(ELOOP));
    }

    #[test]
    fn rename_and_links() {
        let mut fs = Fs::new();
        let tmp = fs.lookup(ROOT, b"/tmp", true).unwrap();
        let a = fs.write_file(b"/tmp/a", b"1", 0o644).unwrap();
        fs.link(tmp, b"b", a).unwrap();
        assert_eq!(fs.node(a).nlink, 2);
        fs.write_file(b"/tmp/c", b"2", 0o644).unwrap();
        fs.rename(tmp, b"a", tmp, b"c", false).unwrap(); // replaces c
        assert_eq!(fs.lookup(ROOT, b"/tmp/c", true), Ok(a));
        assert_eq!(fs.lookup(ROOT, b"/tmp/a", true), Err(ENOENT));
        let d = fs.mkdir(tmp, b"d", 0o755).unwrap();
        assert_eq!(fs.rename(tmp, b"d", d, b"inside", false), Err(EINVAL));
        let home = fs.lookup(ROOT, b"/home", true).unwrap();
        fs.rename(tmp, b"d", home, b"d2", false).unwrap();
        assert_eq!(fs.parent(d), home);
        assert_eq!(
            fs.lookup_parent(ROOT, b"/home/d2/x/").unwrap(),
            (d, b"x".to_vec())
        );
    }
}
