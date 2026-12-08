# diskmap

Disk usage analyzer for Linux (Wayland) and Windows: what takes the space on
a disk or in a folder, as rings (like Filelight) with a sorted list beside
them.

- **Linux:** egui on Wayland through
  [egui-wayland](https://github.com/ThEeLxD192/egui-wayland), in the colors
  of the Quickshell bar (they follow the wallpaper).
- **Windows:** eframe, in the accent color and light/dark mode of Windows
  (they follow Settings while it is open). Through
  [egui-theme](https://github.com/ThEeLxD192/egui-theme).

Downloads: [releases](https://github.com/ThEeLxD192/diskmap/releases)
(`diskmap-x86_64-windows.exe`, `diskmap-x86_64-linux`). The app checks the
latest release when it starts and offers newer ones (download, SHA-256
check, swap, restart); `DISKMAP_NO_UPDATE=1` turns that off.

- Start: home and each disk with its free space, or type a folder.
- Sizes are space on disk (allocated blocks, like `du`); hard links count
  once. Other mounted disks and virtual file systems are not entered; btrfs
  subvolumes of the same disk are. On a compressed btrfs the total can be
  above what `df` shows used (`du` says the same).
- The rings and the list show up while the scan runs: the folders of the
  scanned one are there at once and grow as they are read (an hourglass
  marks those still being read). The stop button keeps what is read so
  far; trash and delete wait for the scan to finish.
- Click an arc or a folder in the list to go in; the middle or Backspace /
  Esc / Alt+← to go up; F5 scans the current folder again.
- Tabs above the list:
  - **Contents:** what the folder holds.
  - **Largest files:** the 500 biggest files anywhere under it, with the
    folder each is in; double click (or "Show in its folder") goes there.
  - **Types:** its files by extension (`.mkv`, `.pak`...), with count and
    total; click one for its largest files.
  - **Changes:** what grew, shrank, appeared or went away (by 1 MiB or
    more) since the last full scan of the same place. Contents marks the
    same folders (`+1.2 GiB`, `new`). Each finished scan keeps a summary
    (folder sizes four levels down) in `~/.local/state/diskmap/history`
    (`%LOCALAPPDATA%\diskmap\history` on Windows).
- Ctrl+click and Shift+click select several rows (Ctrl+A all of them, Esc
  none); a plain click on a file selects it. The bar above the list, or
  the right-click menu of a selected row, trashes or deletes them all,
  with one question and the total.
- Right click (arc or row): open in the file manager (Dolphin, Explorer),
  copy the path, move to the trash (`gio trash`, the Recycle Bin), delete
  permanently. Both removals ask first, run in the background, and update
  the sizes without a new scan. The folder being viewed, home, the root of
  a disk and mount points cannot be removed.
- On Windows, sizes are rounded up to the 4 KiB cluster, cloud files that
  are not downloaded (OneDrive Files On-Demand and the like) take nothing,
  junctions and symbolic links are not entered, and hard links are counted
  at each link.

## Building

It uses its sibling crates by path: clone
[egui-theme](https://github.com/ThEeLxD192/egui-theme),
[egui-wayland](https://github.com/ThEeLxD192/egui-wayland) and
[release-updater](https://github.com/ThEeLxD192/release-updater) beside it
(egui-wayland only builds on Linux, but Cargo wants it there on Windows
too).

What depends on the system is in `src/sys/` (`linux.rs`, `windows.rs`); the
two window shells are at the end of `src/main.rs`.

## Install on Linux

    cargo build --release
    install -Dm755 target/release/diskmap ~/.local/bin/diskmap
    sed "s#^Exec=diskmap#Exec=$HOME/.local/bin/diskmap#" dist/diskmap.desktop > ~/.local/share/applications/diskmap.desktop

## Checking it without a window

    diskmap --snapshot out.png                    # the places screen
    diskmap --snapshot out.png ~ ~/Videos --at 400,300

Environment for snapshots: `DISKMAP_SNAPSHOT_TAB=largest|types|changes`,
`DISKMAP_SNAPSHOT_FILTER=mkv` (largest files of a type),
`DISKMAP_SNAPSHOT_SELECT=3` (first rows selected), `DISKMAP_SNAPSHOT_LIVE=1`
(as if still scanning), `DISKMAP_SNAPSHOT_REMOVING=2` (rows shown as
being deleted; nothing is), `DISKMAP_SNAPSHOT_SIZE=640x420` (window
size), `DISKMAP_SNAPSHOT_HISTORY=1` (compare with the last
snapshot of the folder, then keep this one).

`cargo test` covers scanning (also live), the tree, mounts, removing (also
several at once), the tabs' figures and the history file.

## Releasing

On GitHub: **Actions → Publish Release → Run workflow**, and choose
`patch` (0.1.0 → 0.1.1), `minor` (→ 0.2.0) or `major` (→ 1.0.0).

The workflow (`.github/workflows/release.yml`, through the shared
[shared-rust-workflows](https://github.com/ThEeLxD192/shared-rust-workflows))
raises the version in Cargo.toml and Cargo.lock, builds and tests both
programs with it (the same build every push gets, `build.yml`), then
pushes the `chore(release): vX.Y.Z` commit with its tag and publishes the
release with `diskmap-x86_64-linux`, `diskmap-x86_64-windows.exe` and
`SHA256SUMS`. After it, `git pull` brings the version commit.

## License

MIT. The built-in JetBrains Mono Nerd Font (`assets/`, Windows builds) is
under the SIL Open Font License, `assets/JetBrainsMonoNerdFont-OFL.txt`.
