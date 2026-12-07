//! A summary of each finished scan, so the next one of the same place can
//! say what grew: the sizes of the folders down to `DEPTH` levels, the
//! biggest `KEEP` of them. One JSON file per scanned folder, in the state
//! folder (`~/.local/state/diskmap/history`, `%LOCALAPPDATA%\diskmap\history`).

use crate::sys;
use crate::tree::Id;
use crate::tree::Kind;
use crate::tree::Tree;
use crate::views::key;
use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

/// Levels below the scanned folder kept (it is level 0).
pub const DEPTH: usize = 4;
const KEEP: usize = 20_000;

pub struct Summary {
    /// When the scan finished, in seconds since 1970.
    pub time: u64,
    /// Folder (as `views::key` writes it) → bytes.
    pub sizes: HashMap<String, u64>,
}

fn file_for(root: &Path) -> Option<PathBuf> {
    // FNV-1a: stable across Rust versions, unlike the standard hasher.
    let hash = root.as_os_str().as_encoded_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0000_0100_0000_01b3));
    Some(sys::state_dir()?.join("history").join(format!("{hash:016x}.json")))
}

/// The last summary of `root`, if it was scanned before.
pub fn load(root: &Path) -> Option<Summary> {
    let text = std::fs::read_to_string(file_for(root)?).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    let sizes = json["sizes"].as_object()?.iter().filter_map(|(k, v)| Some((k.clone(), v.as_u64()?))).collect();
    Some(Summary { time: json["time"].as_u64()?, sizes })
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What a summary of `tree` holds.
pub fn summarize(tree: &Tree) -> Summary {
    let mut dirs: Vec<(u64, Id)> = vec![(tree.node(Tree::ROOT).size, Tree::ROOT)];
    let mut stack = vec![(Tree::ROOT, 0)];
    while let Some((at, depth)) = stack.pop() {
        if depth >= DEPTH {
            continue;
        }
        for &kid in tree.children(at) {
            if tree.node(kid).kind == Kind::Dir {
                dirs.push((tree.node(kid).size, kid));
                stack.push((kid, depth + 1));
            }
        }
    }
    if dirs.len() > KEEP {
        dirs.select_nth_unstable_by(KEEP, |a, b| b.0.cmp(&a.0));
        dirs.truncate(KEEP);
    }
    Summary { time: now(), sizes: dirs.into_iter().map(|(size, id)| (key(tree, id), size)).collect() }
}

/// Keeps `summary` as the last one of `root` (written whole or not at all).
pub fn save(root: &Path, summary: &Summary) -> Result<(), String> {
    let file = file_for(root).ok_or("no state folder")?;
    std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
    let json = serde_json::json!({ "root": root.to_string_lossy(), "time": summary.time, "sizes": summary.sizes });
    let temp = file.with_extension("tmp");
    std::fs::write(&temp, json.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&temp, &file).map_err(|e| e.to_string())
}

/// "5 min ago", "3 days ago"...
pub fn ago(time: u64) -> String {
    let secs = now().saturating_sub(time);
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        86_400..172_800 => "yesterday".to_owned(),
        _ if secs < 60 * 86_400 => format!("{} days ago", secs / 86_400),
        _ => format!("{} months ago", secs / (30 * 86_400)),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tree::Progress;
    use crate::tree::scan;
    use std::collections::HashSet;

    #[test]
    fn a_summary_round_trips_through_its_file() {
        let state = tempfile::tempdir().unwrap();
        // SAFETY: the only test that reads XDG_STATE_HOME.
        unsafe { std::env::set_var("XDG_STATE_HOME", state.path()) };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b/c/d/e/f")).unwrap();
        std::fs::write(dir.path().join("a/b/c/d/e/f/x"), vec![1u8; 10_000]).unwrap();
        let tree = Tree::new(scan(dir.path(), &HashSet::new(), &Progress::default()));
        let summary = summarize(&tree);
        let mut keys: Vec<&str> = summary.sizes.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, ["", "a", "a/b", "a/b/c", "a/b/c/d"], "four levels down");
        assert!(load(dir.path()).is_none());
        save(dir.path(), &summary).unwrap();
        let back = load(dir.path()).unwrap();
        assert_eq!(back.sizes, summary.sizes);
        assert_eq!(back.time, summary.time);
        assert_eq!(ago(now() - 7200), "2 h ago");
    }
}
