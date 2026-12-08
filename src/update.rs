//! Updates from the GitHub releases of the repository, through the shared
//! release-updater crate.
//!
//! On start, and every `RECHECK` while open, the app asks GitHub for the
//! latest release, in the background. If its version is newer than this
//! one, the app offers it; installing downloads this system's file from the
//! release, checks it against the release's SHA-256 list, puts it in place
//! of the running program (safe on Windows too, where a running .exe
//! cannot be overwritten) and offers to restart.
//!
//! Releases are made by the "Publish Release" workflow
//! (`.github/workflows/release.yml`), run by hand. A local build is never
//! replaced by an older or equal release.

use std::path::Path;
use std::time::Duration;

pub use release_updater::Release;

pub const REPO: &str = "ThEeLxD192/diskmap";
/// How often an open app asks again: two requests an hour, well inside
/// GitHub's 60 an hour for unauthenticated clients.
pub const RECHECK: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug)]
pub enum State {
    /// Not asked yet, or nothing newer.
    Idle,
    Available(Release),
    Downloading(String),
    /// In place: the next start runs it.
    Installed(String),
    Failed(String),
}

/// The latest release, if newer than this build.
pub fn check() -> Result<Option<Release>, String> {
    release_updater::check(REPO, &release_updater::asset_name("diskmap"), env!("CARGO_PKG_VERSION"))
}

/// Downloads, checks and puts the new version in place of this program.
pub fn install(release: &Release) -> Result<(), String> {
    release_updater::install_self(release)
}

/// Starts the program again (the new version once installed).
pub fn restart(exe: &Path) {
    release_updater::restart(exe);
}
