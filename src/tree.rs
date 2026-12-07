//! Scanning a folder and the tree of what it holds, with sizes.
//!
//! - Sizes are what the files take on disk (allocated blocks, like `du`),
//!   not their length: sparse files and tiny files count as they really
//!   weigh. A file with several hard links counts once.
//! - Other file systems mounted inside are not entered (proc, tmpfs, the
//!   other disks...); btrfs subvolumes of the same disk are (so `/` includes
//!   `/home`, as `df` does).
//! - Folders are read in parallel (one task per folder).
//! - `scan_live` shows the tree while it is read: the root's folders are
//!   there at once, empty and growing, and each is filled in when it is
//!   done. Ids never change, so the window can browse it meanwhile.
//!
//! The tree is compact (a home folder is ~2 million entries): nodes in one
//! array, names in one byte buffer, each node's children as a range of
//! `kids`, biggest first.

use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::ffi::OsStr;
use crate::sys;
use crate::sys::disk_size;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

pub type Id = u32;
pub const NONE: Id = Id::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// Deleted, trashed, or replaced by a rescan: no longer in any `kids`.
    Removed,
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    /// Bytes on disk, everything inside included.
    pub size: u64,
    name: u32,
    name_len: u16,
    pub kind: Kind,
    /// A folder that could not be read (no permission).
    pub denied: bool,
    pub parent: Id,
    first: u32,
    count: u32,
    /// Files inside (all levels down); 1 for a file.
    pub files: u32,
}

/// What a scan is doing, read by the UI while it runs.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    pub denied: AtomicU32,
    /// A folder being read now (updated now and then).
    pub current: Mutex<PathBuf>,
    pub cancel: AtomicBool,
}

/// Bytes and files read so far under one of the root's folders.
#[derive(Default)]
pub struct Counter {
    pub bytes: AtomicU64,
    pub files: AtomicU64,
}

/// A scanned folder before it goes into a `Tree`. Its files are kept
/// compact (names in one buffer): millions of them pass through here.
pub struct Raw {
    name: Box<[u8]>,
    size: u64,
    files_inside: u32,
    denied: bool,
    names: Vec<u8>,
    /// (name start in `names`, name length, size)
    files: Vec<(u32, u16, u64)>,
    dirs: Vec<Raw>,
}

#[derive(Default)]
struct Entries {
    names: Vec<u8>,
    files: Vec<(u32, u16, u64)>,
    dirs: Vec<Raw>,
    denied: bool,
}

struct Scan<'a> {
    progress: &'a Progress,
    /// Mount points not to enter.
    skip: &'a HashSet<PathBuf>,
    /// (device, inode) of files with several links, counted already.
    links: Mutex<HashSet<(u64, u64)>>,
    dirs: AtomicU64,
}


/// A subfolder to read: name, path, its own size.
type Subdir = (Box<[u8]>, PathBuf, u64);

impl Scan<'_> {
    /// The entries of a folder, its subfolders read too (sizes summed).
    fn dir(&self, path: &Path, acc: Option<&Counter>) -> Entries {
        let (mut out, subdirs) = self.read(path, acc);
        out.dirs = subdirs
            .into_par_iter()
            .map(|(name, child, own)| {
                let entries = self.dir(&child, acc);
                self.progress.bytes.fetch_add(own, Relaxed);
                if let Some(acc) = acc {
                    acc.bytes.fetch_add(own, Relaxed);
                }
                folder(name, own, entries)
            })
            .collect();
        out
    }

    /// The files of a folder, and its subfolders still to read.
    fn read(&self, path: &Path, acc: Option<&Counter>) -> (Entries, Vec<Subdir>) {
        let mut out = Entries::default();
        if self.progress.cancel.load(Relaxed) {
            return (out, Vec::new());
        }
        if self.dirs.fetch_add(1, Relaxed).is_multiple_of(64)
            && let Ok(mut current) = self.progress.current.try_lock()
        {
            *current = path.to_path_buf();
        }
        let entries = match std::fs::read_dir(path) {
            Ok(entries) => entries,
            Err(_) => {
                self.progress.denied.fetch_add(1, Relaxed);
                out.denied = true;
                return (out, Vec::new());
            }
        };
        let mut subdirs = Vec::new();
        let (mut files, mut bytes) = (0, 0);
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            let file_name = entry.file_name();
            let name = file_name.as_encoded_bytes();
            if meta.is_dir() {
                let child = path.join(&file_name);
                if !self.skip.contains(&child) {
                    subdirs.push((Box::<[u8]>::from(name), child, disk_size(&meta)));
                }
                continue;
            }
            let mut size = disk_size(&meta);
            if let Some(key) = sys::link_key(&meta)
                && !self.links.lock().unwrap().insert(key)
            {
                // Another link to it was counted already.
                size = 0;
            }
            files += 1;
            bytes += size;
            let len = name.len().min(u16::MAX as usize);
            out.files.push((out.names.len() as u32, len as u16, size));
            out.names.extend_from_slice(&name[..len]);
        }
        self.progress.files.fetch_add(files, Relaxed);
        self.progress.bytes.fetch_add(bytes, Relaxed);
        if let Some(acc) = acc {
            acc.files.fetch_add(files, Relaxed);
            acc.bytes.fetch_add(bytes, Relaxed);
        }
        (out, subdirs)
    }
}

fn folder(name: Box<[u8]>, own: u64, e: Entries) -> Raw {
    let size = own + e.files.iter().map(|f| f.2).sum::<u64>() + e.dirs.iter().map(|d| d.size).sum::<u64>();
    let files_inside = e.dirs.iter().map(|d| d.files_inside).fold(e.files.len() as u32, u32::saturating_add);
    let mut names = e.names;
    names.shrink_to_fit();
    let mut files = e.files;
    files.shrink_to_fit();
    Raw { name, size, files_inside, denied: e.denied, names, files, dirs: e.dirs }
}

/// Reads `root` and everything under it. Its name is the whole path.
pub fn scan(root: &Path, skip: &HashSet<PathBuf>, progress: &Progress) -> Raw {
    let scan = Scan { progress, skip, links: Mutex::new(HashSet::new()), dirs: AtomicU64::new(0) };
    let own = std::fs::symlink_metadata(root).map(|m| disk_size(&m)).unwrap_or(0);
    // Deep trees (node_modules...) recurse deep: roomy stacks.
    let pool = rayon::ThreadPoolBuilder::new().stack_size(16 << 20).build().expect("thread pool");
    let entries = pool.install(|| scan.dir(root, None));
    folder(root.as_os_str().as_encoded_bytes().into(), own, entries)
}

/// A tree being scanned: what is read so far.
pub struct Live {
    pub tree: Tree,
    /// The root's folders still being read: id, own size, what is read.
    running: Vec<(Id, u64, Arc<Counter>)>,
    /// How many folders the root has.
    pub folders: usize,
}

impl Live {
    /// Brings the sizes of the folders still being read up to date.
    pub fn refresh(&mut self) {
        for (id, own, counter) in &self.running {
            let files = counter.files.load(Relaxed).min(u32::MAX as u64) as u32;
            self.tree.set_size(*id, own + counter.bytes.load(Relaxed), files);
        }
    }

    /// Still being read (its size grows, what it holds is not there yet).
    pub fn is_pending(&self, id: Id) -> bool {
        self.running.iter().any(|r| r.0 == id)
    }

    /// The root's folders done.
    pub fn done(&self) -> usize {
        self.folders - self.running.len()
    }

    /// For snapshots: `tree` as if its `pending` first folders were still
    /// being read (they keep their sizes).
    #[cfg(unix)]
    pub fn preview(tree: Tree, pending: usize) -> Live {
        let dirs: Vec<Id> = tree.children(Tree::ROOT).iter().copied().filter(|k| tree.node(*k).kind == Kind::Dir).collect();
        let running = dirs
            .iter()
            .take(pending)
            .map(|id| {
                let counter = Arc::new(Counter::default());
                counter.bytes.store(tree.node(*id).size, Relaxed);
                counter.files.store(tree.node(*id).files as u64, Relaxed);
                (*id, 0, counter)
            })
            .collect();
        Live { folders: dirs.len(), tree, running }
    }
}

/// Like `scan`, with the tree in `live` while it is read (see the module
/// comment); `wake` is called when something new is there. The finished
/// tree is taken out of `live` and handed to `finish` while `live` is
/// still locked, so a reader always finds one or the other.
pub fn scan_live(root: &Path, skip: &HashSet<PathBuf>, progress: &Progress, live: &Mutex<Option<Live>>, wake: &(dyn Fn() + Sync), finish: impl FnOnce(Tree)) {
    let scan = Scan { progress, skip, links: Mutex::new(HashSet::new()), dirs: AtomicU64::new(0) };
    let own = std::fs::symlink_metadata(root).map(|m| disk_size(&m)).unwrap_or(0);
    let (mut entries, subdirs) = scan.read(root, None);
    entries.dirs = subdirs
        .iter()
        .map(|(name, _, own)| Raw { name: name.clone(), size: *own, files_inside: 0, denied: false, names: Vec::new(), files: Vec::new(), dirs: Vec::new() })
        .collect();
    let tree = Tree::new(folder(root.as_os_str().as_encoded_bytes().into(), own, entries));
    let by_name: std::collections::HashMap<&[u8], Id> =
        tree.children(Tree::ROOT).iter().filter(|k| tree.node(**k).kind == Kind::Dir).map(|k| (tree.name_bytes(*k), *k)).collect();
    let jobs: Vec<(Subdir, Id, Arc<Counter>)> = subdirs.into_iter().map(|d| (by_name[&d.0[..d.0.len().min(u16::MAX as usize)]], d)).map(|(id, d)| (d, id, Arc::new(Counter::default()))).collect();
    let running = jobs.iter().map(|(d, id, counter)| (*id, d.2, counter.clone())).collect();
    *live.lock().unwrap() = Some(Live { tree, running, folders: jobs.len() });
    wake();
    let pool = rayon::ThreadPoolBuilder::new().stack_size(16 << 20).build().expect("thread pool");
    pool.install(|| {
        jobs.into_par_iter().for_each(|((name, child, own), id, counter)| {
            let entries = scan.dir(&child, Some(&counter));
            progress.bytes.fetch_add(own, Relaxed);
            let raw = folder(name, own, entries);
            if let Some(live) = live.lock().unwrap().as_mut() {
                live.running.retain(|r| r.0 != id);
                live.tree.fill(id, raw);
            }
            wake();
        });
    });
    let mut guard = live.lock().unwrap();
    if let Some(done) = guard.take() {
        finish(done.tree);
    }
    drop(guard);
    wake();
}

pub struct Tree {
    nodes: Vec<Node>,
    kids: Vec<Id>,
    names: Vec<u8>,
}

impl Tree {
    pub fn new(raw: Raw) -> Self {
        let mut tree = Tree { nodes: Vec::new(), kids: Vec::new(), names: Vec::new() };
        tree.push(raw, NONE);
        tree
    }

    pub const ROOT: Id = 0;

    fn leaf(&mut self, name: &[u8], size: u64, kind: Kind, parent: Id) -> Id {
        let id = self.nodes.len() as Id;
        let start = self.names.len() as u32;
        let name_len = name.len().min(u16::MAX as usize) as u16;
        self.names.extend_from_slice(&name[..name_len as usize]);
        self.nodes.push(Node { size, name: start, name_len, kind, denied: false, parent, first: 0, count: 0, files: 1 });
        id
    }

    /// Adds the folder `raw` and all inside it; its id.
    fn push(&mut self, raw: Raw, parent: Id) -> Id {
        let id = self.leaf(&raw.name, raw.size, Kind::Dir, parent);
        self.attach(id, raw);
        id
    }

    /// Puts what `raw` holds under the folder `id` (which holds nothing).
    fn attach(&mut self, id: Id, raw: Raw) {
        let node = &mut self.nodes[id as usize];
        node.denied = raw.denied;
        node.files = raw.files_inside;
        // Files and folders together, biggest first.
        enum Kid {
            File(usize),
            Dir(usize),
        }
        let mut order: Vec<(u64, Kid)> = raw.files.iter().enumerate().map(|(i, f)| (f.2, Kid::File(i))).collect();
        order.extend(raw.dirs.iter().enumerate().map(|(i, d)| (d.size, Kid::Dir(i))));
        order.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
        let first = self.kids.len();
        self.kids.resize(first + order.len(), NONE);
        self.nodes[id as usize].first = first as u32;
        self.nodes[id as usize].count = order.len() as u32;
        let mut dirs: Vec<Option<Raw>> = raw.dirs.into_iter().map(Some).collect();
        for (i, (_, kid)) in order.into_iter().enumerate() {
            let kid = match kid {
                Kid::File(f) => {
                    let (start, len, size) = raw.files[f];
                    self.leaf(&raw.names[start as usize..start as usize + len as usize], size, Kind::File, id)
                }
                Kid::Dir(d) => self.push(dirs[d].take().unwrap(), id),
            };
            self.kids[first + i] = kid;
        }
    }

    /// The folder `id`, empty until now, is read: `raw` goes in its place,
    /// same id, and the folders above it grow by the difference.
    pub fn fill(&mut self, id: Id, raw: Raw) {
        let old = *self.node(id);
        self.nodes[id as usize].size = raw.size;
        self.attach(id, raw);
        let new = *self.node(id);
        if old.parent != NONE {
            self.adjust(old.parent, new.size as i64 - old.size as i64, new.files as i64 - old.files as i64);
        }
    }

    /// A folder still being read has grown to `size` and `files`.
    pub fn set_size(&mut self, id: Id, size: u64, files: u32) {
        let old = *self.node(id);
        if old.size == size && old.files == files {
            return;
        }
        self.nodes[id as usize].size = size;
        self.nodes[id as usize].files = files;
        if old.parent != NONE {
            self.adjust(old.parent, size as i64 - old.size as i64, files as i64 - old.files as i64);
        }
    }

    pub fn node(&self, id: Id) -> &Node {
        &self.nodes[id as usize]
    }

    /// Biggest first.
    pub fn children(&self, id: Id) -> &[Id] {
        let n = self.node(id);
        &self.kids[n.first as usize..(n.first + n.count) as usize]
    }

    pub fn name_bytes(&self, id: Id) -> &[u8] {
        let n = self.node(id);
        &self.names[n.name as usize..n.name as usize + n.name_len as usize]
    }

    pub fn name(&self, id: Id) -> Cow<'_, str> {
        String::from_utf8_lossy(self.name_bytes(id))
    }

    pub fn path(&self, id: Id) -> PathBuf {
        let mut parts = Vec::new();
        let mut at = id;
        while at != NONE {
            parts.push(at);
            at = self.node(at).parent;
        }
        let mut path = PathBuf::new();
        for part in parts.into_iter().rev() {
            // Safe: the bytes came from `as_encoded_bytes` (whole names; never cut,
            // as names are shorter than the u16 limit).
            path.push(unsafe { OsStr::from_encoded_bytes_unchecked(self.name_bytes(part)) });
        }
        path
    }

    /// Folders from the root down to `id`.
    pub fn ancestry(&self, id: Id) -> Vec<Id> {
        let mut chain = Vec::new();
        let mut at = id;
        while at != NONE {
            chain.push(at);
            at = self.node(at).parent;
        }
        chain.reverse();
        chain
    }

    pub fn is_live(&self, id: Id) -> bool {
        (id as usize) < self.nodes.len() && self.node(id).kind != Kind::Removed
    }

    /// Re-sorts the children of `id` (a size changed).
    fn resort(&mut self, id: Id) {
        let n = self.nodes[id as usize];
        let range = n.first as usize..(n.first + n.count) as usize;
        let nodes = &self.nodes;
        self.kids[range].sort_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size));
    }

    /// Adds `bytes` and `files` (may be negative) to every folder above
    /// `parent` (included), keeping each level sorted.
    fn adjust(&mut self, parent: Id, bytes: i64, files: i64) {
        let mut at = parent;
        while at != NONE {
            let n = &mut self.nodes[at as usize];
            n.size = n.size.saturating_add_signed(bytes);
            n.files = (n.files as i64 + files).clamp(0, u32::MAX as i64) as u32;
            let up = n.parent;
            self.resort(at);
            at = up;
        }
    }

    fn unlink(&mut self, id: Id) {
        let parent = self.node(id).parent;
        let p = self.nodes[parent as usize];
        let range = p.first as usize..(p.first + p.count) as usize;
        if let Some(pos) = self.kids[range.clone()].iter().position(|k| *k == id) {
            self.kids[range.start + pos..range.end].rotate_left(1);
            self.nodes[parent as usize].count -= 1;
        }
        self.nodes[id as usize].kind = Kind::Removed;
    }

    /// It is gone from the disk (deleted or trashed). Not the root.
    pub fn remove(&mut self, id: Id) {
        if id == Self::ROOT || !self.is_live(id) {
            return;
        }
        let n = *self.node(id);
        self.unlink(id);
        self.adjust(n.parent, -(n.size as i64), -(n.files as i64));
    }

    /// A new scan of `id` takes its place; the new id. Not the root (a new
    /// tree is simpler then).
    pub fn replace(&mut self, id: Id, mut raw: Raw) -> Id {
        let old = *self.node(id);
        raw.name = self.name_bytes(id).into();
        let new = self.push(raw, old.parent);
        let p = self.nodes[old.parent as usize];
        let range = p.first as usize..(p.first + p.count) as usize;
        if let Some(pos) = self.kids[range].iter().position(|k| *k == id) {
            self.kids[p.first as usize + pos] = new;
        }
        self.nodes[id as usize].kind = Kind::Removed;
        let n = *self.node(new);
        self.adjust(old.parent, n.size as i64 - old.size as i64, n.files as i64 - old.files as i64);
        new
    }
}

// Hard links, permissions and block sizes as on Linux.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    fn on_disk(path: &Path) -> u64 {
        fs::symlink_metadata(path).unwrap().blocks() * 512
    }

    fn sample() -> (tempfile::TempDir, Tree) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::create_dir_all(d.join("big/inner")).unwrap();
        fs::create_dir_all(d.join("small")).unwrap();
        fs::write(d.join("big/inner/a.bin"), vec![1u8; 200_000]).unwrap();
        fs::write(d.join("big/b.bin"), vec![1u8; 50_000]).unwrap();
        fs::write(d.join("small/c.txt"), b"hi").unwrap();
        fs::write(d.join("top.txt"), vec![1u8; 9000]).unwrap();
        // A second link to the same file counts once.
        fs::hard_link(d.join("big/b.bin"), d.join("small/b-link.bin")).unwrap();
        let tree = Tree::new(scan(d, &HashSet::new(), &Progress::default()));
        (dir, tree)
    }

    fn find(tree: &Tree, parent: Id, name: &str) -> Id {
        *tree.children(parent).iter().find(|k| tree.name(**k) == name).unwrap_or_else(|| panic!("no {name}"))
    }

    #[test]
    fn sizes_add_up_and_children_are_sorted() {
        let (dir, tree) = sample();
        let d = dir.path();
        let root = tree.node(Tree::ROOT);
        assert_eq!(root.files, 5);
        let big = find(&tree, Tree::ROOT, "big");
        let inner = find(&tree, big, "inner");
        let expected_inner = on_disk(&d.join("big/inner")) + on_disk(&d.join("big/inner/a.bin"));
        assert_eq!(tree.node(inner).size, expected_inner);
        // b.bin may be the hard link that counted second (0 bytes here).
        let b = tree.node(find(&tree, big, "b.bin")).size;
        assert_eq!(tree.node(big).size, on_disk(&d.join("big")) + expected_inner + b);
        // Biggest first.
        let sizes: Vec<u64> = tree.children(Tree::ROOT).iter().map(|k| tree.node(*k).size).collect();
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        let total: u64 = tree.children(Tree::ROOT).iter().map(|k| tree.node(*k).size).sum::<u64>() + on_disk(d);
        assert_eq!(root.size, total);
    }

    #[test]
    fn hard_links_count_once() {
        let (dir, tree) = sample();
        let d = dir.path();
        let small = find(&tree, Tree::ROOT, "small");
        let big = find(&tree, Tree::ROOT, "big");
        let link_sizes = tree.node(find(&tree, small, "b-link.bin")).size + tree.node(find(&tree, big, "b.bin")).size;
        assert_eq!(link_sizes, on_disk(&d.join("big/b.bin")));
    }

    #[test]
    fn paths_and_ancestry() {
        let (dir, tree) = sample();
        let big = find(&tree, Tree::ROOT, "big");
        let a = find(&tree, find(&tree, big, "inner"), "a.bin");
        assert_eq!(tree.path(a), dir.path().join("big/inner/a.bin"));
        assert_eq!(tree.ancestry(a).len(), 4);
        assert_eq!(tree.node(a).kind, Kind::File);
    }

    #[test]
    fn removing_updates_every_level() {
        let (_dir, mut tree) = sample();
        let big = find(&tree, Tree::ROOT, "big");
        let inner = find(&tree, big, "inner");
        let (root_before, big_before, inner_size) = (tree.node(Tree::ROOT).size, tree.node(big).size, tree.node(inner).size);
        tree.remove(inner);
        assert!(!tree.is_live(inner));
        assert_eq!(tree.node(big).size, big_before - inner_size);
        assert_eq!(tree.node(Tree::ROOT).size, root_before - inner_size);
        assert_eq!(tree.node(Tree::ROOT).files, 4);
        assert!(!tree.children(big).contains(&inner));
        // big is now smaller than small? Order is kept right either way.
        let sizes: Vec<u64> = tree.children(Tree::ROOT).iter().map(|k| tree.node(*k).size).collect();
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]));
        tree.remove(Tree::ROOT);
        assert!(tree.is_live(Tree::ROOT));
    }

    #[test]
    fn rescanning_a_folder_replaces_it() {
        let (dir, mut tree) = sample();
        let small = find(&tree, Tree::ROOT, "small");
        fs::write(dir.path().join("small/new.bin"), vec![1u8; 300_000]).unwrap();
        let before = tree.node(Tree::ROOT).size;
        let raw = scan(&dir.path().join("small"), &HashSet::new(), &Progress::default());
        let new = tree.replace(small, raw);
        assert_eq!(tree.name(new), "small");
        assert!(tree.node(Tree::ROOT).size > before + 290_000);
        assert_eq!(tree.name(tree.children(Tree::ROOT)[0]), "small", "now the biggest");
        assert_eq!(tree.path(find(&tree, new, "new.bin")), dir.path().join("small/new.bin"));
    }

    /// Every node, as (path, files), sorted: two trees compare equal
    /// whatever order their nodes were made in. Not the sizes: which of two
    /// hard links counts depends on which was read first.
    fn flatten(tree: &Tree) -> Vec<(PathBuf, u32)> {
        let mut out = Vec::new();
        let mut stack = vec![Tree::ROOT];
        while let Some(id) = stack.pop() {
            let n = tree.node(id);
            out.push((tree.path(id), n.files));
            stack.extend_from_slice(tree.children(id));
        }
        out.sort();
        out
    }

    #[test]
    fn a_live_scan_ends_as_a_plain_one_and_shows_folders_meanwhile() {
        let (dir, plain) = sample();
        let live: Mutex<Option<Live>> = Mutex::new(None);
        let seen = Mutex::new(Vec::new());
        let result = Mutex::new(None);
        let wake = || {
            if let Some(l) = live.try_lock().ok().as_ref().and_then(|g| g.as_ref()) {
                seen.lock().unwrap().push((l.done(), l.folders, l.tree.children(Tree::ROOT).len()));
            }
        };
        scan_live(dir.path(), &HashSet::new(), &Progress::default(), &live, &wake, |tree| *result.lock().unwrap() = Some(tree));
        let tree = result.into_inner().unwrap().expect("finished tree");
        assert!(live.lock().unwrap().is_none());
        assert_eq!(flatten(&tree), flatten(&plain));
        assert_eq!(tree.node(Tree::ROOT).size, plain.node(Tree::ROOT).size);
        // The first look already had every folder of the root, none done.
        let seen = seen.into_inner().unwrap();
        let roots = plain.children(Tree::ROOT).len();
        let folders = plain.children(Tree::ROOT).iter().filter(|k| plain.node(**k).kind == Kind::Dir).count();
        assert_eq!(seen.first(), Some(&(0, folders, roots)));
    }

    #[test]
    fn a_growing_folder_moves_the_sizes_above_it() {
        let (_dir, mut tree) = sample();
        let a = find(&tree, Tree::ROOT, "small");
        let (root, size) = (tree.node(Tree::ROOT).size, tree.node(a).size);
        tree.set_size(a, size + 1_000_000, tree.node(a).files + 3);
        assert_eq!(tree.node(Tree::ROOT).size, root + 1_000_000);
        assert_eq!(tree.children(Tree::ROOT)[0], a, "re-sorted: now the biggest");
    }

    #[test]
    fn mount_points_are_skipped_and_unreadable_folders_marked() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("mnt/x")).unwrap();
        fs::write(dir.path().join("mnt/x/f"), vec![1u8; 10_000]).unwrap();
        let skip = HashSet::from([dir.path().join("mnt")]);
        let tree = Tree::new(scan(dir.path(), &skip, &Progress::default()));
        assert!(tree.children(Tree::ROOT).is_empty());

        let locked = dir.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        let progress = Progress::default();
        let tree = Tree::new(scan(dir.path(), &HashSet::new(), &progress));
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let l = find(&tree, Tree::ROOT, "locked");
        assert!(tree.node(l).denied);
        assert_eq!(progress.denied.load(Relaxed), 1);
    }
}
