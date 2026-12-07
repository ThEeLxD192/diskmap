//! Windows: drives C:\, D:\... with their labels, sizes rounded up to the
//! cluster (Explorer's "size on disk", near enough; cloud files that are
//! not downloaded take nothing), Explorer, the Recycle Bin. Junctions and symbolic links are not folders to the scan (no loops,
//! no counting a folder twice), and hard links are not detected (counted at
//! each link).

use super::Place;
use std::collections::HashSet;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::path::PathBuf;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_OFFLINE;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_RECALL_ON_OPEN;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
use windows_sys::Win32::Storage::FileSystem::GetVolumeInformationW;

pub const FILE_MANAGER: &str = "Explorer";

/// NTFS's usual cluster.
const CLUSTER: u64 = 4096;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
/// Without a window process the child would get a console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

/// Where the app keeps what it remembers (%LOCALAPPDATA%\diskmap).
pub fn state_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("diskmap"))
}

/// What a file takes on this disk. A placeholder of a cloud file (OneDrive
/// "Files On-Demand", Dropbox, iCloud) reports the full size, but its data
/// is downloaded only when opened: it takes nothing, and deleting it frees
/// nothing here. The attributes come with the directory listing.
pub fn disk_size(meta: &std::fs::Metadata) -> u64 {
    let not_here = FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_OFFLINE;
    if meta.is_dir() || meta.file_attributes() & not_here != 0 { 0 } else { meta.file_size().div_ceil(CLUSTER) * CLUSTER }
}

pub fn link_key(_meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

/// Other volumes mounted in folders are junctions: the scan skips those
/// already.
pub fn skip_under(_root: &Path) -> HashSet<PathBuf> {
    HashSet::new()
}

pub fn mount_points() -> HashSet<PathBuf> {
    drives().into_iter().map(|(root, _)| root).collect()
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn from_wide(buffer: &[u16]) -> String {
    let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len])
}

/// Drive roots and their type.
fn drives() -> Vec<(PathBuf, u32)> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| PathBuf::from(format!("{}:\\", (b'A' + i) as char)))
        .map(|root| {
            let kind = unsafe { GetDriveTypeW(wide(&root).as_ptr()) };
            (root, kind)
        })
        .collect()
}

/// (total, used, free for the user).
fn space(root: &Path) -> Option<(u64, u64, u64)> {
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide(root).as_ptr(), &mut available, &mut total, &mut free) };
    (ok != 0).then(|| (total, total.saturating_sub(free), available))
}

/// (label, file system), e.g. ("Juegos", "NTFS").
fn volume(root: &Path) -> (String, String) {
    let mut name = [0u16; 261];
    let mut fs = [0u16; 261];
    let ok = unsafe {
        GetVolumeInformationW(
            wide(root).as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 { (String::new(), String::new()) } else { (from_wide(&name), from_wide(&fs)) }
}

pub fn places() -> Vec<Place> {
    let mut places = Vec::new();
    if let Some(home) = home()
        && let Some(root) = home.ancestors().last()
        && let Some((total, used, free)) = space(root)
    {
        places.push(Place { label: "Home".into(), detail: home.display().to_string(), path: home, total, used, free });
    }
    for (root, kind) in drives() {
        if ![DRIVE_FIXED, DRIVE_REMOVABLE, DRIVE_REMOTE].contains(&kind) {
            continue;
        }
        // An empty card reader has no space to tell.
        let Some((total, used, free)) = space(&root) else { continue };
        let (name, fs) = volume(&root);
        let letter = root.display().to_string().trim_end_matches('\\').to_owned();
        let label = if name.is_empty() { format!("Local Disk ({letter})") } else { format!("{name} ({letter})") };
        let detail = if kind == DRIVE_REMOTE { format!("network · {fs}") } else { fs };
        places.push(Place { path: root, label, detail, total, used, free });
    }
    places
}

pub fn expected_bytes(path: &Path) -> Option<u64> {
    if !mount_points().contains(path) {
        return None;
    }
    space(path).map(|(_, used, _)| used)
}

pub fn open_in_file_manager(path: &Path, file: bool) {
    // explorer.exe parses its own command line: the path in quotes, as is.
    let arg = if file { format!("/select,\"{}\"", path.display()) } else { format!("\"{}\"", path.display()) };
    let _ = std::process::Command::new("explorer").raw_arg(arg).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// To the Recycle Bin.
pub fn trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// The bar's font is not installed on Windows: built into the program.
pub fn fonts() -> egui::FontDefinitions {
    egui_theme::fonts_from(
        Some(include_bytes!("../../assets/JetBrainsMonoNerdFont-Regular.ttf").to_vec()),
        Some(include_bytes!("../../assets/JetBrainsMonoNerdFont-Bold.ttf").to_vec()),
    )
}
