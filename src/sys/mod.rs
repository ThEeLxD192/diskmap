//! What depends on the system: where to start (home, disks), how much a
//! file takes on disk, what a scan must not enter, opening the file manager,
//! the trash, and the font. Same functions on each:
//!
//! - `home()`, `places()`, `expected_bytes(path)`: the start screen and the
//!   progress bar of a whole-disk scan.
//! - `disk_size(meta)`, `link_key(meta)`, `skip_under(root)`: scanning.
//! - `mount_points()`: places that may never be removed.
//! - `open_in_file_manager(path, file)`, `trash(path)`, `FILE_MANAGER`.
//! - `fonts()`: the bar's font (built in on Windows).
//! - `state_dir()`: where the scan history is kept.

use std::path::PathBuf;

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Debug)]
pub struct Place {
    pub path: PathBuf,
    pub label: String,
    pub detail: String,
    pub total: u64,
    pub used: u64,
    pub free: u64,
}
