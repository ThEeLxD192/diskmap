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
- Click an arc or a folder in the list to go in; the middle or Backspace /
  Esc / Alt+← to go up; F5 scans the current folder again.
- Right click (arc or row): open in the file manager (Dolphin, Explorer),
  copy the path, move to the trash (`gio trash`, the Recycle Bin), delete
  permanently. Both removals ask first, run in the background, and update
  the sizes without a new scan. The folder being viewed, home, the root of
  a disk and mount points cannot be removed.
- On Windows, sizes are rounded up to the 4 KiB cluster, junctions and
  symbolic links are not entered, and hard links are counted at each link.

## Building

It uses its sibling crates by path: clone
[egui-theme](https://github.com/ThEeLxD192/egui-theme) and
[egui-wayland](https://github.com/ThEeLxD192/egui-wayland) beside it (the
second only builds on Linux, but Cargo wants it there on Windows too).

What depends on the system is in `src/sys/` (`linux.rs`, `windows.rs`); the
two window shells are at the end of `src/main.rs`.

## Install on Linux

    cargo build --release
    install -Dm755 target/release/diskmap ~/.local/bin/diskmap
    sed "s#^Exec=diskmap#Exec=$HOME/.local/bin/diskmap#" dist/diskmap.desktop > ~/.local/share/applications/diskmap.desktop

## Checking it without a window

    diskmap --snapshot out.png                    # the places screen
    diskmap --snapshot out.png ~ ~/Videos --at 400,300

`cargo test` covers scanning, the tree, mounts and removing.

## Releasing

Raise `version` in Cargo.toml, commit, then tag and push:

    git tag v0.2.0 && git push origin main v0.2.0

The workflow (`.github/workflows/build.yml`) builds and tests on Linux and
Windows, and publishes the release with both programs and `SHA256SUMS`.

## License

MIT. The built-in JetBrains Mono Nerd Font (`assets/`, Windows builds) is
under the SIL Open Font License, `assets/JetBrainsMonoNerdFont-OFL.txt`.
