//! What the list's other tabs show, worked out from the tree: the largest
//! files under a folder, its file types (by extension) and what changed
//! since the last scan of the same place.

use crate::history::Summary;
use crate::tree::Id;
use crate::tree::Kind;
use crate::tree::Tree;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::HashMap;

/// Longest extension taken as one (".backup" yes, ".a-long-hash-name" no).
const EXT_MAX: usize = 12;

/// An extension, lower case, padded with zeros; and its length.
pub type Ext = ([u8; EXT_MAX], u8);

/// Every id under `view` (not `view` itself), depth first.
fn walk(tree: &Tree, view: Id, mut visit: impl FnMut(Id)) {
    let mut stack = vec![view];
    while let Some(at) = stack.pop() {
        for &kid in tree.children(at) {
            visit(kid);
            if tree.node(kid).kind == Kind::Dir {
                stack.push(kid);
            }
        }
    }
}

/// A file's extension, lower case: "MOV" and "mov" are one type. None for
/// no extension, a hidden file's name (".bashrc"), or one too long or not
/// made of letters and digits (a version number, a hash).
pub fn extension(name: &[u8]) -> Option<Ext> {
    let dot = name.iter().rposition(|b| *b == b'.')?;
    let ext = &name[dot + 1..];
    if dot == 0 || ext.is_empty() || ext.len() > EXT_MAX || !ext.iter().all(u8::is_ascii_alphanumeric) || ext.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut key = [0; EXT_MAX];
    for (k, b) in key.iter_mut().zip(ext) {
        *k = b.to_ascii_lowercase();
    }
    Some((key, ext.len() as u8))
}

pub fn extension_text(key: &Ext) -> String {
    String::from_utf8_lossy(&key.0[..key.1 as usize]).into_owned()
}

/// The `limit` biggest files under `view`, biggest first; only those with
/// extension `ext` when given (`Some(None)`: those without one).
pub fn largest_files(tree: &Tree, view: Id, ext: Option<&Option<String>>, limit: usize) -> Vec<Id> {
    let mut heap = BinaryHeap::with_capacity(limit + 1);
    walk(tree, view, |id| {
        let node = tree.node(id);
        if node.kind != Kind::File {
            return;
        }
        if let Some(want) = ext {
            let has = extension(tree.name_bytes(id)).map(|k| extension_text(&k));
            if has.as_ref() != want.as_ref() {
                return;
            }
        }
        heap.push(Reverse((node.size, id)));
        if heap.len() > limit {
            heap.pop();
        }
    });
    let mut out: Vec<(u64, Id)> = heap.into_iter().map(|Reverse(e)| e).collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    out.into_iter().map(|e| e.1).collect()
}

pub struct TypeRow {
    /// None: files without an extension.
    pub ext: Option<String>,
    pub bytes: u64,
    pub files: u32,
}

/// The files under `view` by extension, biggest total first.
pub fn types(tree: &Tree, view: Id) -> Vec<TypeRow> {
    let mut sums: HashMap<Option<Ext>, (u64, u32)> = HashMap::new();
    walk(tree, view, |id| {
        let node = tree.node(id);
        if node.kind == Kind::File {
            let sum = sums.entry(extension(tree.name_bytes(id))).or_default();
            sum.0 += node.size;
            sum.1 += 1;
        }
    });
    let mut rows: Vec<TypeRow> = sums.into_iter().map(|(k, (bytes, files))| TypeRow { ext: k.as_ref().map(extension_text), bytes, files }).collect();
    rows.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.ext.cmp(&b.ext)));
    rows
}

/// Where a folder is under the scanned one, as the history keeps it:
/// names joined with "/", "" for the scanned folder itself.
pub fn key(tree: &Tree, id: Id) -> String {
    let chain = tree.ancestry(id);
    chain[1..].iter().map(|part| tree.name(*part)).collect::<Vec<_>>().join("/")
}

pub struct Change {
    /// None: it is gone.
    pub id: Option<Id>,
    pub key: String,
    pub before: Option<u64>,
    pub after: Option<u64>,
}

impl Change {
    pub fn delta(&self) -> i64 {
        self.after.unwrap_or(0) as i64 - self.before.unwrap_or(0) as i64
    }
}

/// Changes smaller than this are noise (logs, caches ticking).
pub const NOTABLE: u64 = 1 << 20;

/// How much a folder grew (or shrank) since the summary, if it was in it.
pub fn delta(tree: &Tree, previous: &Summary, id: Id) -> Option<i64> {
    let before = previous.sizes.get(&key(tree, id))?;
    Some(tree.node(id).size as i64 - *before as i64)
}

/// Folders under `view` that grew or shrank by at least `NOTABLE` since
/// `previous`, or appeared or went away; biggest growth first. Only as
/// deep as the summary goes.
pub fn changes(tree: &Tree, view: Id, previous: &Summary) -> Vec<Change> {
    let base = key(tree, view);
    let prefix = if base.is_empty() { String::new() } else { format!("{base}/") };
    let mut now: HashMap<String, Id> = HashMap::new();
    let depth = tree.ancestry(view).len() - 1;
    let mut stack = vec![(view, depth)];
    while let Some((at, depth)) = stack.pop() {
        if depth >= crate::history::DEPTH {
            continue;
        }
        for &kid in tree.children(at) {
            if tree.node(kid).kind == Kind::Dir {
                now.insert(key(tree, kid), kid);
                stack.push((kid, depth + 1));
            }
        }
    }
    let mut out = Vec::new();
    for (key, id) in &now {
        let after = tree.node(*id).size;
        let before = previous.sizes.get(key).copied();
        let change = Change { id: Some(*id), key: key.clone(), before, after: Some(after) };
        // A new folder is a change only once it weighs something.
        if change.delta().unsigned_abs() >= NOTABLE && (before.is_some() || after >= NOTABLE) {
            out.push(change);
        }
    }
    for (key, before) in &previous.sizes {
        if key.starts_with(&prefix) && !key.is_empty() && !now.contains_key(key) && *before >= NOTABLE {
            // Gone, or just under the depth kept: only report it gone if its
            // parent is here to say so.
            let parent_here = key.rsplit_once('/').is_none_or(|(parent, _)| parent == base || now.contains_key(parent));
            if parent_here {
                out.push(Change { id: None, key: key.clone(), before: Some(*before), after: None });
            }
        }
    }
    out.sort_by(|a, b| b.delta().cmp(&a.delta()).then_with(|| a.key.cmp(&b.key)));
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tree::Progress;
    use crate::tree::scan;
    use std::collections::HashSet;
    use std::fs;

    fn sample() -> (tempfile::TempDir, Tree) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        fs::create_dir_all(d.join("videos/old")).unwrap();
        fs::create_dir_all(d.join("docs")).unwrap();
        fs::write(d.join("videos/old/a.MKV"), vec![1u8; 3_000_000]).unwrap();
        fs::write(d.join("videos/b.mkv"), vec![1u8; 2_000_000]).unwrap();
        fs::write(d.join("docs/c.pdf"), vec![1u8; 500_000]).unwrap();
        fs::write(d.join("docs/README"), vec![1u8; 100_000]).unwrap();
        fs::write(d.join("docs/.hidden"), vec![1u8; 10_000]).unwrap();
        fs::write(d.join("lib.so.1.2"), vec![1u8; 40_000]).unwrap();
        let tree = Tree::new(scan(d, &HashSet::new(), &Progress::default()));
        (dir, tree)
    }

    fn names(tree: &Tree, ids: &[Id]) -> Vec<String> {
        ids.iter().map(|id| tree.name(*id).into_owned()).collect()
    }

    #[test]
    fn extensions() {
        let ext = |n: &str| extension(n.as_bytes()).map(|k| extension_text(&k));
        assert_eq!(ext("a.MKV").as_deref(), Some("mkv"));
        assert_eq!(ext("archive.tar.gz").as_deref(), Some("gz"));
        assert_eq!(ext(".bashrc"), None);
        assert_eq!(ext("README"), None);
        assert_eq!(ext("lib.so.1"), None, "a version, not a type");
        assert_eq!(ext("x.0f3a9b8c7d6e5f4a3b"), None, "too long");
        assert_eq!(ext("weird.tmp~"), None);
    }

    #[test]
    fn largest_files_whole_tree_or_one_type() {
        let (_dir, tree) = sample();
        let all = largest_files(&tree, Tree::ROOT, None, 3);
        assert_eq!(names(&tree, &all), ["a.MKV", "b.mkv", "c.pdf"]);
        let mkv = largest_files(&tree, Tree::ROOT, Some(&Some("mkv".into())), 10);
        assert_eq!(names(&tree, &mkv), ["a.MKV", "b.mkv"]);
        let none = largest_files(&tree, Tree::ROOT, Some(&None), 10);
        assert_eq!(names(&tree, &none), ["README", "lib.so.1.2", ".hidden"]);
        let docs = tree.children(Tree::ROOT).iter().copied().find(|k| tree.name(*k) == "docs").unwrap();
        assert_eq!(names(&tree, &largest_files(&tree, docs, None, 1)), ["c.pdf"]);
    }

    #[test]
    fn types_add_up() {
        let (_dir, tree) = sample();
        let rows = types(&tree, Tree::ROOT);
        assert_eq!(rows[0].ext.as_deref(), Some("mkv"));
        assert_eq!(rows[0].files, 2);
        assert_eq!(rows.iter().map(|r| r.files).sum::<u32>(), 6);
        let files: u64 = rows.iter().map(|r| r.bytes).sum();
        let dirs: u64 = [Tree::ROOT].iter().chain(tree.children(Tree::ROOT)).filter(|i| tree.node(**i).kind == Kind::Dir).count() as u64;
        assert!(files <= tree.node(Tree::ROOT).size && files > 0 && dirs > 0);
    }

    #[test]
    fn changes_since_a_summary() {
        let (_dir, tree) = sample();
        let videos = tree.children(Tree::ROOT).iter().copied().find(|k| tree.name(*k) == "videos").unwrap();
        let now = tree.node(videos).size;
        let previous = Summary {
            time: 0,
            sizes: [
                (String::new(), 1),
                ("videos".to_owned(), now - 2_500_000),
                ("videos/old".to_owned(), tree.node(tree.children(videos).iter().copied().find(|k| tree.name(*k) == "old").unwrap()).size),
                ("games".to_owned(), 9_000_000),
                ("docs".to_owned(), 0),
            ]
            .into_iter()
            .collect(),
        };
        let changes = changes(&tree, Tree::ROOT, &previous);
        let got: Vec<(&str, i64)> = changes.iter().map(|c| (c.key.as_str(), c.delta())).collect();
        assert_eq!(got, [("videos", 2_500_000), ("games", -9_000_000)], "docs grew under 1 MiB; old did not change");
        assert_eq!(delta(&tree, &previous, videos), Some(2_500_000));
    }
}
