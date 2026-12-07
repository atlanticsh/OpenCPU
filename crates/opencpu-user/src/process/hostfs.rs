//! The host's file API: reading and changing a machine's files without a
//! program, acting as a user, and watching them.
//!
//! Each operation runs through the same checks and `inotify` reports as
//! the system calls it stands for (`open`, `mkdir`, `getdents64`, `stat`,
//! `unlink`/`rmdir`, `rename`, `chmod`), with [`Fs::who`] set to the user
//! it acts for: a guest program watching a directory sees the host's
//! changes, and the host gets Linux's errors (`EACCES`, `ENOENT`,
//! `ENOTDIR`…). Paths are absolute; a relative one starts at `/`. Files
//! still in the image are read through the host: until their pieces are
//! here, the call fails with `PENDING` ([`is_pending`](crate::is_pending));
//! call it again once they are.
//!
//! Host watches ([`Process::host_watch`]) are `inotify` watches the host
//! holds, reported as [`FsEvent`]s with paths relative to the watched
//! directory; a recursive watch follows directories as they are made or
//! moved in (what a moved-in directory holds is reported as created).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use super::Process;
use super::SnapResult;
use crate::errno::*;
use crate::files;
use crate::fs::{Fs, Ino, MAY_EXEC, MAY_READ, MAY_WRITE, NodeKind, ROOT, Timespec, Who};
use crate::host::Host;
use crate::inotify::{self as ino_events, Inotify};
use crate::snapshot::{Reader, SnapshotError, Writer};

/// What kind of file an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileType {
    File,
    Dir,
    Symlink,
    /// A character device (`/dev/null`, a terminal).
    Device,
    /// A Unix socket's name.
    Socket,
}

impl FileType {
    fn of(kind: &NodeKind) -> FileType {
        match kind {
            NodeKind::File(_) | NodeKind::Stored { .. } => FileType::File,
            NodeKind::Dir { .. } => FileType::Dir,
            NodeKind::Symlink(_) => FileType::Symlink,
            NodeKind::Device(_) => FileType::Device,
            NodeKind::Socket => FileType::Socket,
        }
    }
}

/// An entry of a directory ([`Process::fs_readdir`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub kind: FileType,
}

/// What `stat` tells of a file ([`Process::fs_stat`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub kind: FileType,
    /// `st_mode`: the file type bits and the permissions.
    pub mode: u32,
    pub ino: u64,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub atime: Timespec,
    pub mtime: Timespec,
    pub ctime: Timespec,
}

/// How [`Process::fs_write`] writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteOptions {
    /// The permissions of a new file (no umask applies); an existing
    /// file keeps its own.
    pub mode: u32,
    /// Add to the end instead of replacing the contents.
    pub append: bool,
    /// Make missing parent directories (mode 0755), as `mkdir -p`.
    pub parents: bool,
}

impl Default for WriteOptions {
    /// A new file of mode 0644 replacing any old contents, in a directory
    /// that must exist.
    fn default() -> WriteOptions {
        WriteOptions {
            mode: 0o644,
            append: false,
            parents: false,
        }
    }
}

/// A change a host watch saw ([`Process::take_fs_events`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEvent {
    /// The watch ([`Process::host_watch`]).
    pub watch: u32,
    /// What happened, as `inotify` bits ([`FsEvent::CREATE`]…), with
    /// [`FsEvent::ISDIR`] for a directory.
    pub mask: u32,
    /// Pairs the [`MOVED_FROM`](Self::MOVED_FROM) and
    /// [`MOVED_TO`](Self::MOVED_TO) of one rename.
    pub cookie: u32,
    /// The file, relative to the watched directory (empty: the watched
    /// file or directory itself).
    pub path: Vec<u8>,
}

impl FsEvent {
    pub const MODIFY: u32 = ino_events::IN_MODIFY;
    pub const ATTRIB: u32 = ino_events::IN_ATTRIB;
    pub const CLOSE_WRITE: u32 = ino_events::IN_CLOSE_WRITE;
    pub const MOVED_FROM: u32 = ino_events::IN_MOVED_FROM;
    pub const MOVED_TO: u32 = ino_events::IN_MOVED_TO;
    pub const CREATE: u32 = ino_events::IN_CREATE;
    pub const DELETE: u32 = ino_events::IN_DELETE;
    pub const DELETE_SELF: u32 = ino_events::IN_DELETE_SELF;
    pub const MOVE_SELF: u32 = ino_events::IN_MOVE_SELF;
    pub const ISDIR: u32 = ino_events::IN_ISDIR;
}

/// The events host watches ask for: changes, not reads.
const WATCH_MASK: u32 = FsEvent::MODIFY
    | FsEvent::ATTRIB
    | FsEvent::CLOSE_WRITE
    | FsEvent::MOVED_FROM
    | FsEvent::MOVED_TO
    | FsEvent::CREATE
    | FsEvent::DELETE
    | FsEvent::DELETE_SELF
    | FsEvent::MOVE_SELF;

/// The host's watches: one `inotify` instance, whose watches each serve
/// one or more host watches.
#[derive(Default)]
pub(crate) struct HostWatches {
    instance: Option<Rc<RefCell<Inotify>>>,
    next_id: u32,
    /// Host watches: whether each is recursive.
    watches: BTreeMap<u32, bool>,
    /// For each `inotify` watch, the host watches it serves and the path
    /// of its file relative to each one's watched directory.
    dirs: BTreeMap<i32, Vec<(u32, Vec<u8>)>>,
}

impl HostWatches {
    /// Watches `ino` for host watch `id`, as `path` of it, and with
    /// `recursive` every directory below it.
    fn add(&mut self, fs: &Fs, id: u32, ino: Ino, path: Vec<u8>, recursive: bool) {
        let instance = self.instance.as_ref().expect("made by host_watch");
        let wd = instance.borrow_mut().watch(ino, WATCH_MASK);
        let served = self.dirs.entry(wd).or_default();
        if !served.iter().any(|(i, p)| *i == id && *p == path) {
            served.push((id, path.clone()));
        }
        if recursive && let Ok(entries) = fs.list(ino) {
            for (name, child) in entries {
                if fs.node(child).is_dir() {
                    self.add(fs, id, child, join(&path, &name), true);
                }
            }
        }
    }

    /// Stops watching, for host watch `id`, what matches `drop` (by path
    /// relative to it). An `inotify` watch left serving nobody ends; its
    /// paths are kept until its `IN_IGNORED` comes out of the queue, for
    /// the events queued before it.
    fn remove(&mut self, id: u32, drop: impl Fn(&[u8]) -> bool) {
        for (&wd, served) in &mut self.dirs {
            let keep: Vec<(u32, Vec<u8>)> = served
                .iter()
                .filter(|(i, p)| !(*i == id && drop(p)))
                .cloned()
                .collect();
            if keep.len() == served.len() {
                continue;
            }
            if keep.is_empty() {
                if let Some(i) = &self.instance {
                    i.borrow_mut().unwatch(wd);
                }
            } else {
                *served = keep;
            }
        }
    }

    /// Saves the watches, by inode.
    pub(crate) fn save(&self, w: &mut Writer) {
        w.u32(self.next_id);
        w.usize(self.watches.len());
        let instance = self.instance.as_ref().map(|i| i.borrow());
        for (&id, &recursive) in &self.watches {
            w.u32(id);
            w.bool(recursive);
            let dirs: Vec<(Ino, &[u8])> = self
                .dirs
                .iter()
                .flat_map(|(wd, served)| {
                    let ino = instance.as_ref().and_then(|i| i.ino_of(*wd));
                    served
                        .iter()
                        .filter(move |(i, _)| *i == id)
                        .filter_map(move |(_, p)| Some((ino?, p.as_slice())))
                })
                .collect();
            w.usize(dirs.len());
            for (ino, path) in dirs {
                w.usize(ino);
                w.bytes(path);
            }
        }
    }

    /// Reads what [`save`](Self::save) wrote: the watches to make again,
    /// `(id, recursive, [(inode, path)])`.
    pub(crate) fn load(r: &mut Reader) -> SnapResult<SavedWatches> {
        let next_id = r.u32()?;
        let mut watches = Vec::new();
        for _ in 0..r.len()? {
            let id = r.u32()?;
            let recursive = r.bool()?;
            let mut dirs = Vec::new();
            for _ in 0..r.len()? {
                let ino = r.usize()?;
                dirs.push((ino, r.bytes()?));
            }
            watches.push((id, recursive, dirs));
        }
        Ok(SavedWatches { next_id, watches })
    }
}

/// A host watch as a snapshot saved it: its id, whether it is recursive,
/// and the inodes it watches with their paths.
type SavedWatch = (u32, bool, Vec<(Ino, Vec<u8>)>);

/// Host watches as a snapshot saved them.
pub(crate) struct SavedWatches {
    next_id: u32,
    watches: Vec<SavedWatch>,
}

impl Process {
    /// Runs `f` as `who`, with the clock and `/proc` up to date, as a
    /// system call runs.
    fn as_user<T>(
        &mut self,
        host: &mut dyn Host,
        who: &Who,
        f: impl FnOnce(&mut Process, &mut dyn Host) -> Result<T, i64>,
    ) -> Result<T, i64> {
        if let Some((sec, nsec)) = host.clock(0) {
            self.fs.now = Timespec { sec, nsec };
        }
        crate::procfs::sync(self);
        self.fs.who = who.clone();
        let r = f(self, host);
        self.fs.who = Who::root();
        if !self.ptys.is_empty() {
            crate::pty::sweep(self);
        }
        r
    }

    /// Reads a whole file, as `who`: `EACCES` without read permission,
    /// `EISDIR` for a directory, `EINVAL` for a device or socket.
    pub fn fs_read(&mut self, host: &mut dyn Host, path: &[u8], who: &Who) -> Result<Vec<u8>, i64> {
        self.as_user(host, who, |p, host| {
            let ino = p.fs.lookup(ROOT, path, true)?;
            files::may(p, ino, MAY_READ)?;
            if let Some(text) = crate::procfs::contents(p, host, ino) {
                return text;
            }
            p.fs.read_in(ino, host)?;
            match &p.fs.node(ino).kind {
                NodeKind::File(data) => Ok(data.to_vec()),
                NodeKind::Dir { .. } => Err(EISDIR),
                _ => Err(EINVAL),
            }
        })
    }

    /// Writes a whole file (or adds to it), as `who`, as `open` with
    /// `O_WRONLY | O_CREAT` and `O_TRUNC` or `O_APPEND`, then `write` and
    /// `close` would: a watcher hears `IN_CREATE` (a new file),
    /// `IN_MODIFY` and `IN_CLOSE_WRITE`. Resource limits do not apply to
    /// the host.
    pub fn fs_write(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        data: &[u8],
        options: WriteOptions,
        who: &Who,
    ) -> Result<(), i64> {
        self.as_user(host, who, |p, host| {
            let ino = match p.fs.lookup(ROOT, path, true) {
                Ok(ino) => {
                    match p.fs.node(ino).kind {
                        NodeKind::Dir { .. } => return Err(EISDIR),
                        NodeKind::File(_) | NodeKind::Stored { .. } => {}
                        _ => return Err(EINVAL),
                    }
                    files::may(p, ino, MAY_WRITE)?;
                    if options.append {
                        p.fs.read_in(ino, host)?;
                    }
                    ino
                }
                Err(ENOENT) => {
                    let (dir, name) = match p.fs.lookup_parent(ROOT, path) {
                        Err(ENOENT) if options.parents => {
                            let parent = parent_path(path);
                            mkdir_all(p, parent, 0o755)?;
                            p.fs.lookup_parent(ROOT, path)?
                        }
                        found => found?,
                    };
                    // A dangling symbolic link: its target is made, as
                    // `open(O_CREAT)` does.
                    let (dir, name) = match p.fs.lookup(dir, &name, false) {
                        Ok(link) => match &p.fs.node(link).kind {
                            NodeKind::Symlink(target) => {
                                let target = target.clone();
                                p.fs.lookup_parent(dir, &target)?
                            }
                            _ => return Err(EEXIST),
                        },
                        Err(_) => (dir, name),
                    };
                    if path.ends_with(b"/") {
                        return Err(EISDIR);
                    }
                    files::may_create(p, dir)?;
                    let kind = NodeKind::File(Rc::default());
                    let ino = p.fs.create(dir, &name, kind, options.mode & 0o7777)?;
                    files::ino_created(p, dir, &name, ino);
                    ino
                }
                Err(e) => return Err(e),
            };
            let now = p.fs.now;
            let node = p.fs.node_mut(ino);
            if !options.append || matches!(node.kind, NodeKind::Stored { .. }) {
                node.kind = NodeKind::File(Rc::default());
            }
            if let NodeKind::File(contents) = &mut node.kind {
                if !options.append {
                    Rc::make_mut(contents).clear();
                }
                Rc::make_mut(contents).extend_from_slice(data);
            }
            node.mtime = now;
            node.ctime = now;
            files::fs_event(p, ino, None, ino_events::IN_MODIFY);
            files::fs_event(p, ino, None, ino_events::IN_CLOSE_WRITE);
            Ok(())
        })
    }

    /// Makes a directory, as `who`, with permissions `mode` (no umask
    /// applies): `EEXIST` if the name is taken. With `recursive`, as
    /// `mkdir -p`: missing parents are made too (with `mode`), and an
    /// existing directory is no error.
    pub fn fs_mkdir(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        recursive: bool,
        mode: u32,
        who: &Who,
    ) -> Result<(), i64> {
        self.as_user(host, who, |p, _| {
            if recursive {
                return mkdir_all(p, path, mode).map(drop);
            }
            let (dir, name) = p.fs.lookup_parent(ROOT, path)?;
            if p.fs.lookup(dir, &name, false).is_ok() {
                return Err(EEXIST);
            }
            mkdir_one(p, dir, &name, mode).map(drop)
        })
    }

    /// The entries of a directory, in order, without `.` and `..`, as
    /// `who`: `EACCES` without read permission, `ENOTDIR` for a file.
    pub fn fs_readdir(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        who: &Who,
    ) -> Result<Vec<DirEntry>, i64> {
        self.as_user(host, who, |p, _| {
            let ino = p.fs.lookup(ROOT, path, true)?;
            if !p.fs.node(ino).is_dir() {
                return Err(ENOTDIR);
            }
            files::may(p, ino, MAY_READ)?;
            Ok(p.fs
                .list(ino)?
                .into_iter()
                .map(|(name, child)| DirEntry {
                    name,
                    kind: FileType::of(&p.fs.node(child).kind),
                })
                .collect())
        })
    }

    /// What `stat` (or, without `follow`, `lstat`) tells of a file, as
    /// `who`: only searching its directories needs permission.
    pub fn fs_stat(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        follow: bool,
        who: &Who,
    ) -> Result<FileStat, i64> {
        self.as_user(host, who, |p, _| {
            let ino = p.fs.lookup(ROOT, path, follow)?;
            let node = p.fs.node(ino);
            Ok(FileStat {
                kind: FileType::of(&node.kind),
                mode: node.mode(),
                ino: ino as u64,
                nlink: node.nlink,
                uid: node.uid,
                gid: node.gid,
                size: node.size(),
                atime: node.atime,
                mtime: node.mtime,
                ctime: node.ctime,
            })
        })
    }

    /// Removes a file, a symbolic link or an empty directory, as `who`
    /// (`unlink` or `rmdir`); with `recursive`, a directory and everything
    /// in it, as `rm -r` (reading each directory needs permission, and the
    /// first error stops it).
    pub fn fs_remove(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        recursive: bool,
        who: &Who,
    ) -> Result<(), i64> {
        self.as_user(host, who, |p, _| {
            let (dir, name) = p.fs.lookup_parent(ROOT, path)?;
            let victim = p.fs.lookup(dir, &name, false)?;
            let is_dir = p.fs.node(victim).is_dir();
            if is_dir && recursive {
                remove_contents(p, victim)?;
            }
            check(files::unlink(p, dir, &name, is_dir))
        })
    }

    /// Renames `from` to `to`, as `who`, replacing what `to` names as
    /// `rename` does.
    pub fn fs_rename(
        &mut self,
        host: &mut dyn Host,
        from: &[u8],
        to: &[u8],
        who: &Who,
    ) -> Result<(), i64> {
        self.as_user(host, who, |p, _| {
            let (od, on) = p.fs.lookup_parent(ROOT, from)?;
            let (nd, nn) = p.fs.lookup_parent(ROOT, to)?;
            check(files::rename_entry(p, od, &on, nd, &nn, false))
        })
    }

    /// Changes a file's permissions, as `who`: `EPERM` unless they own it
    /// or are root.
    pub fn fs_chmod(
        &mut self,
        host: &mut dyn Host,
        path: &[u8],
        mode: u32,
        who: &Who,
    ) -> Result<(), i64> {
        self.as_user(host, who, |p, _| {
            let ino = p.fs.lookup(ROOT, path, true)?;
            check(files::set_perm(p, ino, mode))
        })
    }

    // ---- Host watches -------------------------------------------------

    /// Watches a file or directory (as root) for changes by the host and
    /// by programs: its id, for [`take_fs_events`](Self::take_fs_events)
    /// and [`host_unwatch`](Self::host_unwatch). With `recursive`, the
    /// directories below it are watched too, including those made later.
    /// Machines only (`EINVAL` otherwise).
    pub fn host_watch(&mut self, path: &[u8], recursive: bool) -> Result<u32, i64> {
        if self.machine.is_none() {
            return Err(EINVAL);
        }
        let ino = self.fs.lookup(ROOT, path, true)?;
        let fresh = self
            .machine
            .as_ref()
            .is_some_and(|m| m.watches.instance.is_none());
        let instance = fresh.then(|| ino_events::host_instance(self));
        let m = self.machine.as_mut().expect("checked above");
        let watches = &mut m.watches;
        if let Some(i) = instance {
            watches.instance = Some(i);
        }
        watches.next_id += 1;
        let id = watches.next_id;
        watches.watches.insert(id, recursive);
        watches.add(&self.fs, id, ino, Vec::new(), recursive);
        Ok(id)
    }

    /// Ends a host watch; its events not taken yet are dropped. `EINVAL`
    /// for an unknown id.
    pub fn host_unwatch(&mut self, id: u32) -> Result<(), i64> {
        let m = self.machine.as_mut().ok_or(EINVAL)?;
        if m.watches.watches.remove(&id).is_none() {
            return Err(EINVAL);
        }
        m.watches.remove(id, |_| true);
        Ok(())
    }

    /// The changes host watches saw since the last call, in order.
    pub fn take_fs_events(&mut self) -> Vec<FsEvent> {
        let Some(m) = &mut self.machine else {
            return Vec::new();
        };
        let watches = &mut m.watches;
        let Some(instance) = watches.instance.clone() else {
            return Vec::new();
        };
        let queued = instance.borrow_mut().take();
        let mut out = Vec::new();
        for (wd, mask, cookie, name) in queued {
            if mask & ino_events::IN_IGNORED != 0 {
                watches.dirs.remove(&wd);
                continue;
            }
            let Some(served) = watches.dirs.get(&wd) else {
                continue;
            };
            let only_for = (mask & FsEvent::CREATE != 0 && cookie & ONLY_FOR != 0)
                .then_some(cookie & !ONLY_FOR);
            let cookie = if only_for.is_some() { 0 } else { cookie };
            for (id, prefix) in served {
                if !watches.watches.contains_key(id) || only_for.is_some_and(|o| o != *id) {
                    continue; // ended by the host, or not for it
                }
                let self_event = mask & (FsEvent::DELETE_SELF | FsEvent::MOVE_SELF) != 0;
                if self_event && !prefix.is_empty() {
                    // A directory below the watched one: its parent
                    // reported it, by name.
                    continue;
                }
                out.push(FsEvent {
                    watch: *id,
                    mask,
                    cookie,
                    path: if name.is_empty() {
                        prefix.clone()
                    } else {
                        join(prefix, &name)
                    },
                });
            }
        }
        out
    }

    /// Directory `ino` appeared as `name` in `dir` (made, or moved there):
    /// the recursive host watches of `dir` watch it from now on, and what
    /// it already holds is reported to them as created.
    pub(crate) fn host_dir_appeared(&mut self, dir: Ino, name: &[u8], ino: Ino) {
        self.follow_dir(dir, name, ino, &[]);
    }

    /// Directory `ino` moved from `on` in `od` to `nn` in `nd`: the host
    /// watches follow it to its new place (or stop, if it left them), and
    /// those that did not follow it before hear of what it holds.
    pub(crate) fn host_dir_moved(&mut self, od: Ino, on: &[u8], nd: Ino, nn: &[u8], ino: Ino) {
        let before = self.recursive_watches_of(od);
        self.host_dir_leaving(od, on);
        self.follow_dir(nd, nn, ino, &before);
    }

    /// The recursive host watches following directory `dir`.
    fn recursive_watches_of(&self, dir: Ino) -> Vec<u32> {
        let Some(watches) = self.machine.as_ref().map(|m| &m.watches) else {
            return Vec::new();
        };
        let Some(wd) = watches
            .instance
            .as_ref()
            .and_then(|i| i.borrow().wd_of(dir))
        else {
            return Vec::new();
        };
        watches
            .dirs
            .get(&wd)
            .into_iter()
            .flatten()
            .map(|(id, _)| *id)
            .filter(|id| watches.watches.get(id) == Some(&true))
            .collect()
    }

    /// Makes the recursive host watches of `dir` follow its new directory
    /// `ino`, named `name`; those not in `known` hear of what it holds.
    fn follow_dir(&mut self, dir: Ino, name: &[u8], ino: Ino, known: &[u32]) {
        let Some(m) = &mut self.machine else {
            return;
        };
        let watches = &mut m.watches;
        let Some(instance) = watches.instance.clone() else {
            return;
        };
        let Some(wd) = instance.borrow().wd_of(dir) else {
            return;
        };
        let served: Vec<(u32, Vec<u8>)> = watches
            .dirs
            .get(&wd)
            .into_iter()
            .flatten()
            .filter(|(id, _)| watches.watches.get(id) == Some(&true))
            .cloned()
            .collect();
        if served.is_empty() {
            return;
        }
        for (id, prefix) in &served {
            watches.add(&self.fs, *id, ino, join(prefix, name), true);
        }
        for (id, _) in served {
            if !known.contains(&id) {
                queue_created(&self.fs, &mut instance.borrow_mut(), ino, id);
            }
        }
    }

    /// Directory entry `name` of `dir`, a directory, is moving away: the
    /// host watches stop following it there.
    fn host_dir_leaving(&mut self, dir: Ino, name: &[u8]) {
        let Some(m) = &mut self.machine else {
            return;
        };
        let watches = &mut m.watches;
        let Some(instance) = watches.instance.clone() else {
            return;
        };
        let Some(wd) = instance.borrow().wd_of(dir) else {
            return;
        };
        let served = watches.dirs.get(&wd).cloned().unwrap_or_default();
        for (id, prefix) in served {
            let gone = join(&prefix, name);
            watches.remove(id, |p| {
                p == gone || (p.starts_with(&gone) && p.get(gone.len()) == Some(&b'/'))
            });
        }
    }

    /// Makes the host watches a snapshot saved again.
    pub(crate) fn restore_watches(&mut self, saved: SavedWatches) {
        if saved.watches.is_empty() {
            if let Some(m) = &mut self.machine {
                m.watches.next_id = saved.next_id;
            }
            return;
        }
        let instance = ino_events::host_instance(self);
        let Some(m) = &mut self.machine else {
            return;
        };
        let watches = &mut m.watches;
        watches.instance = Some(instance);
        watches.next_id = saved.next_id;
        for (id, recursive, dirs) in saved.watches {
            watches.watches.insert(id, recursive);
            for (ino, path) in dirs {
                // Only the directory itself: the snapshot listed each one.
                watches.add(&self.fs, id, ino, path, false);
            }
        }
    }
}

/// Checks saved inodes before [`Process::restore_watches`] uses them.
pub(crate) fn check_saved(saved: &SavedWatches, fs: &Fs) -> SnapResult<()> {
    for (_, _, dirs) in &saved.watches {
        for &(ino, _) in dirs {
            if !fs.exists(ino) {
                return Err(SnapshotError::Format("bad host watch".into()));
            }
        }
    }
    Ok(())
}

/// Queues `IN_CREATE` for everything below directory `dir`, on the
/// watches of each directory, for host watch `id` alone: it was there
/// before the watch followed it.
fn queue_created(fs: &Fs, instance: &mut Inotify, dir: Ino, id: u32) {
    let (Ok(entries), Some(wd)) = (fs.list(dir), instance.wd_of(dir)) else {
        return;
    };
    for (name, child) in entries {
        let is_dir = fs.node(child).is_dir();
        let mask = FsEvent::CREATE | if is_dir { FsEvent::ISDIR } else { 0 };
        instance.queue(wd, mask, ONLY_FOR | id, name);
        if is_dir {
            queue_created(fs, instance, child, id);
        }
    }
}

/// The cookie of an `IN_CREATE` the host made up for one host watch: a
/// real one has none (cookies pair moves only).
const ONLY_FOR: u32 = 0x8000_0000;

/// `a/b`, or `b` when `a` is empty.
fn join(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut path = a.to_vec();
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(b);
    path
}

/// The directory part of `path` (`/` for a name at the root).
fn parent_path(path: &[u8]) -> &[u8] {
    let trimmed = path.strip_suffix(b"/").unwrap_or(path);
    match trimmed.iter().rposition(|&c| c == b'/') {
        Some(0) | None => b"/",
        Some(i) => &trimmed[..i],
    }
}

/// A system call's result as a `Result`.
fn check(r: i64) -> Result<(), i64> {
    if r < 0 { Err(r) } else { Ok(()) }
}

/// `mkdir(dir/name, mode)` without umask, with its checks and event.
fn mkdir_one(p: &mut Process, dir: Ino, name: &[u8], mode: u32) -> Result<Ino, i64> {
    files::may_create(p, dir)?;
    let ino = p.fs.mkdir(dir, name, mode & 0o7777)?;
    files::ino_created(p, dir, name, ino);
    Ok(ino)
}

/// `mkdir -p path`: the directory, made with its missing parents.
fn mkdir_all(p: &mut Process, path: &[u8], mode: u32) -> Result<Ino, i64> {
    let parts: Vec<&[u8]> = path
        .split(|&c| c == b'/')
        .filter(|s| !s.is_empty() && *s != b".")
        .collect();
    let mut dir = ROOT;
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        dir = match p.fs.lookup(dir, part, true) {
            Ok(ino) if p.fs.node(ino).is_dir() => ino,
            Ok(_) => return Err(if last { EEXIST } else { ENOTDIR }),
            Err(ENOENT) => mkdir_one(p, dir, part, mode)?,
            Err(e) => return Err(e),
        };
    }
    Ok(dir)
}

/// Removes what directory `dir` holds, depth first, as `rm -r` does.
fn remove_contents(p: &mut Process, dir: Ino) -> Result<(), i64> {
    files::may(p, dir, MAY_READ | MAY_EXEC)?;
    for (name, child) in p.fs.list(dir)? {
        let is_dir = p.fs.node(child).is_dir();
        if is_dir {
            remove_contents(p, child)?;
        }
        check(files::unlink(p, dir, &name, is_dir))?;
    }
    Ok(())
}
