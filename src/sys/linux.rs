//! Linux: disks from /proc/self/mountinfo, sizes from allocated blocks,
//! hard links by inode, Dolphin, `gio trash`.

use super::Place;
use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::path::PathBuf;

pub const FILE_MANAGER: &str = "Dolphin";

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Where the app keeps what it remembers ($XDG_STATE_HOME/diskmap).
pub fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| home().map(|h| h.join(".local/state")))?;
    Some(base.join("diskmap"))
}

/// Space it takes on disk (allocated blocks, like `du`).
pub fn disk_size(meta: &std::fs::Metadata) -> u64 {
    meta.blocks() * 512
}

/// For files with several hard links: (device, inode), to count them once.
pub fn link_key(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    (meta.nlink() > 1).then(|| (meta.dev(), meta.ino()))
}

/// Mount points not to enter when scanning `root`.
pub fn skip_under(root: &Path) -> HashSet<PathBuf> {
    skip_under_in(root, &mounts())
}

/// Every mount point (none of them may be removed).
pub fn mount_points() -> HashSet<PathBuf> {
    mounts().into_iter().map(|m| m.point).collect()
}

/// Opens the folder, or the folder holding the file with it selected.
pub fn open_in_file_manager(path: &Path, file: bool) {
    let mut args: Vec<std::ffi::OsString> = vec!["dolphin".into()];
    if file {
        args.push("--select".into());
    }
    args.push(path.into());
    std::thread::spawn(move || {
        // Through uwsm, as the launcher starts apps, when it is there.
        let quiet = || std::process::Stdio::null();
        let child = std::process::Command::new("uwsm")
            .args(["app", "--"])
            .args(&args)
            .stdin(quiet())
            .stdout(quiet())
            .stderr(quiet())
            .spawn()
            .or_else(|_| std::process::Command::new(&args[0]).args(&args[1..]).spawn());
        if let Ok(mut child) = child {
            let _ = child.wait();
        }
    });
}

/// To the trash of its disk (freedesktop spec, through gio).
pub fn trash(path: &Path) -> Result<(), String> {
    match std::process::Command::new("gio").arg("trash").arg("--").arg(path).output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("gio: ").to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// The bar's font, installed.
pub fn fonts() -> egui::FontDefinitions {
    egui_theme::fonts()
}

#[derive(Clone, Debug, PartialEq)]
struct Mount {
    pub point: PathBuf,
    pub fstype: String,
    pub source: String,
}

/// Not disks: kernel views, memory, and FUSE mounts (portals, network).
fn is_virtual(m: &Mount) -> bool {
    const VIRTUAL: &[&str] = &[
        "proc", "sysfs", "tmpfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "securityfs", "pstore", "efivarfs", "bpf",
        "debugfs", "tracefs", "configfs", "fusectl", "mqueue", "hugetlbfs", "autofs", "binfmt_misc", "ramfs", "nsfs",
        "overlay", "squashfs", "rpc_pipefs", "nfsd",
    ];
    VIRTUAL.contains(&m.fstype.as_str()) || m.fstype.starts_with("fuse.")
}

/// Mount points escape spaces and the like as \040 (octal).
fn unescape(field: &str) -> PathBuf {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Ok(v) = u8::from_str_radix(&field[i + 1..i + 4], 8)
        {
            out.push(v);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    PathBuf::from(std::ffi::OsString::from(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&out)))
}

/// `/proc/self/mountinfo`: id parent dev root point options ... - fstype source ...
fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let point = unescape(left.split(' ').nth(4)?);
            let mut right = right.split(' ');
            let fstype = right.next()?.to_owned();
            let source = right.next().unwrap_or_default().to_owned();
            Some(Mount { point, fstype, source })
        })
        .collect()
}

fn mounts() -> Vec<Mount> {
    parse_mountinfo(&std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default())
}

/// The mount `path` is on (the longest mount point above it).
fn mount_of<'a>(path: &Path, mounts: &'a [Mount]) -> Option<&'a Mount> {
    mounts.iter().filter(|m| path.starts_with(&m.point)).max_by_key(|m| m.point.as_os_str().len())
}

/// Mount points under `root` that are another disk or not a disk at all.
/// Subvolumes of the same btrfs disk are kept (same source and type).
fn skip_under_in(root: &Path, mounts: &[Mount]) -> HashSet<PathBuf> {
    let Some(home) = mount_of(root, mounts) else { return HashSet::new() };
    mounts
        .iter()
        .filter(|m| m.point != root && m.point.starts_with(root))
        .filter(|m| is_virtual(m) || m.source != home.source || m.fstype != home.fstype)
        .map(|m| m.point.clone())
        .collect()
}

fn space(path: &Path) -> Option<(u64, u64, u64)> {
    let s = rustix::fs::statvfs(path).ok()?;
    let block = s.f_frsize;
    Some((s.f_blocks * block, (s.f_blocks - s.f_bfree) * block, s.f_bavail * block))
}

/// Home first, then each disk once (by its device: btrfs subvolumes are the
/// same disk as `/`), at its shortest mount point.
pub fn places() -> Vec<Place> {
    let mounts = mounts();
    let mut places = Vec::new();
    if let Some(home) = home()
        && let Some((total, used, free)) = space(&home)
    {
        places.push(Place { path: home.clone(), label: "Home".into(), detail: home.display().to_string(), total, used, free });
    }
    let mut disks: Vec<&Mount> = mounts.iter().filter(|m| !is_virtual(m) && m.source.starts_with("/dev/")).collect();
    disks.sort_by_key(|m| m.point.as_os_str().len());
    let mut seen = HashSet::new();
    for m in disks {
        if !seen.insert(m.source.clone()) {
            continue;
        }
        let Some((total, used, free)) = space(&m.point) else { continue };
        let label = if m.point == Path::new("/") { "System".to_owned() } else { m.point.display().to_string() };
        places.push(Place { path: m.point.clone(), label, detail: format!("{} · {}", m.source, m.fstype), total, used, free });
    }
    places
}

/// What a scan of `path` will roughly add up to, when it is a whole disk
/// (for the progress bar).
pub fn expected_bytes(path: &Path) -> Option<u64> {
    let mounts = mounts();
    let m = mounts.iter().find(|m| m.point == path)?;
    if is_virtual(m) {
        return None;
    }
    space(path).map(|(_, used, _)| used)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
26 1 0:24 /@ / rw,relatime shared:1 - btrfs /dev/nvme1n1p6 rw,ssd
27 26 0:24 /@home /home rw,relatime shared:2 - btrfs /dev/nvme1n1p6 rw,ssd
28 26 0:5 / /proc rw - proc proc rw
29 26 259:5 / /boot rw - vfat /dev/nvme1n1p5 rw
30 26 0:30 / /mnt/SSD rw - btrfs /dev/nvme0n1p2 rw
31 26 0:40 / /run/user/1000 rw - tmpfs tmpfs rw
32 31 0:41 / /run/user/1000/doc rw - fuse.portal portal rw
33 26 0:42 / /mnt/my\\040disk rw - ext4 /dev/sda1 rw
";

    #[test]
    fn reads_mountinfo() {
        let m = parse_mountinfo(SAMPLE);
        assert_eq!(m.len(), 8);
        assert_eq!(m[1], Mount { point: "/home".into(), fstype: "btrfs".into(), source: "/dev/nvme1n1p6".into() });
        assert_eq!(m[7].point, PathBuf::from("/mnt/my disk"));
    }

    #[test]
    fn system_scan_keeps_subvolumes_and_skips_the_rest() {
        let m = parse_mountinfo(SAMPLE);
        let skip = skip_under_in(Path::new("/"), &m);
        assert!(!skip.contains(Path::new("/home")));
        for p in ["/proc", "/boot", "/mnt/SSD", "/run/user/1000", "/run/user/1000/doc", "/mnt/my disk"] {
            assert!(skip.contains(Path::new(p)), "{p}");
        }
        let skip = skip_under_in(Path::new("/home/me"), &m);
        assert!(skip.is_empty());
        let skip = skip_under_in(Path::new("/run/user/1000"), &m);
        assert_eq!(skip, HashSet::from([PathBuf::from("/run/user/1000/doc")]));
    }
}
