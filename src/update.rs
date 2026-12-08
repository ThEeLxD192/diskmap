//! Updates from the GitHub releases of the repository.
//!
//! On start, and every `RECHECK` while open, the app asks GitHub for the
//! latest release, in the background.
//! If its version is newer than this one, the app offers it; installing
//! downloads this system's file from the release (`ASSET`), checks it
//! against the release's SHA-256 list, puts it in place of the running
//! program (`self-replace`: safe on Windows too, where a running .exe
//! cannot be overwritten) and offers to restart.
//!
//! Releases are made by the "Publish Release" workflow
//! (`.github/workflows/release.yml`), run by hand. A local build is never replaced by an older
//! or equal release.

use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

pub const REPO: &str = "ThEeLxD192/diskmap";
#[cfg(windows)]
pub const ASSET: &str = "diskmap-x86_64-windows.exe";
#[cfg(not(windows))]
pub const ASSET: &str = "diskmap-x86_64-linux";
const CHECKSUMS: &str = "SHA256SUMS";
/// How often an open app asks again: two requests an hour, well inside
/// GitHub's 60 an hour for unauthenticated clients.
pub const RECHECK: Duration = Duration::from_secs(30 * 60);
/// More than any build of this program will ever weigh.
const MAX_SIZE: u64 = 200 << 20;

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    url: String,
    checksums: Option<String>,
}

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

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .user_agent("diskmap-updater")
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into()
}

/// "v1.2.3" or "1.2.3" → (1, 2, 3).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let mut parts = text.trim().trim_start_matches('v').split('.').map(|p| p.split(['-', '+']).next().unwrap_or(p).parse::<u64>());
    Some((parts.next()?.ok()?, parts.next().unwrap_or(Ok(0)).ok()?, parts.next().unwrap_or(Ok(0)).ok()?))
}

pub fn is_newer(release: &str, current: &str) -> bool {
    match (parse_version(release), parse_version(current)) {
        (Some(r), Some(c)) => r > c,
        _ => false,
    }
}

/// The latest release, if newer than this build.
pub fn check() -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let mut response = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            // No release published yet.
            ureq::Error::StatusCode(404) => String::new(),
            e => e.to_string(),
        })?;
    let release: serde_json::Value = response.body_mut().read_json().map_err(|e| e.to_string())?;
    let tag = release["tag_name"].as_str().unwrap_or_default();
    if !is_newer(tag, env!("CARGO_PKG_VERSION")) {
        return Ok(None);
    }
    let asset = |name: &str| {
        release["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .and_then(|a| a["browser_download_url"].as_str())
            .map(str::to_owned)
    };
    let Some(url) = asset(ASSET) else { return Ok(None) };
    Ok(Some(Release { version: tag.trim_start_matches('v').to_owned(), url, checksums: asset(CHECKSUMS) }))
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let mut response = agent().get(url).call().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    response.body_mut().as_reader().take(MAX_SIZE).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `sha256sum` output: "<hash>  <name>" lines.
fn expected_hash(list: &str, name: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

/// Downloads, checks and puts the new version in place of this program.
pub fn install(release: &Release) -> Result<(), String> {
    let Some(checksums) = &release.checksums else { return Err("the release has no SHA256SUMS".into()) };
    let list = String::from_utf8(download(checksums)?).map_err(|e| e.to_string())?;
    let expected = expected_hash(&list, ASSET).ok_or("the release lists no checksum for this system")?;
    let bytes = download(&release.url)?;
    if sha256(&bytes) != expected {
        return Err("the download does not match its checksum".into());
    }
    // Written beside the program (same disk), then swapped in.
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new = exe.with_extension("new");
    std::fs::write(&new, &bytes).map_err(|e| format!("{}: {e}", new.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    }
    let result = self_replace::self_replace(&new).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&new);
    result
}

/// Starts the program again (the new version once installed). `exe` is
/// where it was started from: after the swap, Linux would name the running
/// file "(deleted)".
pub fn restart(exe: &PathBuf) {
    let _ = std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare() {
        assert!(is_newer("v0.2.0", "0.1.9"));
        assert!(is_newer("v1.0", "0.9.9"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert_eq!(parse_version("v1.2.3-beta"), Some((1, 2, 3)));
    }

    #[test]
    fn checksums_are_read_like_sha256sum_writes_them() {
        let list = "abc123  diskmap-x86_64-linux\nDEF456 *diskmap-x86_64-windows.exe\n";
        assert_eq!(expected_hash(list, "diskmap-x86_64-linux").as_deref(), Some("abc123"));
        assert_eq!(expected_hash(list, "diskmap-x86_64-windows.exe").as_deref(), Some("def456"));
        assert_eq!(expected_hash(list, "other"), None);
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
