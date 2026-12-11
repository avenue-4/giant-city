//! The file access of the converter, behind one trait so the same code runs natively and as a wasm32 mod.
//!
//! The converter only reads the cities and the `config.bmp` of one region folder and writes one new region folder.
//! [`RegionFs`] is that much of a file system: list a folder, read, write, rename, remove and create folders.
//!
//! * [`StdFs`] is the operating system's file system, for native tools and tests (not built for wasm32).
//! * [`MemFs`] is a file system in memory: the wasm32 mod has no file system of its own, and the tests use it to
//!   convert synthetic regions without touching the disk.
//! * [`HostFs`] is the file system a mod job sees: a [`MemFs`] filled from the job's input ([`RegionArchive`]),
//!   whose changes are handed back as the job's output.
//!
//! Every path a [`MemFs`] holds is absolute and folded lexically (no `.` or `..`), with `/` as separator.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};

/// What a folder entry is, as the converter treats it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A file, or a link to one (read as the file it names).
    File,
    /// A real folder.
    Dir,
    /// A link to a folder, or anything else the converter never enters or copies.
    Other,
}

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The entry's full path (the listed folder joined with its name).
    pub path: PathBuf,
    /// What it is.
    pub kind: EntryKind,
}

/// The file access the converter needs. Every method takes `&self`: a file system is shared by the stages of one
/// conversion, and an in-memory one keeps its state behind a `RefCell`.
pub trait RegionFs {
    /// The entries of the folder `dir`, sorted by path.
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>>;
    /// The bytes of the file at `path`.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// Writes `bytes` as the file at `path`, replacing it; the folder it goes in must exist.
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    /// Moves the file or folder `from` to `to`, which must not exist.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// Removes the file at `path`, or the folder at `path` with everything in it.
    fn remove(&self, path: &Path) -> io::Result<()>;
    /// Creates the folder `path` and every missing folder above it.
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    /// Creates the folder `path`, whose parent must exist; [`io::ErrorKind::AlreadyExists`] when it does.
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// What is at `path` (a final link is not followed into a folder); `None` when nothing is.
    fn kind(&self, path: &Path) -> Option<EntryKind>;
    /// `path` made absolute, with `.` and `..` folded away.
    fn absolute(&self, path: &Path) -> io::Result<PathBuf>;
    /// `path` absolute with every link resolved; an error when nothing is at `path`.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

/// `path` with `.` and `..` components folded away, for paths that do not exist yet.
pub fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if out.file_name().is_some() => {
                out.pop();
            }
            // Above the root is the root.
            Component::ParentDir if out.has_root() && out.parent().is_none() => {}
            other => out.push(other),
        }
    }
    out
}

fn not_found(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{} does not exist", path.display()))
}

// ---- The operating system's file system ---------------------------------------------------------------------------

/// The operating system's file system.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default)]
pub struct StdFs;

#[cfg(not(target_arch = "wasm32"))]
impl RegionFs for StdFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            let kind = self.kind(&path).unwrap_or(EntryKind::Other);
            entries.push(Entry { path, kind });
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(entries)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        std::fs::write(path, bytes)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) }
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir_all(path)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    fn kind(&self, path: &Path) -> Option<EntryKind> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        Some(if meta.is_dir() {
            EntryKind::Dir
        } else if path.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        })
    }

    fn absolute(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(lexical(&std::path::absolute(path)?))
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
}

// ---- A file system in memory --------------------------------------------------------------------------------------

/// A node of a [`MemFs`].
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    File(Vec<u8>),
    Dir,
}

/// A file system in memory, rooted at `/`.
#[derive(Debug)]
pub struct MemFs {
    nodes: RefCell<BTreeMap<PathBuf, Node>>,
}

impl Default for MemFs {
    fn default() -> Self {
        Self::new()
    }
}

impl MemFs {
    /// An empty file system: only the root folder `/`.
    pub fn new() -> Self {
        Self { nodes: RefCell::new(BTreeMap::from([(PathBuf::from("/"), Node::Dir)])) }
    }

    /// The key of `path`: absolute (relative paths start at the root) and folded.
    fn key(path: &Path) -> PathBuf {
        if path.has_root() { lexical(path) } else { lexical(&Path::new("/").join(path)) }
    }

    /// Adds the file `path` with `bytes`, creating the folders above it; for building test regions and job inputs.
    pub fn insert(&self, path: impl AsRef<Path>, bytes: impl Into<Vec<u8>>) {
        let key = Self::key(path.as_ref());
        if let Some(parent) = key.parent() {
            self.create_dir_all(parent).expect("the folders above a file are created in memory");
        }
        self.nodes.borrow_mut().insert(key, Node::File(bytes.into()));
    }

    /// Every file under `dir` (all depths), as paths relative to `dir` with their bytes, sorted by path.
    pub fn files_under(&self, dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let dir = Self::key(dir);
        self.nodes
            .borrow()
            .iter()
            .filter_map(|(path, node)| match node {
                Node::File(bytes) => Some((path.strip_prefix(&dir).ok()?.to_owned(), bytes.clone())),
                Node::Dir => None,
            })
            .collect()
    }

    /// The paths of every node, files and folders, sorted.
    pub fn paths(&self) -> Vec<PathBuf> {
        self.nodes.borrow().keys().cloned().collect()
    }

    fn children(nodes: &BTreeMap<PathBuf, Node>, dir: &Path) -> Vec<PathBuf> {
        nodes.keys().filter(|p| p.parent() == Some(dir)).cloned().collect()
    }
}

impl RegionFs for MemFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        let key = Self::key(dir);
        let nodes = self.nodes.borrow();
        match nodes.get(&key) {
            Some(Node::Dir) => {}
            Some(Node::File(_)) => return Err(io::Error::other(format!("{} is not a folder", dir.display()))),
            None => return Err(not_found(dir)),
        }
        Ok(Self::children(&nodes, &key)
            .into_iter()
            .map(|path| {
                let kind = if matches!(nodes.get(&path), Some(Node::Dir)) { EntryKind::Dir } else { EntryKind::File };
                Entry { path, kind }
            })
            .collect())
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.nodes.borrow().get(&Self::key(path)) {
            Some(Node::File(bytes)) => Ok(bytes.clone()),
            Some(Node::Dir) => Err(io::Error::other(format!("{} is a folder", path.display()))),
            None => Err(not_found(path)),
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let key = Self::key(path);
        let mut nodes = self.nodes.borrow_mut();
        if !key.parent().is_some_and(|p| matches!(nodes.get(p), Some(Node::Dir))) {
            return Err(not_found(key.parent().unwrap_or(&key)));
        }
        if matches!(nodes.get(&key), Some(Node::Dir)) {
            return Err(io::Error::other(format!("{} is a folder", path.display())));
        }
        nodes.insert(key, Node::File(bytes.to_vec()));
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (Self::key(from), Self::key(to));
        let mut nodes = self.nodes.borrow_mut();
        if !nodes.contains_key(&from) {
            return Err(not_found(&from));
        }
        if nodes.contains_key(&to) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists", to.display())));
        }
        if !to.parent().is_some_and(|p| matches!(nodes.get(p), Some(Node::Dir))) || to.starts_with(&from) {
            return Err(not_found(&to));
        }
        let moved: Vec<PathBuf> = nodes.keys().filter(|p| p.starts_with(&from)).cloned().collect();
        for path in moved {
            let node = nodes.remove(&path).expect("listed above");
            let rest = path.strip_prefix(&from).expect("under the moved node");
            nodes.insert(if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) }, node);
        }
        Ok(())
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        let key = Self::key(path);
        let mut nodes = self.nodes.borrow_mut();
        if !nodes.contains_key(&key) || key == Path::new("/") {
            return Err(not_found(&key));
        }
        nodes.retain(|p, _| !p.starts_with(&key));
        Ok(())
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        let key = Self::key(path);
        let mut nodes = self.nodes.borrow_mut();
        for dir in key.ancestors() {
            match nodes.get(dir) {
                Some(Node::Dir) => break,
                Some(Node::File(_)) => return Err(io::Error::other(format!("{} is a file", dir.display()))),
                None => {}
            }
        }
        for dir in key.ancestors().collect::<Vec<_>>().into_iter().rev() {
            nodes.entry(dir.to_owned()).or_insert(Node::Dir);
        }
        Ok(())
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        let key = Self::key(path);
        let mut nodes = self.nodes.borrow_mut();
        if nodes.contains_key(&key) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("{} exists", key.display())));
        }
        if !key.parent().is_some_and(|p| matches!(nodes.get(p), Some(Node::Dir))) {
            return Err(not_found(&key));
        }
        nodes.insert(key, Node::Dir);
        Ok(())
    }

    fn kind(&self, path: &Path) -> Option<EntryKind> {
        self.nodes.borrow().get(&Self::key(path)).map(|node| match node {
            Node::File(_) => EntryKind::File,
            Node::Dir => EntryKind::Dir,
        })
    }

    fn absolute(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(Self::key(path))
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        let key = Self::key(path);
        if self.nodes.borrow().contains_key(&key) { Ok(key) } else { Err(not_found(path)) }
    }
}

// ---- The job's file system ----------------------------------------------------------------------------------------

/// A set of files under one folder, as bytes: what a conversion job receives (the region) and hands back (the
/// converted region).
///
/// Layout, little-endian: `b"AVRA"`, a `u16` version, a `u32` count, then per file a `u32` path length, the path as
/// UTF-8 (relative, `/` separated, no `..`), a `u32` byte count and the bytes. Files are sorted by path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegionArchive {
    /// `(relative path, bytes)`, sorted by path.
    pub files: Vec<(String, Vec<u8>)>,
}

const ARCHIVE_MAGIC: &[u8; 4] = b"AVRA";
const ARCHIVE_VERSION: u16 = 1;

impl RegionArchive {
    /// The archive of every file under `dir` of `fs`.
    pub fn of(fs: &MemFs, dir: &Path) -> Self {
        let mut files: Vec<(String, Vec<u8>)> = fs
            .files_under(dir)
            .into_iter()
            .map(|(path, bytes)| {
                let parts: Vec<String> =
                    path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
                (parts.join("/"), bytes)
            })
            .collect();
        files.sort();
        Self { files }
    }

    /// The archive's bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(ARCHIVE_MAGIC);
        out.extend_from_slice(&ARCHIVE_VERSION.to_le_bytes());
        let len =
            |out: &mut Vec<u8>, n: usize| out.extend_from_slice(&u32::try_from(n).unwrap_or(u32::MAX).to_le_bytes());
        len(&mut out, self.files.len());
        for (path, bytes) in &self.files {
            len(&mut out, path.len());
            out.extend_from_slice(path.as_bytes());
            len(&mut out, bytes.len());
            out.extend_from_slice(bytes);
        }
        out
    }

    /// Reads an archive; `None` for damaged bytes, an unknown version, or a path that is absolute, empty or climbs
    /// out of the folder (`..`).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Input { rest: bytes.strip_prefix(ARCHIVE_MAGIC.as_slice())? };
        if u16::from_le_bytes(input.take(2)?.try_into().ok()?) != ARCHIVE_VERSION {
            return None;
        }
        let count = input.word()?;
        let mut files = Vec::with_capacity(count.min(4096));
        for _ in 0..count {
            let n = input.word()?;
            let path = String::from_utf8(input.take(n)?.to_vec()).ok()?;
            if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p.is_empty() || p == "..") {
                return None;
            }
            let n = input.word()?;
            files.push((path, input.take(n)?.to_vec()));
        }
        input.rest.is_empty().then_some(Self { files })
    }

    /// Puts every file of the archive under `dir` of `fs`.
    ///
    /// # Errors
    /// When one path of the archive is a file and another lies under it.
    pub fn unpack(&self, fs: &MemFs, dir: &Path) -> io::Result<()> {
        fs.create_dir_all(dir)?;
        for (path, bytes) in &self.files {
            let path = dir.join(path);
            if let Some(parent) = path.parent() {
                fs.create_dir_all(parent)?;
            }
            fs.write(&path, bytes)?;
        }
        Ok(())
    }
}

/// The unread bytes of an archive.
struct Input<'a> {
    rest: &'a [u8],
}

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.rest.split_at_checked(n)?;
        self.rest = tail;
        Some(head)
    }

    fn word(&mut self) -> Option<usize> {
        usize::try_from(u32::from_le_bytes(self.take(4)?.try_into().ok()?)).ok()
    }
}

/// The file system a conversion job sees: the region it received, unpacked under [`HostFs::REGION`], and the folder
/// [`HostFs::OUTPUT`] it writes the converted region to, handed back with [`HostFs::output`].
#[derive(Debug, Default)]
pub struct HostFs {
    fs: MemFs,
}

impl HostFs {
    /// Where the received region lies.
    pub const REGION: &'static str = "/region";
    /// Where the converted region is written.
    pub const OUTPUT: &'static str = "/converted";

    /// The file system of a job whose input is the archive `input`; `None` when the input is not an archive.
    pub fn from_input(input: &[u8]) -> Option<Self> {
        Self::of_region(&RegionArchive::decode(input)?).ok()
    }

    /// The file system of a job that received the region `archive`.
    ///
    /// # Errors
    /// When the archive cannot be unpacked: one of its paths is a file and another lies under it.
    pub fn of_region(archive: &RegionArchive) -> io::Result<Self> {
        let fs = MemFs::new();
        archive.unpack(&fs, Path::new(Self::REGION))?;
        Ok(Self { fs })
    }

    /// The converted region, as the job's output.
    pub fn output(&self) -> RegionArchive {
        RegionArchive::of(&self.fs, Path::new(Self::OUTPUT))
    }
}

impl RegionFs for HostFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        self.fs.list(dir)
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.fs.read(path)
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.fs.write(path, bytes)
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.fs.rename(from, to)
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        self.fs.remove(path)
    }
    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        self.fs.create_dir_all(path)
    }
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.fs.create_dir(path)
    }
    fn kind(&self, path: &Path) -> Option<EntryKind> {
        self.fs.kind(path)
    }
    fn absolute(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs.absolute(path)
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs.canonicalize(path)
    }
}

#[cfg(test)]
mod tests;
